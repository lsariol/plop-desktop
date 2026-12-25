//! Which piece moves next, and how many do at once. Every piece asks here first, whatever its
//! transfer, direction or route, so memory stays bounded however much there is to move.
//!
//! Pieces of small transfers go first, and have room of their own that large ones never fill. After
//! them, the transfer with the fewest pieces on their way is next. When small ones keep coming, a
//! large one still gets its turn after a while.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use plop_protocol::Id;
use tokio::sync::{Notify, Semaphore, oneshot};
use tokio::time::Instant;

use crate::api::Code;
use crate::engine::{Backoff, lock};
use crate::error::Error;
use crate::events::retry_after;
use crate::pace::Pace;
use crate::view::Limits;

/// A transfer up to this size is small: a message's pictures, a few documents.
pub(crate) const SMALL_TRANSFER: u64 = 8 << 20;
/// The usual size of a piece.
const PIECE: u64 = 4 << 20;
/// The most bytes of large transfers' pieces at once.
const LARGE_BYTES: u64 = 8 * PIECE;
/// What small ones may use on top.
const SMALL_BYTES: u64 = 2 * PIECE;
/// With a limit, no more is begun at once than so many seconds take. The server gives each piece
/// five minutes, and a pause loses what's halfway.
const AHEAD: u64 = 20;
/// How long a large piece lets small ones go first while none of its kind moves.
const PATIENCE: Duration = Duration::from_secs(10);
/// A piece that takes less than this leaves time for one more at once, and one that takes longer
/// than the other is close to the server's five minutes.
const QUICK: Duration = Duration::from_secs(60);
const SLOW: Duration = Duration::from_secs(120);
/// What's smaller says little about the network.
const TELLING: u64 = 1 << 20;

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
    /// One direct connection sends at a time, and one receives. They're not part of the queue, and
    /// each may keep about 20 MiB in memory.
    pub direct_up: Arc<Semaphore>,
    pub direct_down: Arc<Semaphore>,
}

impl Traffic {
    pub fn new(limits: Limits) -> Self {
        Self {
            queue: Queue::new(limits),
            up: Arc::new(Pace::new(limits.up)),
            down: Arc::new(Pace::new(limits.down)),
            direct_up: Arc::new(Semaphore::new(1)),
            direct_down: Arc::new(Semaphore::new(1)),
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
                    self.queue.failed(lane);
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

pub(crate) struct Queue {
    state: Mutex<State>,
    /// Nobody has to wait any longer for what the server asked for.
    again: Notify,
}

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
    at: Instant,
    /// None once it may move.
    waits: Option<oneshot::Sender<()>>,
}

struct LaneState {
    /// Requests on their way: of large transfers, and all.
    used: (usize, usize),
    /// How many pieces the network manages at once. It falls when they fail or take long.
    window: usize,
    /// Bytes on their way: of large transfers, and all.
    bytes: (u64, u64),
    limit: Option<u64>,
    /// The server asked to wait until then.
    held_until: Option<Instant>,
}

impl LaneState {
    fn new(lane: Lane, limit: Option<u64>) -> Self {
        Self {
            used: (0, 0),
            window: lane.places().0,
            bytes: (0, 0),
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
        let ahead = self.limit.map_or(u64::MAX, |l| l.saturating_mul(AHEAD));
        let (has_place, bytes, most) = match need.class {
            // Most are far below the usual size, so it's their bytes that count for the network.
            Class::Small => (
                self.used.1 - self.used.0 < large + extra - 1,
                self.bytes.1 - self.bytes.0,
                ahead.min(self.window as u64 * PIECE),
            ),
            Class::Large => (self.used.0 < self.window, self.bytes.0, ahead),
        };
        // One of each always may, however slow the network or the limit is.
        has_place && (bytes == 0 || bytes + need.bytes <= most)
    }
}

impl State {
    fn lane(&self, lane: Lane) -> &LaneState {
        match lane {
            Lane::Upload => &self.upload,
            Lane::Download => &self.download,
        }
    }

    fn lane_mut(&mut self, lane: Lane) -> &mut LaneState {
        match lane {
            Lane::Upload => &mut self.upload,
            Lane::Download => &mut self.download,
        }
    }

    fn take(&mut self, need: &Need) {
        let is_large = need.class == Class::Large;
        *self.moving.entry(need.transfer).or_default() += 1;
        self.bytes.1 += need.bytes;
        self.bytes.0 += if is_large { need.bytes } else { 0 };
        let lane = self.lane_mut(need.lane);
        lane.used.1 += 1;
        lane.used.0 += usize::from(is_large);
        lane.bytes.1 += need.bytes;
        lane.bytes.0 += if is_large { need.bytes } else { 0 };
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
        let lane = self.lane_mut(need.lane);
        lane.used.1 -= 1;
        lane.used.0 -= usize::from(is_large);
        lane.bytes.1 -= need.bytes;
        lane.bytes.0 -= if is_large { need.bytes } else { 0 };
    }

    /// Who may move next, the most urgent first. None if there's no room for anyone.
    fn next(&self, now: Instant) -> Option<(u64, Need)> {
        let waiting = self.asked.iter().filter(|(_, a)| a.waits.is_some());
        let mut waiting: Vec<_> = waiting
            .map(|(number, asked)| {
                let need = asked.need;
                let is_overdue = need.class == Class::Large
                    && self.lane(need.lane).bytes.0 == 0
                    && now - asked.at >= PATIENCE;
                let moving = self.moving.get(&need.transfer).copied().unwrap_or(0);
                (!is_overdue, need.class, moving, *number)
            })
            .collect();
        waiting.sort_unstable();
        // Nobody overtakes one that only lacks memory, or it might never get any. But what large
        // ones have to share is no matter of the small ones.
        let mut large_lack_memory = false;
        for (.., number) in waiting {
            let need = self.asked[&number].need;
            if !self.lane(need.lane).has_room(need.lane, &need, now) {
                continue;
            }
            if need.class == Class::Large {
                large_lack_memory |= self.bytes.0 + need.bytes > LARGE_BYTES;
                if large_lack_memory {
                    continue;
                }
            }
            let has_memory = self.bytes.1 + need.bytes <= LARGE_BYTES + SMALL_BYTES;
            return has_memory.then_some((number, need));
        }
        None
    }

    /// Lets everyone move for whom there's room.
    fn let_go(&mut self) {
        let now = Instant::now();
        while let Some((number, need)) = self.next(now) {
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
        Arc::new(Self {
            state: Mutex::new(State {
                asked: BTreeMap::new(),
                next: 0,
                moving: HashMap::new(),
                bytes: (0, 0),
                upload: LaneState::new(Lane::Upload, limits.up),
                download: LaneState::new(Lane::Download, limits.down),
            }),
            again: Notify::new(),
        })
    }

    /// Waits until a piece may move. It has its place until the turn is dropped.
    pub async fn turn(self: &Arc<Self>, need: Need) -> Turn {
        let (waits, ready) = oneshot::channel();
        let turn = {
            let mut state = lock(&self.state);
            let number = state.next;
            state.next += 1;
            let asked = Asked {
                need,
                at: Instant::now(),
                waits: Some(waits),
            };
            state.asked.insert(number, asked);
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
        let mut state = lock(&self.state);
        state.upload.limit = limits.up;
        state.download.limit = limits.down;
        state.let_go();
    }

    /// Lets nothing begin in a lane for as long as the server asked.
    pub fn hold(self: &Arc<Self>, lane: Lane, wait: Duration) {
        let until = Instant::now() + wait;
        let mut state = lock(&self.state);
        let held = &mut state.lane_mut(lane).held_until;
        if held.is_some_and(|held| held >= until) {
            return;
        }
        *held = Some(until);
        drop(state);
        let queue = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep_until(until).await;
            if let Some(queue) = queue.upgrade() {
                lock(&queue.state).let_go();
            }
        });
    }

    /// Waits before a piece is tried again, unless everyone may try again before that.
    pub async fn rest(&self, wait: Duration) {
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = self.again.notified() => {}
        }
    }

    /// Ends every wait the server asked for: it was reached anew, or the person wants to know.
    pub fn try_again(&self) {
        let mut state = lock(&self.state);
        (state.upload.held_until, state.download.held_until) = (None, None);
        state.let_go();
        self.again.notify_waiters();
    }

    /// Learns from how long a piece took: a slow network gets fewer at once.
    pub fn arrived(&self, lane: Lane, bytes: u64, took: Duration) {
        if bytes < TELLING {
            return;
        }
        // As if it had the usual size.
        let took = took.mul_f64((PIECE as f64 / bytes as f64).max(1.0));
        let mut state = lock(&self.state);
        let known = state.lane_mut(lane);
        known.window = match took {
            _ if took < QUICK => (known.window + 1).min(lane.places().0),
            _ if took > SLOW => (known.window - 1).max(1),
            _ => known.window,
        };
        state.let_go();
    }

    /// The network failed a piece, so it gets fewer at once.
    pub fn failed(&self, lane: Lane) {
        let mut state = lock(&self.state);
        let known = state.lane_mut(lane);
        known.window = (known.window / 2).max(1);
    }
}

/// A piece's place among those that move.
pub(crate) struct Turn {
    queue: Arc<Queue>,
    number: u64,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = lock(&self.queue.state);
        let asked = state.asked.remove(&self.number);
        if let Some(Asked {
            need, waits: None, ..
        }) = asked
        {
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
        lock(&turn.queue.state).asked[&turn.number].need.transfer.0[0]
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
        let state = lock(&queue.state);
        assert!(state.asked.is_empty() && state.moving.is_empty());
        assert_eq!((state.bytes, state.upload.used), ((0, 0), (0, 0)));
    }

    #[tokio::test]
    async fn little_is_begun_when_the_limit_is_low() {
        let limits = |up| Limits { up, down: None };
        let queue = Queue::new(limits(Some(100 << 10)));
        for class in [Class::Large, Class::Small] {
            queue.set_limits(limits(Some(100 << 10)));
            let one = |n| ask(&queue, n, class, Lane::Upload, PIECE);
            let mut waiting: Vec<_> = (0..8).map(one).collect();
            let one = poll_all(&mut waiting);
            assert_eq!(one.len(), 1, "one always moves, however slow");
            queue.set_limits(limits(Some(512 << 10)));
            let another = poll_all(&mut waiting);
            assert_eq!(another.len(), 1);
            queue.set_limits(limits(None));
            assert_eq!(poll_all(&mut waiting).len(), 3);
        }
    }

    /// Small transfers of both directions want more than all the memory there is.
    #[tokio::test(start_paused = true)]
    async fn a_large_one_gets_its_turn_among_an_endless_stream_of_small_ones() {
        let queue = Queue::new(Limits::default());
        for n in 10..26 {
            let queue = queue.clone();
            let lane = [Lane::Upload, Lane::Download][n as usize % 2];
            tokio::spawn(async move {
                loop {
                    let need = Need {
                        transfer: plop_protocol::Fixed([n; 16]),
                        class: Class::Small,
                        lane,
                        bytes: PIECE,
                    };
                    let turn = queue.turn(need).await;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    drop(turn);
                }
            });
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        for lane in [Lane::Upload, Lane::Download] {
            let started = Instant::now();
            let large = ask(&queue, 1, Class::Large, lane, PIECE);
            let _large = large.await;
            let waited = started.elapsed();
            assert!(waited < PATIENCE * 2, "{waited:?}");
        }
    }

    /// However long a large one waited, small ones don't wait for the memory large ones share.
    #[tokio::test(start_paused = true)]
    async fn small_ones_never_wait_for_large_ones() {
        let queue = Queue::new(Limits::default());
        let large = |lane| ask(&queue, 1, Class::Large, lane, PIECE);
        let mut downloads: Vec<_> = (0..8).map(|_| large(Lane::Download)).collect();
        let mut downloading = poll_all(&mut downloads);
        assert_eq!(downloading.len(), 8);
        let mut waiting = large(Lane::Upload);
        tokio::time::sleep(PATIENCE * 2).await;
        assert!(poll(&mut waiting).is_none());
        let mut small = ask(&queue, 2, Class::Small, Lane::Upload, PIECE);
        assert!(poll(&mut small).is_some());
        downloading.pop();
        assert!(poll(&mut waiting).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn the_server_can_ask_for_a_break() {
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

        // Retrying by hand or a new connection ends it at once.
        queue.hold(Lane::Upload, Duration::from_secs(3600));
        let started = Instant::now();
        let mut waiting = upload(&queue, 1);
        assert!(poll(&mut waiting).is_none());
        let resting = {
            let queue = queue.clone();
            tokio::spawn(async move { queue.rest(Duration::from_secs(3600)).await })
        };
        tokio::task::yield_now().await;
        queue.try_again();
        assert!(poll(&mut waiting).is_some());
        resting.await.unwrap();
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_slow_or_failing_network_gets_fewer_at_once() {
        let (quick, slow) = (Duration::from_secs(5), Duration::from_secs(200));
        for class in [Class::Large, Class::Small] {
            let at_once = |queue: &Arc<Queue>| {
                let one = |n| ask(queue, n, class, Lane::Upload, PIECE);
                poll_all(&mut (0..8).map(one).collect()).len()
            };
            let queue = Queue::new(Limits::default());
            for left in [2, 1, 1] {
                queue.failed(Lane::Upload);
                assert_eq!(at_once(&queue), left);
            }
            // A note that arrives at once says nothing, and neither does one that's just in time.
            queue.arrived(Lane::Upload, 5000, quick);
            queue.arrived(Lane::Upload, PIECE, QUICK);
            // A quarter of a piece took as long as it may for a whole one.
            queue.arrived(Lane::Upload, PIECE / 4, QUICK / 2);
            assert_eq!(at_once(&queue), 1);
            queue.arrived(Lane::Upload, PIECE, quick);
            queue.arrived(Lane::Upload, PIECE, quick);
            assert_eq!(at_once(&queue), 3);
            queue.arrived(Lane::Upload, PIECE, slow);
            assert_eq!(at_once(&queue), 2);
            for _ in 0..9 {
                queue.arrived(Lane::Upload, PIECE, quick);
            }
            assert_eq!(at_once(&queue), 5);
        }
    }
}
