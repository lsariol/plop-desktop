//! What the two devices say on the channel: one kind byte, then big-endian numbers.

use bytes::{BufMut, Bytes, BytesMut};

use crate::Error;

const PART: u8 = 1;
const HAVE: u8 = 2;
const GOT: u8 = 3;
const END: u8 = 4;
/// What a part has in front of its bytes.
pub(crate) const PART_HEADER: usize = 13;
const HAVE_HEADER: usize = 5;
const RANGE: usize = 8;

/// Chunks from the first number to the last, both included.
pub type Range = (u32, u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Message {
    /// A piece of a sealed chunk that has `total` bytes, from `offset`.
    Part {
        chunk: u32,
        offset: u32,
        total: u32,
        bytes: Bytes,
    },
    /// The chunks the destination already has.
    Have(Vec<Range>),
    /// A chunk is safely stored.
    Got(u32),
    /// The rest goes through the server.
    End,
}

impl Message {
    pub fn read(mut message: Bytes) -> Result<Self, Error> {
        let malformed = || Error::Violation("a message that isn't one of the protocol's");
        if message.is_empty() {
            return Err(malformed());
        }
        let kind = message.split_to(1)[0];
        let number = |message: &mut Bytes| {
            if message.len() < 4 {
                return Err(malformed());
            }
            let bytes = message.split_to(4);
            Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        };
        let read = match kind {
            PART => {
                return Ok(Self::Part {
                    chunk: number(&mut message)?,
                    offset: number(&mut message)?,
                    total: number(&mut message)?,
                    bytes: message,
                });
            }
            HAVE => {
                let count = number(&mut message)? as usize;
                // The count is compared with what's there before anything is made for it.
                let (pairs, rest) = message.as_chunks::<RANGE>();
                if !rest.is_empty() || pairs.len() != count {
                    return Err(malformed());
                }
                let ranges = pairs.iter().map(|[a, b, c, d, e, f, g, h]| {
                    let first = u32::from_be_bytes([*a, *b, *c, *d]);
                    (first, u32::from_be_bytes([*e, *f, *g, *h]))
                });
                return Ok(Self::Have(ranges.collect()));
            }
            GOT => Self::Got(number(&mut message)?),
            END => Self::End,
            _ => return Err(malformed()),
        };
        if message.is_empty() {
            Ok(read)
        } else {
            Err(malformed())
        }
    }

    pub fn write(&self) -> BytesMut {
        let mut out = BytesMut::new();
        match self {
            Self::Part {
                chunk,
                offset,
                total,
                bytes,
            } => {
                out.reserve(PART_HEADER + bytes.len());
                out.put_u8(PART);
                out.put_u32(*chunk);
                out.put_u32(*offset);
                out.put_u32(*total);
                out.put_slice(bytes);
            }
            Self::Have(ranges) => {
                out.reserve(HAVE_HEADER + ranges.len() * RANGE);
                out.put_u8(HAVE);
                out.put_u32(u32::try_from(ranges.len()).expect("split to fit a message"));
                for (first, last) in ranges {
                    out.put_u32(*first);
                    out.put_u32(*last);
                }
            }
            Self::Got(chunk) => {
                out.put_u8(GOT);
                out.put_u32(*chunk);
            }
            Self::End => out.put_u8(END),
        }
        out
    }

    /// Everything the destination has, in messages of at most `limit` bytes. There's always one,
    /// since the sender waits for it.
    pub fn have(ranges: &[Range], limit: usize) -> Vec<Self> {
        if ranges.is_empty() {
            return vec![Self::Have(Vec::new())];
        }
        let fit = (limit.saturating_sub(HAVE_HEADER) / RANGE).max(1);
        let messages = ranges.chunks(fit).map(|part| Self::Have(part.to_vec()));
        messages.collect()
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn read(bytes: &[u8]) -> Result<Message, Error> {
        Message::read(Bytes::copy_from_slice(bytes))
    }

    #[test]
    fn messages_look_as_the_protocol_says() {
        let part = Message::Part {
            chunk: 1,
            offset: 0x0203,
            total: 0x0405_0607,
            bytes: Bytes::from_static(b"ab"),
        };
        let written = b"\x01\0\0\0\x01\0\0\x02\x03\x04\x05\x06\x07ab";
        assert_eq!(&part.write()[..], written);
        let have = Message::Have(vec![(0, 2), (7, 7)]);
        let written = b"\x02\0\0\0\x02\0\0\0\0\0\0\0\x02\0\0\0\x07\0\0\0\x07";
        assert_eq!(&have.write()[..], written);
        assert_eq!(&Message::Got(258).write()[..], b"\x03\0\0\x01\x02");
        assert_eq!(&Message::End.write()[..], b"\x04");
    }

    #[test]
    fn a_long_list_is_split_and_an_empty_one_still_sent() {
        assert_eq!(Message::have(&[], 65536), [Message::Have(vec![])]);
        let ranges: Vec<Range> = (0..20_000).map(|n| (n * 2, n * 2)).collect();
        let messages = Message::have(&ranges, 65536);
        assert_eq!(messages.len(), 3);
        let mut back = Vec::new();
        for message in &messages {
            let written = message.write();
            assert!(written.len() <= 65536);
            let Ok(Message::Have(ranges)) = Message::read(written.freeze()) else {
                panic!("not read back");
            };
            back.extend(ranges);
        }
        assert_eq!(back, ranges);
    }

    #[test]
    fn a_count_that_doesnt_fit_is_refused() {
        for bad in [
            &b""[..],
            b"\x00",
            b"\x05",
            b"\x01\0\0\0\x01\0\0\0\0\0\0\0",
            b"\x02\0\0\0",
            b"\x02\xff\xff\xff\xff",
            b"\x02\0\0\0\x01\0\0\0\0",
            b"\x02\0\0\0\0\0\0\0\0\0\0\0\0",
            b"\x03\0\0\0",
            b"\x03\0\0\0\x01\0",
            b"\x04\0",
        ] {
            assert!(read(bad).is_err(), "{bad:?}");
        }
    }

    fn any_message() -> impl Strategy<Value = Message> {
        let bytes = proptest::collection::vec(any::<u8>(), 0..2000);
        prop_oneof![
            (any::<u32>(), any::<u32>(), any::<u32>(), bytes).prop_map(
                |(chunk, offset, total, bytes)| Message::Part {
                    chunk,
                    offset,
                    total,
                    bytes: bytes.into()
                }
            ),
            proptest::collection::vec(any::<Range>(), 0..200).prop_map(Message::Have),
            any::<u32>().prop_map(Message::Got),
            Just(Message::End),
        ]
    }

    proptest! {
        /// Whatever arrives is refused or has exactly one spelling, and never more than arrived.
        #[test]
        fn anything_can_arrive(kind in 0..6u8, rest in proptest::collection::vec(any::<u8>(), 0..600)) {
            let bytes = [&[kind], &rest[..]].concat();
            if let Ok(message) = read(&bytes) {
                prop_assert_eq!(&message.write()[..], &bytes[..]);
            }
        }

        #[test]
        fn messages_come_back(message in any_message()) {
            prop_assert_eq!(Message::read(message.write().freeze()), Ok(message));
        }
    }
}
