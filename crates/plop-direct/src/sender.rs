//! The sender's end.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use bytes::{Bytes, BytesMut};
use tokio::sync::{Semaphore, mpsc};

use crate::message::{Message, PART_HEADER};
use crate::{Error, Line, OVERHEAD, Range, State, UNCONFIRMED, UNCONFIRMED_BYTES};

/// Which chunks the destination has.
pub(crate) type Have = Arc<Mutex<Vec<bool>>>;

/// How much of the room for unconfirmed bytes a sealed chunk takes. Small ones take more than their
/// size, so there's never room for more than 16.
pub(crate) fn room_for(sealed: usize) -> u32 {
    let piece = sealed.saturating_sub(OVERHEAD);
    let room = piece.clamp(UNCONFIRMED_BYTES / UNCONFIRMED, UNCONFIRMED_BYTES);
    u32::try_from(room).expect("64 MiB at most")
}

pub(crate) enum Command {
    Part {
        chunk: u32,
        /// The bytes of the whole chunk.
        total: usize,
        last: bool,
        message: BytesMut,
    },
    Got(u32),
}

/// Sends chunks, one after the other.
pub struct Outgoing {
    pub(crate) commands: mpsc::Sender<Command>,
    pub(crate) have: Have,
    pub(crate) room: Arc<Semaphore>,
    pub(crate) line: Line,
    /// A chunk was left halfway, after which nothing else may be sent.
    pub(crate) torn: bool,
}

impl Outgoing {
    /// Whether the destination already had this chunk when the connection opened.
    pub fn has(&self, chunk: u32) -> bool {
        let have = self.have.lock().unwrap_or_else(PoisonError::into_inner);
        have.get(chunk as usize).copied().unwrap_or(false)
    }

    /// Begins a sealed chunk, once fewer than 16, of 64 MiB together, are waiting to be confirmed. Its parts must all be
    /// sent before the next one: a chunk left halfway ends the connection. A chunk may only be sent
    /// again after its `got`.
    pub async fn begin(&mut self, chunk: u32, sealed: Bytes) -> Result<Parts<'_>, Error> {
        if self.torn {
            return Err(Error::Ended);
        }
        let room = self.room.acquire_many(room_for(sealed.len())).await;
        let room = room.map_err(|_| self.line.why())?;
        let longest = match *self.line.state.borrow() {
            State::Open { longest } => longest,
            _ => return Err(self.line.why()),
        };
        // Given back when the chunk is confirmed.
        room.forget();
        Ok(Parts {
            chunk,
            total: sealed.len(),
            rest: sealed,
            part: longest - PART_HEADER,
            to: self,
        })
    }

    /// Ends the connection. Chunks without a `got` may not have arrived.
    pub async fn close(self) {
        self.line.close().await;
    }
}

/// The parts of the chunk being sent.
pub struct Parts<'a> {
    chunk: u32,
    total: usize,
    rest: Bytes,
    part: usize,
    to: &'a mut Outgoing,
}

impl Parts<'_> {
    /// How many bytes the next part has, or nothing when the chunk is sent. Whoever limits the
    /// speed waits for this many before sending it.
    pub fn next_size(&self) -> Option<usize> {
        (!self.rest.is_empty()).then(|| self.rest.len().min(self.part))
    }

    /// Sends the next part, as soon as the connection has room for it.
    pub async fn send_next(&mut self) -> Result<(), Error> {
        let Some(size) = self.next_size() else {
            return Ok(());
        };
        let place = self.to.commands.reserve().await;
        let place = place.map_err(|_| self.to.line.why())?;
        let number = |n: usize| u32::try_from(n).expect("a sealed chunk is far below 4 GiB");
        let message = Message::Part {
            chunk: self.chunk,
            offset: number(self.total - self.rest.len()),
            total: number(self.total),
            bytes: self.rest.split_to(size),
        };
        place.send(Command::Part {
            chunk: self.chunk,
            total: self.total,
            last: self.rest.is_empty(),
            message: message.write(),
        });
        Ok(())
    }
}

impl Drop for Parts<'_> {
    fn drop(&mut self) {
        if !self.rest.is_empty() {
            self.to.torn = true;
            self.to.line.end.notify_one();
        }
    }
}

/// The chunks the destination has safely stored, as it says so.
pub struct Gots {
    pub(crate) gots: mpsc::UnboundedReceiver<u32>,
    pub(crate) line: Line,
}

impl Gots {
    pub async fn next(&mut self) -> Result<u32, Error> {
        self.gots.recv().await.ok_or_else(|| self.line.why())
    }
}

/// What the destination may say, and when.
pub(crate) struct Rules {
    have: Have,
    ranges: usize,
    pub have_heard: bool,
    any_got: bool,
    /// Chunks sent whole that aren't confirmed yet, and the room each takes.
    unconfirmed: BTreeMap<u32, u32>,
    room: Arc<Semaphore>,
    gots: mpsc::UnboundedSender<u32>,
    /// The app still has parts of the chunk it began.
    halfway: bool,
    /// Something was sent or confirmed since the last look.
    news: bool,
    unsent: usize,
    quiet_since: Instant,
}

impl Rules {
    pub fn new(chunks: u32) -> (Self, Have, Arc<Semaphore>, mpsc::UnboundedReceiver<u32>) {
        let have = Have::new(Mutex::new(vec![false; chunks as usize]));
        let room = Arc::new(Semaphore::new(UNCONFIRMED_BYTES));
        let (gots, heard) = mpsc::unbounded_channel();
        let rules = Self {
            have: have.clone(),
            ranges: 0,
            have_heard: false,
            any_got: false,
            unconfirmed: BTreeMap::new(),
            room: room.clone(),
            gots,
            halfway: false,
            news: false,
            unsent: 0,
            quiet_since: Instant::now(),
        };
        (rules, have, room, heard)
    }

    pub fn sent(&mut self, chunk: u32, total: usize, last: bool) {
        self.news = true;
        self.halfway = !last;
        if last {
            self.unconfirmed.insert(chunk, room_for(total));
        }
    }

    /// Since when the destination takes and confirms nothing, though it's its turn. While the app
    /// holds back the rest of a chunk and all before it left, it's the app's. `unsent` is what
    /// hasn't arrived yet.
    pub fn quiet_since(&mut self, now: Instant, unsent: usize) -> Option<Instant> {
        let waits = unsent > 0 || (!self.unconfirmed.is_empty() && !self.halfway);
        let moved = std::mem::take(&mut self.news) || unsent != self.unsent;
        self.unsent = unsent;
        if moved || !waits {
            self.quiet_since = now;
        }
        waits.then_some(self.quiet_since)
    }

    pub fn hear(&mut self, message: Message) -> Result<(), Error> {
        match message {
            Message::Have(ranges) => self.hear_have(&ranges),
            Message::Got(chunk) => {
                let room = self.unconfirmed.remove(&chunk);
                let room = room.ok_or(Error::Violation("a got for a chunk that wasn't sent"))?;
                self.any_got = true;
                self.news = true;
                self.room.add_permits(room as usize);
                // Nobody has to listen.
                let _ = self.gots.send(chunk);
                Ok(())
            }
            Message::End => Err(Error::Ended),
            Message::Part { .. } => Err(Error::Violation("a chunk, though it only receives")),
        }
    }

    fn hear_have(&mut self, ranges: &[Range]) -> Result<(), Error> {
        if self.any_got {
            return Err(Error::Violation("what it has, long after the start"));
        }
        let mut have = self.have.lock().unwrap_or_else(PoisonError::into_inner);
        self.ranges += ranges.len();
        if self.ranges > have.len() {
            return Err(Error::Violation("more ranges than the transfer has chunks"));
        }
        let rise = |pair: &[Range]| pair[1].0.checked_sub(pair[0].1).is_some_and(|gap| gap > 1);
        if !ranges.windows(2).all(rise) {
            return Err(Error::Violation("ranges that don't rise, or touch"));
        }
        for (first, last) in ranges {
            let range = have.get_mut(*first as usize..=*last as usize);
            range
                .filter(|_| first <= last)
                .ok_or(Error::Violation("chunks the transfer doesn't have"))?
                .fill(true);
        }
        self.have_heard = true;
        Ok(())
    }
}

/// Wakes whoever waits to begin a chunk, however the connection came to its end.
impl Drop for Rules {
    fn drop(&mut self) {
        self.room.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(result: Result<(), Error>) -> bool {
        matches!(result, Err(Error::Violation(_)))
    }

    #[test]
    fn what_the_destination_has_may_come_in_several_messages() {
        let (mut rules, have, ..) = Rules::new(10);
        rules.hear(Message::Have(vec![(0, 2), (9, 9)])).unwrap();
        rules.hear(Message::Have(vec![(5, 5)])).unwrap();
        let have = have.lock().unwrap().clone();
        let numbers: Vec<_> = (0..10).filter(|n| have[*n]).collect();
        assert_eq!(numbers, [0, 1, 2, 5, 9]);
    }

    #[test]
    fn ranges_outside_the_transfer_are_refused() {
        for bad in [(0, 10), (10, 10), (3, 2), (0, u32::MAX), (u32::MAX, 0)] {
            let (mut rules, ..) = Rules::new(10);
            assert!(refused(rules.hear(Message::Have(vec![bad]))), "{bad:?}");
        }
        let (mut rules, ..) = Rules::new(2);
        assert!(refused(rules.hear(Message::Have(vec![(0, 0); 3]))));
    }

    #[test]
    fn only_a_chunk_that_was_sent_can_be_confirmed_and_only_once() {
        let (mut rules, _, room, mut gots) = Rules::new(4);
        room.try_acquire_many(room_for(9 << 20)).unwrap().forget();
        assert!(refused(rules.hear(Message::Got(1))));
        rules.sent(1, 9 << 20, true);
        rules.hear(Message::Got(1)).unwrap();
        assert_eq!(gots.try_recv(), Ok(1));
        assert_eq!(room.available_permits(), UNCONFIRMED_BYTES);
        assert!(refused(rules.hear(Message::Got(1))));
        assert!(refused(rules.hear(Message::Have(vec![]))));
        let part = Message::Part {
            chunk: 0,
            offset: 0,
            total: 1,
            bytes: Bytes::from_static(b"x"),
        };
        assert!(refused(rules.hear(part)));
        assert_eq!(rules.hear(Message::End), Err(Error::Ended));
    }

    #[test]
    fn ranges_rise_and_dont_touch() {
        for bad in [
            vec![(4, 5), (0, 1)],
            vec![(0, 3), (2, 5)],
            vec![(0, 3), (4, 5)],
            vec![(1, 1), (1, 1)],
        ] {
            let (mut rules, ..) = Rules::new(10);
            assert!(refused(rules.hear(Message::Have(bad.clone()))), "{bad:?}");
        }
        let (mut rules, ..) = Rules::new(10);
        rules.hear(Message::Have(vec![(0, 3), (5, 9)])).unwrap();
    }

    #[test]
    fn only_the_destinations_silence_counts() {
        let (mut rules, ..) = Rules::new(9);
        let start = Instant::now();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);
        assert_eq!(rules.quiet_since(at(100), 0), None, "nothing was sent");
        // A chunk goes out slowly, since the app holds back its parts.
        rules.sent(0, 9, false);
        assert_eq!(rules.quiet_since(at(200), 500), Some(at(200)));
        assert_eq!(rules.quiet_since(at(210), 500), Some(at(200)), "it's stuck");
        assert_eq!(rules.quiet_since(at(220), 400), Some(at(220)), "some left");
        assert_eq!(rules.quiet_since(at(300), 0), None, "all left");
        rules.sent(0, 9, true);
        assert_eq!(rules.quiet_since(at(400), 0), Some(at(400)));
        assert_eq!(rules.quiet_since(at(410), 0), Some(at(400)), "no got");
        // The app holds back the next one, halfway.
        rules.sent(1, 9, false);
        assert_eq!(rules.quiet_since(at(500), 0), None);
        assert_eq!(rules.quiet_since(at(600), 0), None);
        rules.sent(1, 9, true);
        assert_eq!(rules.quiet_since(at(700), 0), Some(at(700)));
        rules.hear(Message::Got(1)).unwrap();
        assert_eq!(rules.quiet_since(at(720), 0), Some(at(720)), "one came");
        rules.hear(Message::Got(0)).unwrap();
        assert_eq!(rules.quiet_since(at(800), 0), None, "nothing waits");
    }
}
