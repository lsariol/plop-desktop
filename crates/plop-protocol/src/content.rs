use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use crate::limits::{
    MAX_CHUNK_SIZE, MAX_CHUNKS, MAX_FILE_SIZE, MAX_FILES, MAX_SEALED_MANIFEST, MAX_TAG_LENGTH,
    MAX_TAGS, MAX_TEXT, MIN_CHUNK_SIZE,
};
use crate::{Error, Fixed, Hash, Place, Result, Sealer};

/// A file's digest covers 32 bytes for each piece in one field, which can't reach 4 GiB.
const MAX_PIECES: u64 = (1 << 27) - 1;

/// What a transfer holds, readable only by its destination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub v: u32,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(
        default,
        deserialize_with = "or_empty",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub tags: Vec<String>,
    pub chunk_size: u64,
    #[serde(
        default,
        deserialize_with = "or_empty",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub files: Vec<FileEntry>,
}

/// A list that may be null, which counts as empty.
fn or_empty<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<T>, D::Error> {
    Option::deserialize(deserializer).map(Option::unwrap_or_default)
}

/// One file of a transfer. Its name is only a suggestion to the receiver.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub size: u64,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<i64>,
}

/// One chunk's share of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub place: Place,
    /// In the file, before compression.
    pub offset: u64,
    pub size: u64,
}

impl Manifest {
    pub fn validate(&self) -> Result<()> {
        let wrong = |message| Err(Error::Invalid(message));
        if self.v != 1 {
            return Err(Error::UnsupportedVersion);
        }
        if !self.chunk_size.is_power_of_two()
            || !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&self.chunk_size)
        {
            return wrong("the chunk size isn't a power of two from 256 KiB to 16 MiB");
        }
        let text = self.text.as_deref().unwrap_or_default();
        if text.is_empty() && self.files.is_empty() {
            return wrong("the transfer is empty");
        }
        if text.len() > MAX_TEXT {
            return wrong("the message is longer than 256 KiB");
        }
        if self.tags.len() > MAX_TAGS {
            return wrong("there are more than 20 tags");
        }
        if self.tags.iter().any(String::is_empty) {
            return wrong("a tag is empty");
        }
        if self.tags.iter().any(|t| t.chars().count() > MAX_TAG_LENGTH) {
            return wrong("a tag is longer than 50 characters");
        }
        if self.files.len() > MAX_FILES {
            return wrong("there are more than 1000 files");
        }
        if self.files.iter().any(|f| f.size > MAX_FILE_SIZE) {
            return wrong("a file's size is impossible");
        }
        let pieces = |f: &FileEntry| f.size.div_ceil(self.chunk_size);
        if self.chunks() > MAX_CHUNKS || self.files.iter().any(|f| pieces(f) > MAX_PIECES) {
            return wrong("the transfer has too many chunks");
        }
        Ok(())
    }

    /// How many chunks the transfer has, worked out without listing them.
    pub fn chunks(&self) -> u64 {
        self.files
            .iter()
            .map(|f| f.size.div_ceil(self.chunk_size))
            .sum()
    }

    /// The size of all files together, before compression.
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// The first chunk of each file, in order; an empty file has none, so shares its successor's.
    pub fn first_chunks(&self) -> Vec<u64> {
        let mut next = 0;
        self.files
            .iter()
            .map(|f| {
                let first = next;
                next += f.size.div_ceil(self.chunk_size);
                first
            })
            .collect()
    }

    /// Which bytes a chunk holds, given `first_chunks`.
    pub fn piece(&self, first_chunks: &[u64], chunk: u64) -> Option<Piece> {
        let file = first_chunks
            .partition_point(|first| *first <= chunk)
            .checked_sub(1)?;
        let piece = chunk - first_chunks[file];
        let offset = piece * self.chunk_size;
        let left = self.files[file]
            .size
            .checked_sub(offset)
            .filter(|l| *l > 0)?;
        Some(Piece {
            place: Place {
                chunk,
                file: file as u64,
                piece,
                last: left <= self.chunk_size,
            },
            offset,
            size: left.min(self.chunk_size),
        })
    }

    pub fn seal(&self, sealer: &Sealer) -> Result<Vec<u8>> {
        self.validate()?;
        let plain = serde_json::to_vec(self).expect("a manifest is always valid JSON");
        let sealed = sealer.seal_manifest(&plain);
        if sealed.len() > MAX_SEALED_MANIFEST {
            return Err(Error::Invalid(
                "the message and file names are too long together",
            ));
        }
        Ok(sealed)
    }

    pub fn open(sealer: &Sealer, sealed: &[u8]) -> Result<Self> {
        if sealed.len() > MAX_SEALED_MANIFEST {
            return Err(Error::Invalid("the manifest is larger than 1 MiB"));
        }
        let plain = sealer.open_manifest(sealed)?;
        check_version(&plain)?;
        let manifest: Self = serde_json::from_slice(&plain)
            .map_err(|_| Error::Invalid("the manifest isn't in Plop's format"))?;
        manifest.validate()?;
        Ok(manifest)
    }
}

/// Reads only the version, since anything else may have changed in a newer one.
fn check_version(plain: &[u8]) -> Result<()> {
    #[derive(Deserialize)]
    struct Version {
        v: u64,
    }
    match serde_json::from_slice(plain) {
        Ok(Version { v: 1 }) => Ok(()),
        Ok(_) => Err(Error::UnsupportedVersion),
        Err(_) => Err(Error::Invalid("the sealed data isn't in Plop's format")),
    }
}

/// The files' digests, known only once everything has been read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trailer {
    pub v: u32,
    pub digests: Vec<Hash>,
}

impl Trailer {
    pub fn seal(&self, sealer: &Sealer) -> Vec<u8> {
        sealer.seal_trailer(&serde_json::to_vec(self).expect("a trailer is always valid JSON"))
    }

    /// Opens a trailer, which must have one digest for each file.
    pub fn open(sealer: &Sealer, sealed: &[u8], files: usize) -> Result<Self> {
        let plain = sealer.open_trailer(sealed)?;
        check_version(&plain)?;
        let trailer: Self = serde_json::from_slice(&plain)
            .map_err(|_| Error::Invalid("the trailer isn't in Plop's format"))?;
        if trailer.digests.len() != files {
            return Err(Error::Invalid("the trailer doesn't match the manifest"));
        }
        Ok(trailer)
    }
}

/// A piece's part in its file's digest.
pub fn piece_hash(piece: &[u8]) -> Hash {
    crate::sha256(piece)
}

/// Combines the hashes of a file's pieces, added in order, into the file's digest.
pub struct FileDigest(Sha256);

impl FileDigest {
    pub fn new(size: u64, chunk_size: u64) -> Self {
        // T("plop/v1/file", u64(size), h_0 ‖ h_1 ‖ …), whose last field follows piece by piece.
        let hashes = u32::try_from(size.div_ceil(chunk_size) * 32)
            .expect("a manifest with more pieces was refused");
        let mut start = crate::encoding::tuple("plop/v1/file", &[&size.to_be_bytes()]);
        start.extend_from_slice(&hashes.to_be_bytes());
        Self(Sha256::new_with_prefix(start))
    }

    pub fn add(&mut self, piece: &Hash) {
        self.0.update(piece.0);
    }

    pub fn finish(self) -> Hash {
        Fixed(self.0.finalize().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContentKey, Id};

    fn manifest(sizes: &[u64]) -> Manifest {
        Manifest {
            v: 1,
            created_at: 1,
            text: None,
            tags: vec![],
            chunk_size: MIN_CHUNK_SIZE,
            files: sizes
                .iter()
                .map(|size| FileEntry {
                    name: "x".into(),
                    size: *size,
                    media_type: None,
                    modified_at: None,
                })
                .collect(),
        }
    }

    #[test]
    fn chunks_cover_every_byte_once() {
        const SIZE: u64 = MIN_CHUNK_SIZE;
        let manifest = manifest(&[0, 2 * SIZE, 0, SIZE + 1, 0]);
        let first = manifest.first_chunks();
        let pieces: Vec<_> = (0..manifest.chunks())
            .map(|chunk| manifest.piece(&first, chunk).unwrap())
            .map(|p| (p.place.file, p.place.piece, p.place.last, p.offset, p.size))
            .collect();
        assert_eq!(
            pieces,
            [
                (1, 0, false, 0, SIZE),
                (1, 1, true, SIZE, SIZE),
                (3, 0, false, 0, SIZE),
                (3, 1, true, SIZE, 1),
            ]
        );
        assert_eq!(manifest.piece(&first, 4), None);
        let empty = super::Manifest {
            files: vec![],
            ..manifest
        };
        assert_eq!(empty.piece(&empty.first_chunks(), 0), None);
    }

    #[test]
    fn manifests_outside_the_limits_are_refused() {
        let sealer = Sealer::new(Id::random(), &ContentKey::random());
        let open = |json: &str| Manifest::open(&sealer, &sealer.seal_manifest(json.as_bytes()));
        let invalid = |json: &str| match open(json) {
            Err(Error::Invalid(_)) => {}
            other => panic!("{}: {other:?}", &json[..json.len().min(100)]),
        };
        assert_eq!(
            open(r#"{"v":2,"text":["changed"]}"#),
            Err(Error::UnsupportedVersion)
        );
        invalid("not json");
        invalid(r#"{"created_at":1,"chunk_size":4194304,"text":"x"}"#);
        invalid(r#"{"v":1,"chunk_size":4194304,"text":"no time"}"#);
        invalid(r#"{"v":1,"created_at":null,"chunk_size":4194304,"text":"x"}"#);
        invalid(r#"{"v":1,"Created_At":1,"chunk_size":4194304,"text":"x"}"#);
        invalid(r#"{"v":1,"created_at":1,"chunk_size":4194304,"files":[{"name":"x"}]}"#);
        invalid(r#"{"v":1,"created_at":1,"chunk_size":4194304,"files":[{"size":1}]}"#);
        invalid(r#"{"v":1,"created_at":1,"chunk_size":4194304,"text":"x","tags":[""]}"#);
        invalid(r#"{"v":1,"created_at":1,"text":"no chunk size"}"#);
        for size in [0, 131_072, 4_194_305, 33_554_432] {
            invalid(&format!(
                r#"{{"v":1,"created_at":1,"chunk_size":{size},"text":"x"}}"#
            ));
        }
        invalid(r#"{"v":1,"created_at":1,"chunk_size":4194304}"#);
        invalid(r#"{"v":1,"created_at":1,"chunk_size":4194304,"text":""}"#);
        let long = "x".repeat(MAX_TEXT + 1);
        invalid(&format!(
            r#"{{"v":1,"created_at":1,"chunk_size":4194304,"text":"{long}"}}"#
        ));
        let long = "y".repeat(MAX_TAG_LENGTH + 1);
        invalid(&format!(
            r#"{{"v":1,"created_at":1,"chunk_size":4194304,"text":"x","tags":["{long}"]}}"#
        ));
        let tags = vec!["\"a\""; MAX_TAGS + 1].join(",");
        invalid(&format!(
            r#"{{"v":1,"created_at":1,"chunk_size":4194304,"text":"x","tags":[{tags}]}}"#
        ));
        for (chunk_size, size) in [
            (4 << 20, 1_u64 << 53),
            (MIN_CHUNK_SIZE, 1 << 50),
            (MIN_CHUNK_SIZE, MIN_CHUNK_SIZE << 27),
        ] {
            invalid(&format!(
                r#"{{"v":1,"created_at":1,"chunk_size":{chunk_size},"files":[{{"name":"x","size":{size}}}]}}"#
            ));
        }
        invalid(r#"{"v":1,"created_at":1,"chunk_size":4194304,"files":[{"name":"x","size":-1}]}"#);
        assert!(manifest(&vec![1; MAX_FILES]).validate().is_ok());
        assert!(manifest(&vec![1; MAX_FILES + 1]).validate().is_err());
        assert!(Manifest::open(&sealer, &vec![0; MAX_SEALED_MANIFEST + 1]).is_err());

        let fine =
            open(r#"{"v":1,"created_at":1,"chunk_size":4194304,"text":"hi","new":{"field":1}}"#)
                .unwrap();
        assert_eq!(fine.text.as_deref(), Some("hi"));
        let nulls = open(
            r#"{"v":1,"created_at":1,"chunk_size":4194304,"text":null,"tags":null,
                "files":[{"name":"x","size":1,"type":null,"modified_at":null}]}"#,
        );
        assert_eq!(
            nulls,
            Ok(Manifest {
                created_at: 1,
                chunk_size: 4 << 20,
                ..manifest(&[1])
            })
        );
        invalid(r#"{"v":1,"created_at":1,"chunk_size":4194304,"text":null,"files":null}"#);
        // Fifty characters of any size are fine: the limit counts code points.
        let tag = "\u{1f600}".repeat(MAX_TAG_LENGTH);
        let json =
            format!(r#"{{"v":1,"created_at":1,"chunk_size":4194304,"text":"x","tags":["{tag}"]}}"#);
        assert!(open(&json).is_ok());
    }

    #[test]
    fn a_trailer_needs_a_digest_for_every_file() {
        let sealer = Sealer::new(Id::random(), &ContentKey::random());
        let trailer = Trailer {
            v: 1,
            digests: vec![FileDigest::new(0, MIN_CHUNK_SIZE).finish()],
        };
        let sealed = trailer.seal(&sealer);
        assert_eq!(Trailer::open(&sealer, &sealed, 1), Ok(trailer));
        assert!(Trailer::open(&sealer, &sealed, 2).is_err());
        let newer = sealer.seal_trailer(br#"{"v":2}"#);
        assert_eq!(
            Trailer::open(&sealer, &newer, 1),
            Err(Error::UnsupportedVersion)
        );
    }

    #[test]
    fn a_digest_depends_on_every_piece_and_the_order() {
        let digest = |size, pieces: &[&[u8]]| {
            let mut digest = FileDigest::new(size, MIN_CHUNK_SIZE);
            pieces.iter().for_each(|p| digest.add(&piece_hash(p)));
            digest.finish()
        };
        let size = MIN_CHUNK_SIZE + 1;
        let whole = digest(size, &[b"a", b"b"]);
        assert_ne!(whole, digest(size, &[b"b", b"a"]));
        assert_ne!(whole, digest(size + 1, &[b"a", b"b"]));
    }
}
