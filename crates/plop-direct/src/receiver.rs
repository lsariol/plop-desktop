//! The destination's end.

use std::collections::BTreeSet;

use bytes::Bytes;
use plop_protocol::SEAL_OVERHEAD;
use tokio::sync::mpsc;

use crate::message::Message;
use crate::sender::Command;
use crate::{Chunks, Error, Line, Range, UNCONFIRMED};

/// What a sealed chunk has more than its piece: the seal, and the byte that names the compression.
const OVERHEAD: u64 = SEAL_OVERHEAD as u64 + 1;

/// A sealed chunk that's all there. Opening it proves whether it's right.
#[derive(Clone, PartialEq, Eq)]
pub struct Chunk {
    pub number: u32,
    pub sealed: Vec<u8>,
}

/// One part of a chunk.
#[derive(Clone, PartialEq, Eq)]
pub struct Arrived {
    pub number: u32,
    /// How many bytes the whole sealed chunk has.
    pub total: usize,
    /// How many of them came now. Whoever limits the speed waits for this many before taking the
    /// next part.
    pub bytes: usize,
    /// Whether it's of a chunk that isn't stored yet.
    pub is_new: bool,
    /// The chunk, if this was its last part. One that's stored already isn't given again: it's
    /// confirmed without asking.
    pub chunk: Option<Chunk>,
}

/// Receives chunks. While nobody asks for the next part, at most about 20 MiB are kept, and then the
/// sender has to wait.
pub struct Incoming {
    pub(crate) parts: mpsc::Receiver<Part>,
    pub(crate) line: Line,
    pub(crate) sealed: Vec<u8>,
}

impl Incoming {
    /// The next part, or nothing if the sender ended the connection. Giving up waiting loses
    /// nothing. When the connection is gone, what arrived before still comes, except what's more
    /// than 16 MiB behind.
    pub async fn next(&mut self) -> Result<Option<Arrived>, Error> {
        let Some(part) = self.parts.recv().await else {
            return match self.line.why() {
                Error::Ended => Ok(None),
                why => Err(why),
            };
        };
        if part.is_new {
            if self.sealed.is_empty() {
                self.sealed.reserve_exact(part.total);
            }
            self.sealed.extend_from_slice(&part.bytes);
        }
        let chunk = (part.is_new && part.last).then(|| Chunk {
            number: part.chunk,
            sealed: std::mem::take(&mut self.sealed),
        });
        Ok(Some(Arrived {
            number: part.chunk,
            total: part.total,
            bytes: part.bytes.len(),
            is_new: part.is_new,
            chunk,
        }))
    }

    /// Ends the connection, after what was confirmed is on its way.
    pub async fn close(self) {
        self.line.close().await;
    }
}

/// Confirms chunks to the sender.
#[derive(Clone)]
pub struct Stored {
    pub(crate) commands: mpsc::Sender<Command>,
    pub(crate) line: Line,
}

impl Stored {
    /// Says that a chunk is safely stored. The sender goes on while at most 16 aren't.
    pub async fn got(&self, chunk: u32) -> Result<(), Error> {
        let sent = self.commands.send(Command::Got(chunk)).await;
        sent.map_err(|_| self.line.why())
    }
}

/// A checked part of a chunk, which follows the one before it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Part {
    pub chunk: u32,
    total: usize,
    pub last: bool,
    /// The chunk isn't stored yet.
    pub is_new: bool,
    bytes: Bytes,
}

struct Current {
    is_new: bool,
    chunk: u32,
    received: u32,
    total: u32,
}

/// What the sender may say, and when.
pub(crate) struct Rules {
    pub chunks: Chunks,
    current: Option<Current>,
    /// Chunks that arrived whole and aren't confirmed yet.
    unconfirmed: BTreeSet<u32>,
    /// Chunks confirmed on this connection.
    confirmed: BTreeSet<u32>,
}

impl Rules {
    pub fn new(mut chunks: Chunks) -> Self {
        chunks.have = in_order(chunks.have);
        Self {
            chunks,
            current: None,
            unconfirmed: BTreeSet::new(),
            confirmed: BTreeSet::new(),
        }
    }

    fn has(&self, chunk: u32) -> bool {
        let have = &self.chunks.have;
        let after = have.partition_point(|(first, _)| *first <= chunk);
        let had = after > 0 && chunk <= have[after - 1].1;
        had || self.confirmed.contains(&chunk)
    }

    /// Whether this chunk waited to be confirmed. The sender only expects a `got` for one that did.
    pub fn confirm(&mut self, chunk: u32) -> bool {
        let waited = self.unconfirmed.remove(&chunk);
        if waited {
            self.confirmed.insert(chunk);
        }
        waited
    }

    pub fn hear(&mut self, message: Message) -> Result<Part, Error> {
        match message {
            Message::Part {
                chunk,
                offset,
                total,
                bytes,
            } => self.hear_part(chunk, offset, total, bytes),
            Message::End => Err(Error::Ended),
            Message::Have(_) | Message::Got(_) => {
                Err(Error::Violation("a message only the destination may send"))
            }
        }
    }

    fn hear_part(
        &mut self,
        chunk: u32,
        offset: u32,
        total: u32,
        bytes: Bytes,
    ) -> Result<Part, Error> {
        let mut current = match self.current.take() {
            Some(current) => current,
            None => self.begin(chunk, total)?,
        };
        if (current.chunk, current.total, current.received) != (chunk, total, offset) {
            return Err(Error::Violation("a part that doesn't follow the last one"));
        }
        let left = (total - current.received) as usize;
        if bytes.is_empty() || bytes.len() > left {
            return Err(Error::Violation("a part of a wrong size"));
        }
        let last = bytes.len() == left;
        let is_new = current.is_new;
        if last && is_new {
            self.unconfirmed.insert(chunk);
        } else if !last {
            current.received += u32::try_from(bytes.len()).expect("less than what's left");
            self.current = Some(current);
        }
        Ok(Part {
            chunk,
            total: total as usize,
            last,
            is_new,
            bytes,
        })
    }

    fn begin(&self, chunk: u32, total: u32) -> Result<Current, Error> {
        let size = (self.chunks.piece_size)(chunk)
            .ok_or(Error::Violation("a chunk the transfer doesn't have"))?;
        if u64::from(total) > size + OVERHEAD {
            return Err(Error::Violation("a chunk that's too large"));
        }
        if self.unconfirmed.contains(&chunk) {
            return Err(Error::Violation("a chunk it sent already"));
        }
        if self.unconfirmed.len() >= UNCONFIRMED {
            return Err(Error::Violation("more chunks than may be unconfirmed"));
        }
        Ok(Current {
            is_new: !self.has(chunk),
            chunk,
            received: 0,
            total,
        })
    }
}

/// Ranges as the protocol wants them: rising, and not touching each other.
fn in_order(mut ranges: Vec<Range>) -> Vec<Range> {
    ranges.retain(|(first, last)| first <= last);
    ranges.sort_unstable();
    let mut joined: Vec<Range> = Vec::with_capacity(ranges.len());
    for (first, last) in ranges {
        match joined.last_mut() {
            Some((_, end)) if first <= end.saturating_add(1) => *end = last.max(*end),
            _ => joined.push((first, last)),
        }
    }
    joined
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const PIECE: u64 = 1000;

    /// A transfer of 20 chunks of 1000 bytes.
    fn rules() -> Rules {
        having(vec![])
    }

    fn having(have: Vec<Range>) -> Rules {
        let piece_size = Box::new(|chunk| (chunk < 20).then_some(PIECE));
        Rules::new(Chunks { have, piece_size })
    }

    fn part(chunk: u32, offset: u32, total: u32, size: usize) -> Message {
        Message::Part {
            chunk,
            offset,
            total,
            bytes: vec![7; size].into(),
        }
    }

    #[test]
    fn parts_follow_each_other() {
        let mut rules = rules();
        assert!(!rules.hear(part(3, 0, 1029, 1000)).unwrap().last);
        assert!(rules.hear(part(3, 1000, 1029, 29)).unwrap().last);
        assert!(!rules.hear(part(1, 0, 5, 4)).unwrap().last);
        assert!(rules.confirm(3));
        assert!(!rules.confirm(3) && !rules.confirm(1));
    }

    #[test]
    fn anything_else_is_refused() {
        let begun = part(3, 0, 1029, 1000);
        for (bad, why) in [
            (part(3, 999, 1029, 29), "an overlap"),
            (part(3, 1001, 1029, 28), "a gap"),
            (part(3, 1000, 1028, 28), "another size"),
            (part(4, 0, 1029, 29), "another chunk"),
            (part(3, 1000, 1029, 30), "too much"),
            (part(3, 1000, 1029, 0), "nothing"),
            (Message::Got(3), "a got"),
            (Message::Have(vec![]), "a have"),
        ] {
            let mut rules = rules();
            rules.hear(begun.clone()).unwrap();
            assert!(matches!(rules.hear(bad), Err(Error::Violation(_))), "{why}");
        }
        for (bad, why) in [
            (part(20, 0, 10, 10), "no such chunk"),
            (part(0, 0, 1030, 10), "larger than its piece"),
            (part(0, 1, 10, 9), "not from the start"),
            (part(0, 0, 0, 0), "an empty chunk"),
            (part(0, u32::MAX, u32::MAX, 1), "a size that overflows"),
        ] {
            assert!(
                matches!(rules().hear(bad), Err(Error::Violation(_))),
                "{why}"
            );
        }
    }

    #[test]
    fn at_most_16_chunks_wait_for_a_got() {
        let mut rules = rules();
        for chunk in 0..16 {
            rules.hear(part(chunk, 0, 1, 1)).unwrap();
        }
        let too_many = rules.hear(part(16, 0, 1, 1));
        assert!(matches!(too_many, Err(Error::Violation(_))));
        assert!(rules.confirm(5));
        rules.hear(part(16, 0, 1, 1)).unwrap();
    }

    #[test]
    fn a_chunk_it_has_isnt_given_again() {
        let mut rules = having(vec![(4, 6)]);
        assert!(rules.hear(part(3, 0, 1, 1)).unwrap().is_new);
        assert!(matches!(
            rules.hear(part(3, 0, 1, 1)),
            Err(Error::Violation(_))
        ));
        assert!(rules.confirm(3));
        for chunk in 3..=6 {
            assert!(!rules.hear(part(chunk, 0, 2, 1)).unwrap().is_new);
            assert!(!rules.hear(part(chunk, 1, 2, 1)).unwrap().is_new);
            assert!(!rules.confirm(chunk));
        }
        assert!(rules.hear(part(7, 0, 1, 1)).unwrap().is_new);
    }

    #[test]
    fn what_it_has_is_told_in_order() {
        let mixed = vec![(8, 9), (0, 2), (3, 3), (5, 4), (1, 1), (6, 6), (12, 20)];
        assert_eq!(in_order(mixed), [(0, 3), (6, 6), (8, 9), (12, 20)]);
        assert_eq!(in_order(vec![(0, u32::MAX), (7, 7)]), [(0, u32::MAX)]);
    }

    proptest! {
        /// However a sender mixes its parts, no chunk gets larger than it may be.
        #[test]
        fn a_chunk_never_outgrows_its_piece(
            parts in proptest::collection::vec((0..3u32, 0..1200u32, 0..1200u32, 0..1200usize), 1..50),
        ) {
            let mut rules = rules();
            let mut collected = 0;
            for (chunk, offset, total, size) in parts {
                let Ok(part) = rules.hear(part(chunk, offset, total, size)) else { break };
                collected += part.bytes.len();
                prop_assert!(collected as u64 <= PIECE + OVERHEAD);
                prop_assert_eq!(part.last, collected == part.total);
                if part.last { collected = 0 }
            }
        }
    }
}
