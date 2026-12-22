use std::fmt;

use aes_gcm::aead::inout::InOutBuf;
use aes_gcm::{AeadInOut, Aes256Gcm, KeyInit};
use hpke::aead::AesGcm256;
use hpke::kdf::HkdfSha256;
use hpke::{Deserializable, Kem, OpModeR, OpModeS, Serializable};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::device::{EncryptionKem, verify};
use crate::encoding::tuple;
use crate::pairing::derive;
use crate::{Error, Hash, Id, Identity, PublicKey, Result, Signature, sha256};

const NONCE_SIZE: usize = 12;
const TAG_SIZE: usize = 16;
/// What sealing adds: the nonce in front and the tag behind.
pub const SEAL_OVERHEAD: usize = NONCE_SIZE + TAG_SIZE;
/// The size of a content key sealed to a device.
pub const SEALED_KEY_SIZE: usize = 32 + 32 + TAG_SIZE;

/// The ends of a transfer. Its sealed key and its signature hold only for these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub account: Id,
    pub transfer: Id,
    pub sender: Id,
    pub destination: Id,
    /// The destination's encryption key the content key is sealed to.
    pub key_no: u64,
}

impl Route {
    fn key_info(&self) -> Vec<u8> {
        let key_no = self.key_no.to_be_bytes();
        tuple(
            "plop/v1/transfer-key",
            &[
                &self.account.0,
                &self.transfer.0,
                &self.sender.0,
                &self.destination.0,
                &key_no,
            ],
        )
    }

    fn signed(&self, sealed_key: &[u8], sealed_manifest: &[u8]) -> Vec<u8> {
        let key_no = self.key_no.to_be_bytes();
        tuple(
            "plop/v1/transfer",
            &[
                &self.account.0,
                &self.transfer.0,
                &self.sender.0,
                &self.destination.0,
                &key_no,
                &sha256(sealed_key).0,
                &sha256(sealed_manifest).0,
            ],
        )
    }

    fn receipt(&self, manifest_hash: &Hash, outcome: Outcome) -> Vec<u8> {
        tuple(
            "plop/v1/receipt",
            &[
                &self.account.0,
                &self.transfer.0,
                &self.sender.0,
                &self.destination.0,
                &manifest_hash.0,
                outcome.as_str().as_bytes(),
            ],
        )
    }
}

/// How a transfer ended, in its destination's signed word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Delivered,
    Declined,
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Declined => "declined",
            Self::Failed => "failed",
        }
    }
}

pub fn sign_transfer(
    sender: &Identity,
    route: &Route,
    sealed_key: &[u8],
    sealed_manifest: &[u8],
) -> Signature {
    sender.sign(&route.signed(sealed_key, sealed_manifest))
}

/// Checks who sent a transfer. Nothing in it may be opened before this.
pub fn verify_transfer(
    route: &Route,
    sender: &PublicKey,
    sealed_key: &[u8],
    sealed_manifest: &[u8],
    signature: &Signature,
) -> Result<()> {
    let message = route.signed(sealed_key, sealed_manifest);
    verify(sender, &message, signature)
}

/// Signs what became of a transfer. `manifest_hash` is the SHA-256 of its sealed manifest.
pub fn sign_receipt(
    destination: &Identity,
    route: &Route,
    manifest_hash: &Hash,
    outcome: Outcome,
) -> Signature {
    destination.sign(&route.receipt(manifest_hash, outcome))
}

pub fn verify_receipt(
    route: &Route,
    destination: &PublicKey,
    manifest_hash: &Hash,
    outcome: Outcome,
    receipt: &Signature,
) -> Result<()> {
    let message = route.receipt(manifest_hash, outcome);
    verify(destination, &message, receipt)
}

/// A transfer's own key. Erased from memory when dropped, and never printed.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct ContentKey(pub [u8; 32]);

impl ContentKey {
    pub fn random() -> Self {
        Self(crate::random())
    }
}

impl fmt::Debug for ContentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ContentKey")
    }
}

/// Seals the content key to the destination's encryption key.
pub fn seal_key(route: &Route, enc_pub: &PublicKey, key: &ContentKey) -> Result<Vec<u8>> {
    let public = <EncryptionKem as Kem>::PublicKey::from_bytes(&enc_pub.0)
        .map_err(|_| Error::MalformedKey)?;
    let (encapsulated, ciphertext) =
        hpke::single_shot_seal::<AesGcm256, HkdfSha256, EncryptionKem>(
            &OpModeS::Base,
            &public,
            &route.key_info(),
            &key.0,
            b"",
        )
        .map_err(|_| Error::MalformedKey)?;
    Ok([encapsulated.to_bytes().as_slice(), &ciphertext].concat())
}

/// Opens a content key sealed to this device.
pub fn open_key(route: &Route, identity: &Identity, sealed: &[u8]) -> Result<ContentKey> {
    if sealed.len() != SEALED_KEY_SIZE {
        return Err(Error::Open);
    }
    let (encapsulated, ciphertext) = sealed.split_at(32);
    let encapsulated =
        <EncryptionKem as Kem>::EncappedKey::from_bytes(encapsulated).map_err(|_| Error::Open)?;
    let key = hpke::single_shot_open::<AesGcm256, HkdfSha256, EncryptionKem>(
        &OpModeR::Base,
        identity.encryption_key(),
        &encapsulated,
        &route.key_info(),
        ciphertext,
        b"",
    )
    .map(Zeroizing::new)
    .map_err(|_| Error::Open)?;
    let key = key.as_slice().try_into().map_err(|_| Error::Open)?;
    Ok(ContentKey(key))
}

/// Where a chunk belongs. A chunk opened anywhere else fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    /// The chunk's number in the transfer.
    pub chunk: u64,
    /// Its file's position in the manifest.
    pub file: u64,
    /// Its position in that file.
    pub piece: u64,
    /// Whether it's the file's last piece.
    pub last: bool,
}

/// Seals and opens one transfer's manifest, chunks and trailer.
pub struct Sealer {
    transfer: Id,
    manifest: Aes256Gcm,
    chunk: Aes256Gcm,
    trailer: Aes256Gcm,
}

impl Sealer {
    pub fn new(transfer: Id, key: &ContentKey) -> Self {
        let cipher = |label| {
            let key = derive(&key.0, &transfer.0, label);
            Aes256Gcm::new_from_slice(key.as_slice()).expect("the key has 32 bytes")
        };
        Self {
            transfer,
            manifest: cipher("plop/v1/manifest"),
            chunk: cipher("plop/v1/chunk"),
            trailer: cipher("plop/v1/trailer"),
        }
    }

    pub fn seal_manifest(&self, plain: &[u8]) -> Vec<u8> {
        seal(&self.manifest, &self.label("plop/v1/manifest"), plain)
    }

    pub fn open_manifest(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        let mut sealed = sealed.to_vec();
        open(&self.manifest, &self.label("plop/v1/manifest"), &mut sealed).map(<[u8]>::to_vec)
    }

    pub fn seal_trailer(&self, plain: &[u8]) -> Vec<u8> {
        seal(&self.trailer, &self.label("plop/v1/trailer"), plain)
    }

    pub fn open_trailer(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        let mut sealed = sealed.to_vec();
        open(&self.trailer, &self.label("plop/v1/trailer"), &mut sealed).map(<[u8]>::to_vec)
    }

    /// Seals a coded piece for its place.
    pub fn seal_chunk(&self, place: &Place, coded: &[u8]) -> Vec<u8> {
        seal(&self.chunk, &self.chunk_label(place), coded)
    }

    /// Opens a chunk within its own buffer and returns the coded piece.
    pub fn open_chunk<'a>(&self, place: &Place, sealed: &'a mut [u8]) -> Result<&'a [u8]> {
        open(&self.chunk, &self.chunk_label(place), sealed)
    }

    fn label(&self, label: &str) -> Vec<u8> {
        tuple(label, &[&self.transfer.0])
    }

    fn chunk_label(&self, place: &Place) -> Vec<u8> {
        tuple(
            "plop/v1/chunk",
            &[
                &self.transfer.0,
                &place.chunk.to_be_bytes(),
                &place.file.to_be_bytes(),
                &place.piece.to_be_bytes(),
                &[u8::from(place.last)],
            ],
        )
    }
}

impl fmt::Debug for Sealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sealer({})", self.transfer)
    }
}

/// nonce ‖ ciphertext ‖ tag. The nonce is random every time, so sealing again never repeats one.
fn seal(cipher: &Aes256Gcm, label: &[u8], plain: &[u8]) -> Vec<u8> {
    let nonce = crate::random::<NONCE_SIZE>();
    let mut out = Vec::with_capacity(plain.len() + SEAL_OVERHEAD);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(plain);
    let tag = cipher
        .encrypt_inout_detached(&nonce.into(), label, InOutBuf::from(&mut out[NONCE_SIZE..]))
        .expect("everything Plop seals is far below AES-GCM's limit");
    out.extend_from_slice(&tag);
    out
}

fn open<'a>(cipher: &Aes256Gcm, label: &[u8], sealed: &'a mut [u8]) -> Result<&'a [u8]> {
    if sealed.len() < SEAL_OVERHEAD {
        return Err(Error::Open);
    }
    let (nonce, rest) = sealed.split_at_mut(NONCE_SIZE);
    let (text, tag) = rest.split_at_mut(rest.len() - TAG_SIZE);
    let nonce: [u8; NONCE_SIZE] = (&*nonce).try_into().expect("split at its size");
    let tag: [u8; TAG_SIZE] = (&*tag).try_into().expect("split at its size");
    cipher
        .decrypt_inout_detached(
            &nonce.into(),
            label,
            InOutBuf::from(&mut *text),
            &tag.into(),
        )
        .map_err(|_| Error::Open)?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(from: &Identity, to: &Identity) -> Route {
        Route {
            account: Id::random(),
            transfer: Id::random(),
            sender: from.device_id(),
            destination: to.device_id(),
            key_no: to.key_no(),
        }
    }

    #[test]
    fn a_sealed_key_and_its_signatures_fit_only_their_route() {
        let (from, to) = (Identity::generate(), Identity::generate());
        let (route, key) = (route(&from, &to), ContentKey::random());
        let sealed = seal_key(&route, &to.enc_pub(), &key).unwrap();
        assert_eq!(sealed.len(), SEALED_KEY_SIZE);
        assert_eq!(open_key(&route, &to, &sealed), Ok(key));
        assert_eq!(open_key(&route, &from, &sealed), Err(Error::Open));
        assert_eq!(open_key(&route, &to, &sealed[..79]), Err(Error::Open));

        let hash = sha256(b"manifest");
        let signature = sign_transfer(&from, &route, &sealed, b"manifest");
        let receipt = sign_receipt(&to, &route, &hash, Outcome::Delivered);
        let other = Id::random();
        for moved in [
            Route {
                account: other,
                ..route
            },
            Route {
                transfer: other,
                ..route
            },
            Route {
                sender: other,
                ..route
            },
            Route {
                destination: other,
                ..route
            },
            Route { key_no: 2, ..route },
        ] {
            assert_eq!(open_key(&moved, &to, &sealed), Err(Error::Open));
            let checked =
                verify_transfer(&moved, &from.sign_pub(), &sealed, b"manifest", &signature);
            assert_eq!(checked, Err(Error::Signature));
            // A receipt doesn't name the key: it's about the transfer, not how it was sealed.
            if moved.key_no == route.key_no {
                let checked =
                    verify_receipt(&moved, &to.sign_pub(), &hash, Outcome::Delivered, &receipt);
                assert_eq!(checked, Err(Error::Signature));
            }
        }

        let transfer = |signer: &Identity, key: &[u8], manifest: &[u8]| {
            verify_transfer(&route, &signer.sign_pub(), key, manifest, &signature)
        };
        assert_eq!(transfer(&from, &sealed, b"manifest"), Ok(()));
        assert_eq!(transfer(&to, &sealed, b"manifest"), Err(Error::Signature));
        assert_eq!(transfer(&from, &sealed, b"other"), Err(Error::Signature));
        assert_eq!(
            transfer(&from, b"other", b"manifest"),
            Err(Error::Signature)
        );

        let received =
            |hash: &Hash, outcome| verify_receipt(&route, &to.sign_pub(), hash, outcome, &receipt);
        assert_eq!(received(&hash, Outcome::Delivered), Ok(()));
        assert_eq!(received(&hash, Outcome::Failed), Err(Error::Signature));
        assert_eq!(
            received(&sha256(b"other"), Outcome::Delivered),
            Err(Error::Signature)
        );
    }

    #[test]
    fn a_key_isnt_sealed_to_a_point_that_leaks_it() {
        let (from, to) = (Identity::generate(), Identity::generate());
        let zero = crate::Fixed([0; 32]);
        let sealed = seal_key(&route(&from, &to), &zero, &ContentKey::random());
        assert_eq!(sealed, Err(Error::MalformedKey));
    }

    #[test]
    fn a_chunk_opens_only_in_its_place() {
        let sealer = Sealer::new(Id::random(), &ContentKey::random());
        let place = Place {
            chunk: 3,
            file: 1,
            piece: 2,
            last: false,
        };
        let sealed = sealer.seal_chunk(&place, b"data");
        assert_eq!(sealed.len(), 4 + SEAL_OVERHEAD);
        assert_eq!(
            sealer.open_chunk(&place, &mut sealed.clone()),
            Ok(&b"data"[..])
        );
        for moved in [
            Place { chunk: 4, ..place },
            Place { file: 0, ..place },
            Place { piece: 1, ..place },
            Place {
                last: true,
                ..place
            },
        ] {
            let opened = sealer.open_chunk(&moved, &mut sealed.clone()).err();
            assert_eq!(opened, Some(Error::Open));
        }
        for cut in [0, SEAL_OVERHEAD - 1, sealed.len() - 1] {
            let opened = sealer.open_chunk(&place, &mut sealed[..cut].to_vec()).err();
            assert_eq!(opened, Some(Error::Open));
        }
        for at in [0, NONCE_SIZE, sealed.len() - 1] {
            let mut changed = sealed.clone();
            changed[at] ^= 1;
            assert_eq!(
                sealer.open_chunk(&place, &mut changed).err(),
                Some(Error::Open)
            );
        }
        assert_ne!(sealed, sealer.seal_chunk(&place, b"data"), "nonces differ");
        assert_eq!(sealer.open_manifest(&sealed), Err(Error::Open));
        let other = Sealer::new(Id::random(), &ContentKey::random());
        assert!(other.open_chunk(&place, &mut sealed.clone()).is_err());
    }

    #[test]
    fn secrets_never_print() {
        let key = ContentKey([7; 32]);
        assert_eq!(format!("{key:?}"), "ContentKey");
        let sealer = Sealer::new(crate::Fixed([0; 16]), &key);
        assert_eq!(format!("{sealer:?}"), "Sealer(AAAAAAAAAAAAAAAAAAAAAA)");
    }
}
