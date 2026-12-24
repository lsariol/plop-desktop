//! Plop's protocol, version 1: identities, trust between devices, pairing, and sealed transfers.
//! It does no input or output of its own.

mod codec;
mod content;
mod device;
mod direct;
mod encoding;
mod pairing;
mod transfer;
mod trust;

pub use codec::{Codec, decode_piece, encode_piece};
pub use content::{FileDigest, FileEntry, Manifest, Piece, Trailer, piece_hash};
pub use device::{Identity, KeyStatement, device_id, prove_registration, verify_registration};
pub use direct::{Attempt, sign_answer, sign_offer, verify_answer, verify_offer};
pub use encoding::{Bytes, Fixed, Hash, Id, PublicKey, Signature, decode_b64, encode_b64, sha256};
pub use pairing::{Nonce, PairingLink, PairingSecret, comparison_code, comparison_commitment};
pub use transfer::{
    ContentKey, Outcome, Place, Route, SEAL_OVERHEAD, SEALED_KEY_SIZE, Sealer, open_key, seal_key,
    sign_receipt, sign_transfer, verify_receipt, verify_transfer,
};
pub use trust::{Statement, StatementKind, Trust, trust};

/// Limits every client and server shares.
pub mod limits {
    pub const MIN_CHUNK_SIZE: u64 = 256 << 10;
    pub const DEFAULT_CHUNK_SIZE: u64 = 4 << 20;
    pub const MAX_CHUNK_SIZE: u64 = 16 << 20;
    /// The largest body a sealed chunk can have.
    pub const MAX_SEALED_CHUNK: u64 = (16 << 20) + (64 << 10);
    pub const MAX_SEALED_MANIFEST: usize = 1 << 20;
    pub const MAX_CHUNKS: u64 = u32::MAX as u64;
    pub const MAX_TEXT: usize = 256 << 10;
    pub const MAX_TAGS: usize = 20;
    /// In code points.
    pub const MAX_TAG_LENGTH: usize = 50;
    pub const MAX_FILES: usize = 1000;
    /// Larger numbers don't survive JavaScript.
    pub const MAX_FILE_SIZE: u64 = (1 << 53) - 1;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Protocol: not base64url as Plop writes it")]
    Base64,
    #[error("Protocol: {0} bytes where {1} were expected")]
    Length(usize, usize),
    #[error("Protocol: the signature isn't valid")]
    Signature,
    #[error("Protocol: these keys don't belong to the device they came with")]
    WrongDevice,
    #[error("Protocol: a device's keys are malformed")]
    MalformedKey,
    #[error("Protocol: the sealed data was changed, moved or made for another key")]
    Open,
    #[error("Protocol: made by a newer version of Plop; update Plop to open it")]
    UnsupportedVersion,
    #[error("Protocol: {0}")]
    Invalid(&'static str),
    #[error("Protocol: compression {0} isn't supported")]
    UnsupportedCodec(u8),
    #[error("Protocol: a piece doesn't have the size the manifest gives it")]
    WrongSize,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Fills a buffer from the system's secure generator.
pub fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    // Without randomness nothing Plop does would be safe, so there's nothing to fall back to.
    getrandom::fill(&mut out).expect("the system's secure random generator failed");
    out
}
