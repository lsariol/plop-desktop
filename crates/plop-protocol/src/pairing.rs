use std::fmt;

use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::encoding::tuple;
use crate::{Error, Fixed, Hash, Id, Result, encode_b64, sha256};

/// Derives 32 bytes with HKDF-SHA256; `label` is the plain info.
pub(crate) fn derive(secret: &[u8], salt: &[u8], label: &str) -> Zeroizing<[u8; 32]> {
    let mut out = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(Some(salt), secret)
        .expand(label.as_bytes(), out.as_mut_slice())
        .expect("32 bytes is a length HKDF can make");
    out
}

/// The part of a QR code the server never sees.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct PairingSecret(pub [u8; 16]);

impl PairingSecret {
    pub fn random() -> Self {
        Self(crate::random())
    }

    /// Lets the new device sign in. The server knows its SHA-256.
    pub fn join_token(&self, pairing: &Id) -> Zeroizing<[u8; 32]> {
        derive(&self.0, &pairing.0, "plop/v1/pair-join")
    }

    /// Shows device A that device B holds the secret from its QR code.
    pub fn mac(&self, account: &Id, pairing: &Id, a: &Id, b: &Id) -> Hash {
        Fixed(
            self.keyed(account, pairing, a, b)
                .finalize()
                .into_bytes()
                .into(),
        )
    }

    /// Checks a MAC in constant time.
    pub fn verify_mac(&self, account: &Id, pairing: &Id, a: &Id, b: &Id, mac: &Hash) -> bool {
        self.keyed(account, pairing, a, b)
            .verify_slice(&mac.0)
            .is_ok()
    }

    fn keyed(&self, account: &Id, pairing: &Id, a: &Id, b: &Id) -> Hmac<Sha256> {
        let key = derive(&self.0, &pairing.0, "plop/v1/pair-mac");
        let mut mac =
            Hmac::<Sha256>::new_from_slice(key.as_slice()).expect("HMAC takes any key length");
        mac.update(&tuple(
            "plop/v1/pair-qr",
            &[&account.0, &pairing.0, &a.0, &b.0],
        ));
        mac
    }
}

impl fmt::Debug for PairingSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingSecret")
    }
}

/// What a QR code holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingLink {
    /// The server's address, such as `https://plop.example`.
    pub origin: String,
    pub pairing: Id,
    pub secret: PairingSecret,
    /// The device showing the code.
    pub device: Id,
}

impl PairingLink {
    /// The whole link, secret included: show it, never log it.
    pub fn reveal(&self) -> Zeroizing<String> {
        Zeroizing::new(format!(
            "{}/phone#1.{}.{}.{}",
            self.origin,
            self.pairing,
            encode_b64(&self.secret.0),
            self.device
        ))
    }

    pub fn parse(link: &str) -> Result<Self> {
        const NOT_A_LINK: Error = Error::Invalid("this isn't a Plop pairing link");
        let (address, fragment) = link.trim().split_once('#').ok_or(NOT_A_LINK)?;
        let origin = address.strip_suffix("/phone").ok_or(NOT_A_LINK)?;
        let mut parts = fragment.split('.');
        if parts.next() != Some("1") {
            return Err(Error::UnsupportedVersion);
        }
        let mut next = || parts.next().ok_or(NOT_A_LINK);
        let link = Self {
            origin: origin.to_owned(),
            pairing: next()?.parse()?,
            secret: PairingSecret(next()?.parse::<Id>()?.0),
            device: next()?.parse()?,
        };
        match parts.next() {
            None => Ok(link),
            Some(_) => Err(NOT_A_LINK),
        }
    }
}

/// One side's random share of a comparison, public once sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Nonce(pub Hash);

impl Nonce {
    pub fn random() -> Self {
        Self(Fixed(crate::random()))
    }
}

/// Binds device A to its nonce before it has seen B's.
pub fn comparison_commitment(account: &Id, a: &Id, b: &Id, nonce_a: &Nonce) -> Hash {
    sha256(&tuple(
        "plop/v1/sas-commit",
        &[&account.0, &a.0, &b.0, &nonce_a.0.0],
    ))
}

/// The six digits both devices show, such as `493201`.
pub fn comparison_code(account: &Id, a: &Id, b: &Id, nonce_a: &Nonce, nonce_b: &Nonce) -> String {
    let hash = sha256(&tuple(
        "plop/v1/sas",
        &[&account.0, &a.0, &b.0, &nonce_a.0.0, &nonce_b.0.0],
    ));
    let first = u64::from_be_bytes(hash.0[..8].try_into().expect("a hash has 32 bytes"));
    format!("{:06}", first % 1_000_000)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../tests/vectors/v1.json")).unwrap()
    }

    #[test]
    fn a_mac_fits_only_its_devices_and_secret() {
        let [account, pairing, a, b] = [(); 4].map(|()| Id::random());
        let secret = PairingSecret::random();
        let mac = secret.mac(&account, &pairing, &a, &b);
        assert!(secret.verify_mac(&account, &pairing, &a, &b, &mac));
        assert!(!secret.verify_mac(&account, &pairing, &b, &a, &mac));
        assert!(!secret.verify_mac(&account, &Id::random(), &a, &b, &mac));
        assert!(!PairingSecret::random().verify_mac(&account, &pairing, &a, &b, &mac));
        assert_ne!(
            secret.join_token(&pairing),
            derive(&secret.0, &pairing.0, "plop/v1/pair-mac")
        );
    }

    #[test]
    fn links_are_read_back_and_others_refused() {
        let link = PairingLink {
            origin: "http://127.0.0.1:8080".into(),
            pairing: Id::random(),
            secret: PairingSecret::random(),
            device: Id::random(),
        };
        let text = link.reveal();
        assert_eq!(PairingLink::parse(&text), Ok(link.clone()));
        assert!(!format!("{link:?}").contains(&encode_b64(&link.secret.0)));
        for bad in [
            "https://plop.example/phone".to_owned(),
            text.replace("/phone", "/other"),
            text.replace("#1.", "#2."),
            format!("{}.more", *text),
            format!("{}A", *text),
            text.rsplit_once('.').unwrap().0.to_owned(),
        ] {
            assert!(PairingLink::parse(&bad).is_err(), "{bad}");
        }
    }
}
