use std::borrow::Cow;
use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

use crate::limits::MAX_CHUNK_SIZE;
use crate::{Error, Result};

/// The largest zstd window a receiver accepts, as a power of two: 16 MiB.
const ZSTD_WINDOW_LOG: u32 = 24;
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// How much of a piece is tried before compressing all of it.
const SAMPLE: usize = 64 << 10;

/// How a chunk's data is compressed: the first byte of its plaintext.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    Stored = 0,
    Gzip = 1,
    Zstd = 2,
}

/// Writes a piece as codec byte and data, compressed only where that saves a tenth or more.
pub fn encode_piece(codec: Codec, piece: &[u8]) -> Vec<u8> {
    let compressed = match codec {
        Codec::Stored => None,
        _ if piece.len() > SAMPLE && !pays(codec, &piece[..SAMPLE]) => None,
        _ => compress(codec, piece).ok(),
    };
    match compressed {
        Some(compressed) if saves(compressed.len(), piece.len()) => compressed,
        _ => {
            let mut stored = Vec::with_capacity(1 + piece.len());
            stored.push(Codec::Stored as u8);
            stored.extend_from_slice(piece);
            stored
        }
    }
}

fn pays(codec: Codec, sample: &[u8]) -> bool {
    compress(codec, sample).is_ok_and(|c| saves(c.len(), sample.len()))
}

fn saves(compressed: usize, original: usize) -> bool {
    compressed < original - original / 10
}

fn compress(codec: Codec, piece: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(piece.len() / 2);
    out.push(codec as u8);
    match codec {
        Codec::Stored => out.extend_from_slice(piece),
        Codec::Gzip => {
            let mut encoder = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
            encoder.write_all(piece)?;
            out = encoder.finish()?;
        }
        Codec::Zstd => out.extend_from_slice(&zstd::bulk::compress(piece, 1)?),
    }
    Ok(out)
}

/// Reads a piece that must have exactly `size` bytes, stopping as soon as it has more.
pub fn decode_piece(coded: &[u8], size: u64) -> Result<Cow<'_, [u8]>> {
    if size > MAX_CHUNK_SIZE {
        return Err(Error::WrongSize);
    }
    let (codec, data) = coded
        .split_first()
        .ok_or(Error::Invalid("a chunk is empty"))?;
    let piece = match codec {
        0 => Cow::Borrowed(data),
        1 => Cow::Owned(gunzip(data, size)?),
        2 => Cow::Owned(unzstd(data, size)?),
        other => return Err(Error::UnsupportedCodec(*other)),
    };
    if piece.len() as u64 != size {
        return Err(Error::WrongSize);
    }
    Ok(piece)
}

fn gunzip(data: &[u8], size: u64) -> Result<Vec<u8>> {
    let mut decoder = flate2::bufread::GzDecoder::new(data);
    let piece = read_up_to(&mut decoder, size, data.len())
        .map_err(|_| Error::Invalid("a chunk's gzip data is damaged"))?;
    finish(piece, size, decoder.into_inner())
}

fn unzstd(data: &[u8], size: u64) -> Result<Vec<u8>> {
    const DAMAGED: Error = Error::Invalid("a chunk's zstd data is damaged");
    // A frame of user data, not one of the skippable frames the format also allows.
    if !data.starts_with(&ZSTD_MAGIC) {
        return Err(DAMAGED);
    }
    let mut decoder = zstd::stream::read::Decoder::with_buffer(data)
        .map_err(|_| DAMAGED)?
        .single_frame();
    decoder
        .window_log_max(ZSTD_WINDOW_LOG)
        .map_err(|_| DAMAGED)?;
    let piece = read_up_to(&mut decoder, size, data.len()).map_err(|_| DAMAGED)?;
    finish(piece, size, decoder.finish())
}

/// Reads to the end of the data, or to one byte past `size`: enough to know it's too long. The
/// size is only what the sender says, so the memory taken follows what's really there.
fn read_up_to(reader: &mut impl Read, size: u64, compressed: usize) -> io::Result<Vec<u8>> {
    let most = usize::try_from(size + 1).unwrap_or(usize::MAX);
    let mut piece = Vec::new();
    // Most texts fit in this at once.
    let mut room = compressed.saturating_mul(4).max(64 << 10);
    loop {
        room = room.min(most - piece.len());
        piece.reserve_exact(room);
        let read = reader.by_ref().take(room as u64).read_to_end(&mut piece)?;
        if read < room || piece.len() == most {
            return Ok(piece);
        }
        room = piece.len();
    }
}

fn finish(piece: Vec<u8>, size: u64, rest: &[u8]) -> Result<Vec<u8>> {
    if piece.len() as u64 > size {
        return Err(Error::WrongSize);
    }
    if !rest.is_empty() {
        return Err(Error::Invalid("a chunk has data after its end"));
    }
    Ok(piece)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text() -> Vec<u8> {
        b"plop ".repeat(40_000)
    }

    #[test]
    fn pieces_come_back_and_only_at_their_size() {
        let noise: Vec<u8> = (0..4096).flat_map(|_| crate::random::<32>()).collect();
        for (codec, data, want) in [
            (Codec::Stored, text(), Codec::Stored),
            (Codec::Gzip, text(), Codec::Gzip),
            (Codec::Zstd, text(), Codec::Zstd),
            (Codec::Gzip, noise.clone(), Codec::Stored),
            (Codec::Zstd, noise, Codec::Stored),
            (Codec::Gzip, b"x".to_vec(), Codec::Stored),
            (Codec::Zstd, vec![], Codec::Stored),
        ] {
            let coded = encode_piece(codec, &data);
            assert_eq!(coded[0], want as u8);
            let size = data.len() as u64;
            assert_eq!(decode_piece(&coded, size).unwrap(), data);
            for wrong in [0, size.wrapping_sub(1), size + 1, u64::MAX] {
                if wrong != size {
                    assert_eq!(decode_piece(&coded, wrong), Err(Error::WrongSize));
                }
            }
        }
    }

    #[test]
    fn anything_after_the_end_is_refused() {
        for codec in [Codec::Gzip, Codec::Zstd] {
            let one = compress(codec, &text()).unwrap();
            let size = text().len() as u64;
            for extra in [&one[1..], b"junk", b"\0"] {
                let coded = [&one[..], extra].concat();
                assert_eq!(
                    decode_piece(&coded, size),
                    Err(Error::Invalid("a chunk has data after its end")),
                    "{codec:?}"
                );
            }
            // Two halves that together have the right size are still two members or frames.
            let half = compress(codec, &text()[..text().len() / 2]).unwrap();
            assert!(decode_piece(&[&half[..], &half[1..]].concat(), size).is_err());
        }
    }

    #[test]
    fn damaged_data_is_refused() {
        for codec in [Codec::Gzip, Codec::Zstd] {
            let good = compress(codec, &text()).unwrap();
            let size = text().len() as u64;
            assert!(decode_piece(&good[..good.len() - 1], size).is_err(), "cut");
            assert!(
                decode_piece(&good[..1], size).is_err(),
                "nothing but a codec"
            );
        }
        let mut wrong_checksum = compress(Codec::Gzip, &text()).unwrap();
        let end = wrong_checksum.len();
        wrong_checksum[end - 8] ^= 1;
        assert!(decode_piece(&wrong_checksum, text().len() as u64).is_err());

        assert_eq!(
            decode_piece(b"", 0),
            Err(Error::Invalid("a chunk is empty"))
        );
        assert_eq!(decode_piece(&[9, 1], 1), Err(Error::UnsupportedCodec(9)));
    }

    #[test]
    fn a_small_chunk_cant_expand_past_its_size() {
        let bomb = vec![0; 16 << 20];
        for codec in [Codec::Gzip, Codec::Zstd] {
            let coded = compress(codec, &bomb).unwrap();
            assert!(coded.len() < 1 << 18);
            assert_eq!(decode_piece(&coded, 1 << 20), Err(Error::WrongSize));
        }
    }

    #[test]
    fn a_claimed_size_takes_no_memory() {
        let (claimed, data) = (MAX_CHUNK_SIZE, [7; 100]);
        let piece = read_up_to(&mut &data[..], claimed, 50).unwrap();
        assert_eq!(piece, data);
        assert!(piece.capacity() < 1 << 17);
        // What's really there grows no further than the size.
        let much = vec![7; 1 << 20];
        let piece = read_up_to(&mut &much[..], 1 << 20, 100).unwrap();
        assert_eq!((piece.len(), piece.capacity()), (1 << 20, (1 << 20) + 1));
    }

    #[test]
    fn zstd_frames_with_a_large_window_or_no_data_are_refused() {
        let mut encoder = zstd::stream::write::Encoder::new(vec![Codec::Zstd as u8], 1).unwrap();
        encoder.window_log(25).unwrap();
        encoder.write_all(&text()).unwrap();
        let coded = encoder.finish().unwrap();
        assert!(decode_piece(&coded, text().len() as u64).is_err());

        let frame = compress(Codec::Zstd, &text()).unwrap();
        let skippable = [&[2, 0x50, 0x2a, 0x4d, 0x18, 0, 0, 0, 0][..], &frame[1..]].concat();
        assert!(decode_piece(&skippable, text().len() as u64).is_err());
    }
}
