use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::{Digest, Sha256};

use crate::{Error, Result};

pub fn encode_b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decodes base64url, refusing padding, other alphabets and non-zero trailing bits.
pub fn decode_b64(text: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text).map_err(|_| Error::Base64)
}

/// Public bytes of a fixed size, written as base64url. Never holds a secret: it can be printed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Fixed<const N: usize>(pub [u8; N]);

/// An account, a device, a transfer or a pairing.
pub type Id = Fixed<16>;
/// An Ed25519 or X25519 public key.
pub type PublicKey = Fixed<32>;
pub type Signature = Fixed<64>;
pub type Hash = Fixed<32>;

impl Fixed<16> {
    pub fn random() -> Self {
        Self(crate::random())
    }

    /// The part of a device's ID that people see, such as `1D73 1D05`. It tells devices with the
    /// same name apart, and proves nothing.
    pub fn short(&self) -> String {
        let [a, b, c, d, ..] = self.0;
        format!("{a:02X}{b:02X} {c:02X}{d:02X}")
    }
}

impl<const N: usize> Fixed<N> {
    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        let array = bytes
            .try_into()
            .map_err(|_| Error::Length(bytes.len(), N))?;
        Ok(Self(array))
    }
}

impl<const N: usize> std::str::FromStr for Fixed<N> {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        Self::from_slice(&decode_b64(text)?)
    }
}

impl<const N: usize> fmt::Display for Fixed<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&encode_b64(&self.0))
    }
}

impl<const N: usize> fmt::Debug for Fixed<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl<const N: usize> Serialize for Fixed<N> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de, const N: usize> Deserialize<'de> for Fixed<N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

/// Sealed or public bytes of any length, written as base64url.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Bytes(pub Vec<u8>);

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&encode_b64(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        decode_b64(&text).map(Self).map_err(de::Error::custom)
    }
}

/// The protocol's `T`: the label and each field, preceded by its length, so no two inputs encode alike.
pub(crate) fn tuple(label: &str, fields: &[&[u8]]) -> Vec<u8> {
    debug_assert!(label.starts_with("plop/v1/"));
    let size = 4 + label.len() + fields.iter().map(|f| 4 + f.len()).sum::<usize>();
    let mut out = Vec::with_capacity(size);
    for part in std::iter::once(&label.as_bytes()).chain(fields) {
        let length = u32::try_from(part.len()).expect("a field is under 4 GiB");
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(part);
    }
    out
}

pub fn sha256(bytes: &[u8]) -> Hash {
    Fixed(Sha256::digest(bytes).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tuple_separates_its_fields() {
        let encoded = tuple("plop/v1/x", &[b"ab", b"c"]);
        assert_eq!(
            encoded,
            b"\x00\x00\x00\x09plop/v1/x\x00\x00\x00\x02ab\x00\x00\x00\x01c"
        );
        assert_ne!(encoded, tuple("plop/v1/x", &[b"a", b"bc"]));
    }

    #[test]
    fn bytes_have_one_spelling() {
        for bad in ["AA==", "AB", "A+8A", "A/8A", "A", "AA\n", " AA", "A A"] {
            assert_eq!(decode_b64(bad), Err(Error::Base64), "{bad:?}");
        }
        assert_eq!(decode_b64("-_8"), Ok(vec![0xfb, 0xff]));
        assert_eq!(decode_b64(""), Ok(vec![]));
        assert_eq!("AAAA".parse::<Id>(), Err(Error::Length(3, 16)));
    }

    #[test]
    fn a_device_has_a_short_code() {
        let mut id = Fixed([0; 16]);
        id.0[..4].copy_from_slice(&[0x1d, 0x73, 0x1d, 0x05]);
        assert_eq!(id.short(), "1D73 1D05");
    }

    #[test]
    fn matches_the_shared_encoding_vectors() {
        let vectors = crate::pairing::tests::vectors();
        for case in vectors["encoding"].as_array().unwrap() {
            let label = format!("plop/v1/{}", case["label"].as_str().unwrap());
            let fields: Vec<Vec<u8>> = case["fields"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| decode_b64(f.as_str().unwrap()).unwrap())
                .collect();
            let fields: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();
            assert_eq!(encode_b64(&tuple(&label, &fields)), case["out"]);
        }
    }
}
