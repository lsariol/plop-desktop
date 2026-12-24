//! Which piece moves next, and how many do at once. Every piece asks here first, whatever its
//! transfer, direction or route, so memory stays bounded however much there is to move.
//!
//! Pieces of small transfers go first, and have room of their own that large ones never fill. After
//! them, the transfer with the fewest pieces on their way is next.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use plop_protocol::Id;
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::api::Code;
use crate::engine::{Backoff, lock};
use crate::error::Error;
use crate::events::retry_after;
use crate::pace::Pace;
use crate::view::Limits;

/// A transfer up to this size is small: a message's pictures, a few documents.
const SMALL_TRANSFER: u64 = 8 << 20;
/// The most bytes of large transfers' pieces at once: eight of the usual size.
const LARGE_BYTES: u64 = 32 << 20;
/// What small ones may use on top.
const SMALL_BYTES: u64 = 8 << 20;
/// With a limit, no more is begun at once than so many seconds take. The server gives each piece
/// five minutes, and a pause loses what's halfway.
const AHEAD: u64 = 20;

/// Whether a transfer goes ahead of others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Class {
    Small,
    Large,
}

impl Class {
    pub fn of(total_bytes: u64) -> Self {
        match total_bytes <= SMALL_TRANSFER {
            true => Self::Small,
            false => Self::Large,
        }
    }
}

/// Where a piece takes up a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
    /// To the server.
    Upload,
    /// From the server.
    Download,
}

impl Lane {
    /// The most requests of large transfers at once, and what small ones may use on top. Small ones
    /// may use all but one, so a stream of them never stops a large one for good.
    ///
    /// The server allows 16 uploads and may count ones whose connection died for minutes, so there
    /// has to be room for a second round.
    fn places(self) -> (usize, usize) {
        match self {
            Self::Upload => (5, 2),
            Self::Download => (8, 2),
        }
    }
}

/// What a piece needs to move.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Need {
    pub transfer: Id,
    pub class: Class,
    pub lane: Lane,
    pub bytes: u64,
}

/// What all transfers share: their turns, and how fast bytes may go.
pub(crate) struct Traffic {
    pub queue: Arc<Queue>,
    pub up: Arc<Pace>,
    pub down: Arc<Pace>,
}

impl Traffic {
    pub fn new(limits: Limits) -> Self {
        Self {
            queue: Queue::new(limits),
            up: Arc::new(Pace::new(limits.up)),
            down: Arc::new(Pace::new(limits.down)),
        }
    }

    /// How long a chunk waits, without its turn, before it's tried again. None if what went wrong
    /// isn't only about this chunk.
    pub fn retry_in(&self, lane: Lane, error: &Error, backoff: &mut Backoff) -> Option<Duration> {
        let wait = |backoff: &mut Backoff| {
            let asked = retry_after(error).unwrap_or_default();
            asked.max(backoff.next())
        };
        match error.code() {
            // There may be room for other transfers.
            Some(Code::BufferFull) => Some(wait(backoff)),
            Some(Code::RateLimited) => {
                self.queue.hold(lane, wait(backoff));
                Some(Duration::ZERO)
            }
            _ => {
                if matches!(error, Error::Network(_)) {
                    self.queue.learn(lane, false);
                }
                None
            }
        }
    }

    pub fn set_limits(&self, limits: Limits) {
        self.queue.set_limits(limits);
        self.up.set_limit(limits.up);
        self.down.set_limit(limits.down);
    }
}

pub(crate) struct Queue(Mutex<State>);

struct State {
    /// Everyone who asked, in that order.
    asked: BTreeMap<u64, Asked>,
    next: u64,
    /// Pieces on their way, by transfer.
    moving: HashMap<Id, usize>,
    /// Bytes on their way: of large transfers, and all.
    bytes: (u64, u64),
    upload: LaneState,
    download: LaneState,
}

struct Asked {
    need: Need,
    /// None once it may move.
    waits: Option<oneshot::Sender<()>>,
}

struct LaneState {
    /// Requests on their way: of large transfers, and all.
    used: (usize, usize),
    /// How many large ones the network manages at once. It falls when they fail.
    window: usize,
    /// Bytes of large ones on their way.
    bytes: u64,
    limit: Option<u64>,
    /// The server asked to wait until then.
    held_until: Option<Instant>,
}

impl LaneState {
    fn new(lane: Lane, limit: Option<u64>) -> Self {
        Self {
            used: (0, 0),
            window: lane.places().0,
            bytes: 0,
            limit,
            held_until: None,
        }
    }

    fn has_room(&self, lane: Lane, need: &Need, now: Instant) -> bool {
        if self.held_until.is_some_and(|until| until > now) {
            return false;
        }
        let (large, extra) = lane.places();
        if self.used.1 >= large + extra {
            return false;
        }
        let ahead = self.limit.map(|limit| limit * AHEAD);
        match need.class {
            Class::Small => self.used.1 - self.used.0 < large + extra - 1,
            Class::Large => {
                self.used.0 < self.window
                    // One always may, however slow the limit is.
                    && (self.bytes == 0
                        || ahead.is_none_or(|ahead| self.bytes + need.bytes <= ahead))
            }
        }
    }
}

impl State {
    fn lane(&mut self, lane: Lane) -> &mut LaneState {
        match lane {
            Lane::Upload => &mut self.upload,
            Lane::Download => &mut self.download,
        }
    }

    /// Whether there's memory for it.
    fn has_memory(&self, need: &Need) -> bool {
        self.bytes.1 + need.bytes <= LARGE_BYTES + SMALL_BYTES
            && (need.class == Class::Small || self.bytes.0 + need.bytes <= LARGE_BYTES)
    }

    fn take(&mut self, need: &Need) {
        let is_large = need.class == Class::Large;
        *self.moving.entry(need.transfer).or_default() += 1;
        self.bytes.1 += need.bytes;
        self.bytes.0 += if is_large { need.bytes } else { 0 };
        let lane = self.lane(need.lane);
        lane.used.1 += 1;
        lane.used.0 += usize::from(is_large);
        lane.bytes += if is_large { need.bytes } else { 0 };
    }

    fn give_back(&mut self, need: &Need) {
        let is_large = need.class == Class::Large;
        if let Some(moving) = self.moving.get_mut(&need.transfer) {
            *moving -= 1;
            if *moving == 0 {
                self.moving.remove(&need.transfer);
            }
        }
        self.bytes.1 -= need.bytes;
        self.bytes.0 -= if is_large { need.bytes } else { 0 };
        let lane = self.lane(need.lane);
        lane.used.1 -= 1;
        lane.used.0 -= usize::from(is_large);
        lane.bytes -= if is_large { need.bytes } else { 0 };
    }

    /// Lets everyone move for whom there's room, the most urgent first.
    fn let_go(&mut self) {
        let now = Instant::now();
        loop {
            let waiting = self.asked.iter().filter(|(_, a)| a.waits.is_some());
            let mut waiting: Vec<(Class, usize, u64)> = waiting
                .map(|(number, asked)| {
                    let moving = self.moving.get(&asked.need.transfer);
                    (asked.need.class, moving.copied().unwrap_or(0), *number)
                })
                .collect();
            waiting.sort_unstable();
            let next = waiting.into_iter().find_map(|(_, _, number)| {
                let need = self.asked[&number].need;
                if !self.lane(need.lane).has_room(need.lane, &need, now) {
                    return None;
                }
                // Nobody overtakes one that only lacks memory, or it might never get any.
                Some(self.has_memory(&need).then_some((number, need)))
            });
            let Some(Some((number, need))) = next else {
                return;
            };
            self.take(&need);
            let asked = self.asked.get_mut(&number).expect("it was just found");
            if let Some(waits) = asked.waits.take() {
                // One that stopped waiting gives its place back by itself.
                let _ = waits.send(());
            }
        }
    }
}

impl Queue {
    pub fn new(limits: Limits) -> Arc<Self> {
        Arc::new(Self(Mutex::new(State {
            asked: BTreeMap::new(),
            next: 0,
            moving: HashMap::new(),
            bytes: (0, 0),
            upload: LaneState::new(Lane::Upload, limits.up),
            download: LaneState::new(Lane::Download, limits.down),
        })))
    }

    /// Waits until a piece may move. It has its place until the turn is dropped.
    pub async fn turn(self: &Arc<Self>, need: Need) -> Turn {
        let (waits, ready) = oneshot::channel();
        let turn = {
            let mut state = lock(&self.0);
            let number = state.next;
            state.next += 1;
            let waits = Some(waits);
            state.asked.insert(number, Asked { need, waits });
            state.let_go();
            Turn {
                queue: self.clone(),
                number,
            }
        };
        ready.await.expect("nobody else removes who asked");
        turn
    }

    pub fn set_limits(&self, limits: Limits) {
        let mut state = lock(&self.0);
        state.upload.limit = limits.up;
        state.download.limit = limits.down;
        state.let_go();
    }

    /// Lets nothing begin in a lane for as long as the server asked.
    pub fn hold(self: &Arc<Self>, lane: Lane, wait: Duration) {
        let until = Instant::now() + wait;
        let mut state = lock(&self.0);
        let held = &mut state.lane(lane).held_until;
        if held.is_some_and(|held| held >= until) {
            return;
        }
        *held = Some(until);
        drop(state);
        let queue = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep_until(until).await;
            if let Some(queue) = queue.upgrade() {
                lock(&queue.0).let_go();
            }
        });
    }

    /// Learns from how a large piece fared: a slow or failing network gets fewer at once.
    pub fn learn(&self, lane: Lane, went_well: bool) {
        let mut state = lock(&self.0);
        let known = state.lane(lane);
        known.window = match went_well {
            true => (known.window + 1).min(lane.places().0),
            false => (known.window / 2).max(1),
        };
        state.let_go();
    }
}

/// A piece's place among those that move.
pub(crate) struct Turn {
    queue: Arc<Queue>,
    number: u64,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = lock(&self.queue.0);
        let asked = state.asked.remove(&self.number);
        if let Some(Asked { need, waits: None }) = asked {
            state.give_back(&need);
        }
        state.let_go();
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};

    use super::*;

    const PIECE: u64 = 4 << 20;

    type Asking = Pin<Box<dyn Future<Output = Turn>>>;

    /// Asks at once, so the order of these calls is the order in the queue.
    fn ask(queue: &Arc<Queue>, transfer: u8, class: Class, lane: Lane, bytes: u64) -> Asking {
        let need = Need {
            transfer: plop_protocol::Fixed([transfer; 16]),
            class,
            lane,
            bytes,
        };
        let queue = queue.clone();
        let mut asking: Asking = Box::pin(async move {
            let turn = queue.turn(need);
            let mut turn = std::pin::pin!(turn);
            // Asked now, answered when it is looked at again.
            let first = std::future::poll_fn(|cx| Poll::Ready(turn.as_mut().poll(cx))).await;
            tokio::task::yield_now().await;
            match first {
                Poll::Ready(turn) => turn,
                Poll::Pending => turn.await,
            }
        });
        assert!(poll(&mut asking).is_none());
        asking
    }

    fn poll(asking: &mut Asking) -> Option<Turn> {
        let mut cx = Context::from_waker(Waker::noop());
        match asking.as_mut().poll(&mut cx) {
            Poll::Ready(turn) => Some(turn),
            Poll::Pending => None,
        }
    }

    fn poll_all(asking: &mut Vec<Asking>) -> Vec<Turn> {
        let mut turns = Vec::new();
        asking.retain_mut(|one| match poll(one) {
            Some(turn) => {
                turns.push(turn);
                false
            }
            None => true,
        });
        turns
    }

    fn upload(queue: &Arc<Queue>, transfer: u8) -> Asking {
        ask(queue, transfer, Class::Large, Lane::Upload, PIECE)
    }

    fn whose(turn: &Turn) -> u8 {
        lock(&turn.queue.0).asked[&turn.number].need.transfer.0[0]
    }

    #[tokio::test]
    async fn large_ones_share_what_there_is_and_small_ones_find_room() {
        let queue = Queue::new(Limits::default());
        let mut waiting: Vec<_> = (0..8).map(|_| upload(&queue, 1)).collect();
        waiting.extend((0..8).map(|_| upload(&queue, 2)));
        let mut turns = poll_all(&mut waiting);
        assert_eq!(turns.len(), 5);
        // The second transfer gets its share as soon as there is any.
        turns.pop();
        turns.pop();
        let next = poll_all(&mut waiting);
        assert_eq!(next.iter().map(whose).collect::<Vec<_>>(), [2, 2]);

        // A small one goes at once, and before large ones that waited longer.
        let mut small = ask(&queue, 3, Class::Small, Lane::Upload, 1 << 20);
        let first = poll(&mut small).expect("there is room for small ones");
        let mut second = ask(&queue, 3, Class::Small, Lane::Upload, 1 << 20);
        let second = poll(&mut second).unwrap();
        let mut third = ask(&queue, 3, Class::Small, Lane::Upload, 1 << 20);
        assert!(poll(&mut third).is_none(), "seven at once are enough");
        turns.pop();
        assert!(poll_all(&mut waiting).is_empty());
        drop((first, second, third));
        assert_eq!(poll_all(&mut waiting).len(), 1);
    }

    #[tokio::test]
    async fn many_small_ones_leave_room_for_a_large_one() {
        let queue = Queue::new(Limits::default());
        let small = |n| ask(&queue, n, Class::Small, Lane::Upload, 1 << 20);
        let mut many: Vec<_> = (10..30).map(small).collect();
        let mut turns = poll_all(&mut many);
        assert_eq!(turns.len(), 6);
        let mut large = upload(&queue, 1);
        let large = poll(&mut large);
        assert!(large.is_some());
        turns.clear();
        assert_eq!(poll_all(&mut many).len(), 6);
    }

    #[tokio::test]
    async fn both_directions_share_the_memory() {
        let queue = Queue::new(Limits::default());
        let mut uploads: Vec<_> = (0..8).map(|_| upload(&queue, 1)).collect();
        let _uploading = poll_all(&mut uploads);
        let download = |_| ask(&queue, 2, Class::Large, Lane::Download, PIECE);
        let mut downloads: Vec<_> = (0..8).map(download).collect();
        assert_eq!(poll_all(&mut downloads).len(), 3);
        // One piece larger than the usual size gets its turn, and is not overtaken forever.
        let queue = Queue::new(Limits::default());
        let download = |bytes| ask(&queue, 2, Class::Large, Lane::Download, bytes);
        let mut many: Vec<_> = (0..8).map(|_| download(PIECE)).collect();
        let mut turns = poll_all(&mut many);
        let mut large = download(4 * PIECE);
        let mut later: Vec<_> = (0..4).map(|_| download(PIECE)).collect();
        turns.truncate(5);
        assert!(poll(&mut large).is_none());
        assert!(poll_all(&mut later).is_empty());
        turns.truncate(4);
        assert!(poll(&mut large).is_some());
    }

    #[tokio::test]
    async fn one_that_stops_waiting_leaves_no_trace() {
        let queue = Queue::new(Limits::default());
        let mut waiting: Vec<_> = (0..8).map(|_| upload(&queue, 1)).collect();
        let mut turns = poll_all(&mut waiting);
        drop(waiting);
        turns.clear();
        // Given a turn it never took.
        let given = upload(&queue, 1);
        drop(given);
        let state = lock(&queue.0);
        assert!(state.asked.is_empty() && state.moving.is_empty());
        assert_eq!((state.bytes, state.upload.used), ((0, 0), (0, 0)));
    }

    #[tokio::test]
    async fn little_is_begun_when_the_limit_is_low() {
        let limits = |up| Limits { up, down: None };
        let queue = Queue::new(limits(Some(100 << 10)));
        let mut waiting: Vec<_> = (0..8).map(|_| upload(&queue, 1)).collect();
        let one = poll_all(&mut waiting);
        assert_eq!(one.len(), 1, "one always moves, however slow");
        queue.set_limits(limits(Some(512 << 10)));
        assert_eq!(poll_all(&mut waiting).len(), 1);
        queue.set_limits(limits(None));
        assert!(!poll_all(&mut waiting).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn the_server_can_ask_for_a_break_and_a_bad_network_gets_less() {
        let queue = Queue::new(Limits::default());
        queue.hold(Lane::Upload, Duration::from_secs(7));
        // A shorter wait does not cut a longer one short.
        queue.hold(Lane::Upload, Duration::from_secs(2));
        let mut waiting: Vec<_> = (0..8).map(|_| upload(&queue, 1)).collect();
        let started = Instant::now();
        assert!(poll_all(&mut waiting).is_empty());
        let download = queue.turn(Need {
            transfer: Id::random(),
            class: Class::Large,
            lane: Lane::Download,
            bytes: PIECE,
        });
        drop(download.await);
        assert_eq!(started.elapsed(), Duration::ZERO);
        let first = waiting.remove(0).await;
        assert_eq!(started.elapsed().as_secs(), 7);
        drop((first, waiting));

        for _ in 0..4 {
            queue.learn(Lane::Upload, false);
        }
        let mut waiting: Vec<_> = (0..8).map(|_| upload(&queue, 1)).collect();
        let one = poll_all(&mut waiting);
        assert_eq!(one.len(), 1);
        queue.learn(Lane::Upload, true);
        assert_eq!(poll_all(&mut waiting).len(), 1);
    }
}
