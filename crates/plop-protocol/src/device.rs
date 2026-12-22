use std::fmt;

use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, Kem, Serializable};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::tuple;
use crate::{Error, Fixed, Id, PublicKey, Result, Signature, sha256};

pub(crate) type EncryptionKem = X25519HkdfSha256;
pub(crate) type EncryptionPrivateKey = <EncryptionKem as Kem>::PrivateKey;

/// A device's own private keys. Dropping it erases them from memory, and it never prints them.
pub struct Identity {
    signing: SigningKey,
    encryption: EncryptionPrivateKey,
    key_no: u64,
}

impl Identity {
    /// Makes a new device's keys.
    pub fn generate() -> Self {
        let seed = Zeroizing::new(crate::random::<32>());
        let encryption = Zeroizing::new(crate::random::<32>());
        Self::from_secrets(&seed, &encryption, 1).expect("random keys are valid")
    }

    pub fn from_secrets(signing: &[u8; 32], encryption: &[u8; 32], key_no: u64) -> Result<Self> {
        if key_no == 0 {
            return Err(Error::MalformedKey);
        }
        Ok(Self {
            signing: SigningKey::from_bytes(signing),
            encryption: EncryptionPrivateKey::from_bytes(encryption)
                .map_err(|_| Error::MalformedKey)?,
            key_no,
        })
    }

    pub fn signing_secret(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.signing.to_bytes())
    }

    pub fn encryption_secret(&self) -> Zeroizing<[u8; 32]> {
        let mut out = Zeroizing::new([0; 32]);
        self.encryption.write_exact(out.as_mut_slice());
        out
    }

    /// The number of the encryption key, from 1.
    pub fn key_no(&self) -> u64 {
        self.key_no
    }

    pub fn sign_pub(&self) -> PublicKey {
        Fixed(self.signing.verifying_key().to_bytes())
    }

    pub fn enc_pub(&self) -> PublicKey {
        Fixed(EncryptionKem::sk_to_pk(&self.encryption).to_bytes().into())
    }

    pub fn device_id(&self) -> Id {
        device_id(&self.sign_pub())
    }

    /// The key statement for this device's current encryption key.
    pub fn statement(&self, account: &Id) -> KeyStatement {
        let (sign_pub, enc_pub) = (self.sign_pub(), self.enc_pub());
        let message = key_statement_message(account, &sign_pub, &enc_pub, self.key_no);
        KeyStatement {
            sign_pub,
            enc_pub,
            key_no: self.key_no,
            key_sig: self.sign(&message),
        }
    }

    pub(crate) fn sign(&self, message: &[u8]) -> Signature {
        Fixed(self.signing.sign(message).to_bytes())
    }

    pub(crate) fn encryption_key(&self) -> &EncryptionPrivateKey {
        &self.encryption
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({}, key {})", self.device_id(), self.key_no)
    }
}

/// The ID of the device that holds a signing key: the key's fingerprint.
pub fn device_id(sign_pub: &PublicKey) -> Id {
    let hash = sha256(&tuple("plop/v1/device-id", &[&sign_pub.0]));
    Fixed::from_slice(&hash.0[..16]).expect("a hash has 32 bytes")
}

/// Ties a device's encryption key to its signing key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyStatement {
    pub sign_pub: PublicKey,
    pub enc_pub: PublicKey,
    pub key_no: u64,
    pub key_sig: Signature,
}

impl KeyStatement {
    /// Checks that these are the keys of this device, in this account.
    pub fn verify(&self, account: &Id, device: &Id) -> Result<()> {
        if self.key_no == 0 {
            return Err(Error::MalformedKey);
        }
        if device_id(&self.sign_pub) != *device {
            return Err(Error::WrongDevice);
        }
        let message = key_statement_message(account, &self.sign_pub, &self.enc_pub, self.key_no);
        verify(&self.sign_pub, &message, &self.key_sig)
    }
}

fn key_statement_message(
    account: &Id,
    sign_pub: &PublicKey,
    enc_pub: &PublicKey,
    key_no: u64,
) -> Vec<u8> {
    let key_no = key_no.to_be_bytes();
    let fields: [&[u8]; 4] = [&account.0, &sign_pub.0, &enc_pub.0, &key_no];
    tuple("plop/v1/device-keys", &fields)
}

fn registration_message(account: &Id, challenge: &[u8], keys: &KeyStatement) -> Vec<u8> {
    let key_no = keys.key_no.to_be_bytes();
    let fields: [&[u8]; 5] = [
        &account.0,
        challenge,
        &keys.sign_pub.0,
        &keys.enc_pub.0,
        &key_no,
    ];
    tuple("plop/v1/register", &fields)
}

/// Answers the server's challenge, showing that this device holds its signing key.
pub fn prove_registration(identity: &Identity, account: &Id, challenge: &[u8]) -> Signature {
    identity.sign(&registration_message(
        account,
        challenge,
        &identity.statement(account),
    ))
}

pub fn verify_registration(
    account: &Id,
    challenge: &[u8],
    keys: &KeyStatement,
    proof: &Signature,
) -> Result<()> {
    verify(
        &keys.sign_pub,
        &registration_message(account, challenge, keys),
        proof,
    )
}

/// Checks a signature, also refusing the few weak keys under which any message would verify.
pub(crate) fn verify(sign_pub: &PublicKey, message: &[u8], sig: &Signature) -> Result<()> {
    VerifyingKey::from_bytes(&sign_pub.0)
        .and_then(|key| key.verify_strict(message, &ed25519_dalek::Signature::from_bytes(&sig.0)))
        .map_err(|_| Error::Signature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_statement_fits_only_its_device_and_account() {
        let (account, other) = (Id::random(), Id::random());
        let (one, two) = (Identity::generate(), Identity::generate());
        let statement = one.statement(&account);
        assert_eq!(statement.verify(&account, &one.device_id()), Ok(()));
        assert_eq!(
            statement.verify(&other, &one.device_id()),
            Err(Error::Signature)
        );
        assert_eq!(
            statement.verify(&account, &two.device_id()),
            Err(Error::WrongDevice)
        );

        let swapped = KeyStatement {
            enc_pub: two.enc_pub(),
            ..statement.clone()
        };
        assert_eq!(
            swapped.verify(&account, &one.device_id()),
            Err(Error::Signature)
        );
        let renumbered = KeyStatement {
            key_no: 2,
            ..statement.clone()
        };
        assert_eq!(
            renumbered.verify(&account, &one.device_id()),
            Err(Error::Signature)
        );
        let zero = KeyStatement {
            key_no: 0,
            ..statement
        };
        assert_eq!(
            zero.verify(&account, &one.device_id()),
            Err(Error::MalformedKey)
        );
    }

    #[test]
    fn a_registration_proof_fits_only_its_challenge() {
        let account = Id::random();
        let identity = Identity::generate();
        let keys = identity.statement(&account);
        let proof = prove_registration(&identity, &account, &[7; 32]);
        assert_eq!(
            verify_registration(&account, &[7; 32], &keys, &proof),
            Ok(())
        );
        assert_eq!(
            verify_registration(&account, &[8; 32], &keys, &proof),
            Err(Error::Signature)
        );
    }

    #[test]
    fn a_weak_key_signs_nothing() {
        // The identity point: with it, a signature of zeros verifies for some messages elsewhere.
        let mut weak = [0; 32];
        weak[0] = 1;
        let mut sig = [0; 64];
        sig[0] = 1;
        assert_eq!(
            verify(&Fixed(weak), b"anything", &Fixed(sig)),
            Err(Error::Signature)
        );
    }

    #[test]
    fn keys_survive_storage_and_never_print() {
        let identity = Identity::generate();
        let again = Identity::from_secrets(
            &identity.signing_secret(),
            &identity.encryption_secret(),
            identity.key_no(),
        )
        .unwrap();
        assert_eq!(again.device_id(), identity.device_id());
        assert_eq!(again.enc_pub(), identity.enc_pub());
        assert_eq!(
            format!("{identity:?}"),
            format!("Identity({}, key 1)", identity.device_id())
        );
    }
}
