//! How far a transfer is and how fast it goes: counted by its pieces while they move, and shown
//! now and then.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use plop_protocol::{Id, Piece, SEAL_OVERHEAD};
use tokio::time::{Instant, Interval, MissedTickBehavior};

use crate::engine::{Core, lock};
use crate::error::Result;
use crate::pace::{self, Pace};
use crate::queue::Class;
use crate::routes::Way;
use crate::store::{StoredTransfer, Tally};
use crate::view::{Progress, Stage};

/// How often progress is shown.
const INTERVAL: Duration = Duration::from_millis(500);
/// The rate is what moved in this long, and nothing until it's known for a while.
const WINDOW: Duration = Duration::from_secs(5);
const LEAST: Duration = Duration::from_secs(1);
/// How long nothing may move before it's shown as waiting.
const STILL: Duration = Duration::from_secs(3);
/// How often progress is recorded while uploading. It's only for what's shown after a restart.
const RECORDED: Duration = Duration::from_secs(5);

/// Counts what a transfer's pieces do.
pub(crate) struct Meter(Mutex<Counts>);

struct Counts {
    /// Bytes of finished pieces, of each file.
    files: Vec<u64>,
    /// Pieces that have their turn. A number for each try: the end of one that failed may come
    /// when the piece moves again already.
    moving: HashMap<u64, Part>,
    tries: u64,
    tally: Tally,
    server: Moved,
    direct: Moved,
}

/// What went over the network one way since this began.
#[derive(Clone, Copy, Default)]
pub(crate) struct Moved {
    pub bytes: u64,
    pub last: Option<Instant>,
}

struct Part {
    way: Way,
    chunk: u64,
    file: usize,
    /// What it's worth: nothing any more once it arrived the other way.
    size: u64,
    /// How many bytes of it go over the network. None until that's known.
    sealed: Option<u64>,
    moved: u64,
}

impl Part {
    /// A direct connection that breaks may lose what wasn't confirmed, and progress never goes back,
    /// so of a direct piece nothing counts before that.
    fn done(&self) -> u64 {
        if self.way == Way::Direct {
            return 0;
        }
        let sealed = self.sealed.filter(|sealed| *sealed > 0);
        sealed.map_or(0, |sealed| self.size * self.moved.min(sealed) / sealed)
    }
}

impl Meter {
    pub fn new(files: Vec<u64>, tally: Tally) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Counts {
            files,
            moving: HashMap::new(),
            tries: 0,
            tally,
            server: Moved::default(),
            direct: Moved::default(),
        })))
    }

    /// Counts a piece from the moment it has its turn.
    pub fn begin(self: &Arc<Self>, piece: &Piece, way: Way) -> Carried {
        let part = Part {
            way,
            chunk: piece.place.chunk,
            file: piece.place.file as usize,
            size: piece.size,
            sealed: None,
            moved: 0,
        };
        let mut counts = lock(&self.0);
        counts.tries += 1;
        let number = counts.tries;
        counts.moving.insert(number, part);
        Carried {
            way,
            meter: self.clone(),
            number,
        }
    }

    /// Counts what arrived without this device hearing of it, and forgets what has to move again. A
    /// connection that broke is what mostly leaves either behind.
    pub fn correct(&self) {
        let mut counts = lock(&self.0);
        let done: u64 = counts.files.iter().sum();
        let tally = &mut counts.tally;
        let counted = tally.direct_bytes + tally.server_bytes;
        let uncounted = done.saturating_sub(counted);
        match tally.direct_bytes {
            0 => tally.server_bytes += uncounted,
            _ => tally.direct_bytes += uncounted,
        }
        let lost = counted.saturating_sub(done);
        let lost_directly = lost.min(tally.direct_bytes);
        tally.direct_bytes -= lost_directly;
        tally.server_bytes -= lost - lost_directly;
    }

    pub fn retry(&self) {
        lock(&self.0).tally.retries += 1;
    }

    pub fn tally(&self) -> Tally {
        lock(&self.0).tally
    }

    /// Bytes of finished pieces.
    pub fn done(&self) -> u64 {
        lock(&self.0).files.iter().sum()
    }

    pub fn moved(&self, way: Way) -> Moved {
        *lock(&self.0).way(way)
    }
}

/// A piece on its way. Dropped before it's finished, what moved of it doesn't count.
pub(crate) struct Carried {
    pub way: Way,
    meter: Arc<Meter>,
    number: u64,
}

impl Carried {
    fn change(&self, change: impl FnOnce(&mut Counts, &mut Part)) {
        let mut counts = lock(&self.meter.0);
        if let Some(mut part) = counts.moving.remove(&self.number) {
            change(&mut counts, &mut part);
            counts.moving.insert(self.number, part);
        }
    }

    /// Says how much of it goes over the network.
    pub fn sealed(&self, bytes: usize) {
        self.change(|_, part| part.sealed = Some(bytes as u64));
    }

    pub fn moved(&self, bytes: usize) {
        self.change(|counts, part| {
            part.moved += bytes as u64;
            let way = counts.way(part.way);
            way.bytes += bytes as u64;
            way.last = Some(Instant::now());
        });
    }

    /// It's where it belongs.
    pub fn finish(&self) {
        let mut counts = lock(&self.meter.0);
        if let Some(part) = counts.moving.remove(&self.number) {
            let copies = counts.moving.values_mut();
            copies
                .filter(|copy| copy.chunk == part.chunk)
                .for_each(|copy| copy.size = 0);
            counts.files[part.file] += part.size;
            match part.way {
                Way::Server => counts.tally.server_bytes += part.size,
                Way::Direct => counts.tally.direct_bytes += part.size,
            }
            let stored = part.size + SEAL_OVERHEAD as u64 + 1;
            counts.tally.saved_bytes += part.sealed.map_or(0, |s| stored.saturating_sub(s));
        }
    }
}

impl Drop for Carried {
    fn drop(&mut self) {
        lock(&self.meter.0).moving.remove(&self.number);
    }
}

/// How a piece's bytes go: as fast as they may, and counted.
pub(crate) struct Flow {
    pace: Arc<Pace>,
    class: Class,
    carried: Arc<Carried>,
    _moving: pace::Moving,
}

impl Flow {
    pub fn new(pace: &Arc<Pace>, class: Class, carried: &Arc<Carried>) -> Self {
        Self {
            pace: pace.clone(),
            class,
            carried: carried.clone(),
            _moving: pace.begin(class),
        }
    }

    pub fn sealed(&self, bytes: usize) {
        self.carried.sealed(bytes);
    }

    /// Waits until so many bytes may go.
    pub fn pass(&self, bytes: usize) -> impl Future<Output = ()> + Send + use<> {
        let (pace, class) = (self.pace.clone(), self.class);
        async move { pace.pass(class, bytes).await }
    }

    pub fn moved(&self, bytes: usize) {
        self.carried.moved(bytes);
    }
}

/// Shows a transfer's progress while its pieces move.
pub(crate) struct Live<'a> {
    core: &'a Core,
    id: Id,
    total: u64,
    pub meter: Arc<Meter>,
    samples: VecDeque<Sample>,
    recorded_at: Instant,
    recorded: (u64, Tally),
    /// The most that was shown of each file. A piece that moves again doesn't take it back.
    shown: Vec<u64>,
}

#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    over_network: u64,
    done: u64,
}

impl<'a> Live<'a> {
    /// `files` says how much of each file is done already.
    pub fn new(core: &'a Core, known: &StoredTransfer, files: Vec<u64>) -> Self {
        Self {
            core,
            id: known.view.id,
            total: known.view.total_bytes,
            shown: files.clone(),
            meter: Meter::new(files, known.tally),
            samples: VecDeque::new(),
            recorded_at: Instant::now(),
            recorded: (known.view.done_bytes, known.tally),
        }
    }

    pub fn ticks() -> Interval {
        let mut ticks = tokio::time::interval(INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticks
    }

    /// Shows how it is now. To be called at every tick while pieces move.
    pub fn tick(&mut self) {
        let now = Instant::now();
        let (sample, stage) = {
            let counts = lock(&self.meter.0);
            let last = counts.server.last.max(counts.direct.last);
            let moved = last.is_some_and(|at| now - at < STILL);
            let stage = match counts.moving.is_empty() {
                _ if moved => Stage::Moving,
                true => Stage::Waiting,
                false => Stage::Connecting,
            };
            (counts.sample(now), stage)
        };
        self.samples.push_back(sample);
        while self.samples.get(1).is_some_and(|s| now - s.at >= WINDOW) {
            self.samples.pop_front();
        }
        self.show_as(stage);
    }

    /// Shows what isn't about moving pieces.
    pub fn show(&mut self, stage: Stage) {
        self.samples.clear();
        self.show_as(stage);
    }

    fn show_as(&mut self, stage: Stage) {
        let (bytes_per_second, seconds_left) = self.rate();
        let progress = {
            let counts = lock(&self.meter.0);
            let mut files = counts.files.clone();
            for part in counts.moving.values() {
                files[part.file] += part.done();
            }
            for (file, shown) in files.iter_mut().zip(&mut self.shown) {
                *shown = (*file).max(*shown);
                *file = *shown;
            }
            Progress {
                transfer: self.id,
                stage: Some(stage),
                done_bytes: files.iter().sum(),
                files,
                bytes_per_second,
                seconds_left,
                saved_bytes: counts.tally.saved_bytes,
                retries: counts.tally.retries,
                route: counts.tally.route(),
            }
        };
        self.core.show_progress(progress);
    }

    fn rate(&self) -> (Option<u64>, Option<u64>) {
        let (Some(first), Some(last)) = (self.samples.front(), self.samples.back()) else {
            return (None, None);
        };
        rate(first, last, self.total)
    }

    /// Records progress now and then.
    pub fn record_sometimes(&mut self) -> Result<()> {
        if self.recorded_at.elapsed() < RECORDED {
            return Ok(());
        }
        self.recorded_at = Instant::now();
        self.record()
    }

    pub fn record(&mut self) -> Result<()> {
        let now = (self.meter.done(), self.meter.tally());
        if self.recorded != now {
            self.core.store.set_progress(&self.id, now.0, &now.1)?;
            self.recorded = now;
        }
        Ok(())
    }
}

impl Counts {
    fn way(&mut self, way: Way) -> &mut Moved {
        match way {
            Way::Server => &mut self.server,
            Way::Direct => &mut self.direct,
        }
    }

    fn sample(&self, at: Instant) -> Sample {
        let partly: u64 = self.moving.values().map(Part::done).sum();
        Sample {
            at,
            over_network: self.server.bytes + self.direct.bytes,
            done: self.files.iter().sum::<u64>() + partly,
        }
    }
}

/// Bytes a second over the network, and the seconds left. None while they say nothing.
fn rate(first: &Sample, last: &Sample, total: u64) -> (Option<u64>, Option<u64>) {
    let time = last.at - first.at;
    if time < LEAST {
        return (None, None);
    }
    let a_second = |bytes: u64| bytes as f64 / time.as_secs_f64();
    let speed = a_second(last.over_network - first.over_network) as u64;
    // A piece that has to move again takes it back.
    let done = a_second(last.done.saturating_sub(first.done));
    let left = total.saturating_sub(last.done) as f64;
    (
        (speed > 0).then_some(speed),
        (done >= 1.0).then(|| (left / done).ceil() as u64),
    )
}

#[cfg(test)]
mod tests {
    use plop_protocol::Place;

    use super::*;
    use crate::view::TransferRoute;

    fn piece(file: u64, size: u64) -> Piece {
        Piece {
            place: Place {
                chunk: 0,
                file,
                piece: 0,
                last: true,
            },
            offset: 0,
            size,
        }
    }

    #[test]
    fn pieces_count_while_they_move_and_for_good_once_they_are_there() {
        let meter = Meter::new(vec![0, 100], Tally::default());
        let done = |meter: &Meter| lock(&meter.0).sample(Instant::now()).done;
        let one = meter.begin(&piece(0, 1000), Way::Server);
        assert_eq!(done(&meter), 100);
        one.sealed(500);
        one.moved(250);
        assert_eq!((done(&meter), meter.done()), (600, 100));
        // One that failed moves again from its start, even if its end comes late.
        meter.retry();
        let again = meter.begin(&piece(0, 1000), Way::Server);
        again.sealed(500);
        drop(one);
        assert_eq!(done(&meter), 100);
        again.moved(500);
        again.finish();
        assert_eq!((done(&meter), meter.done()), (1100, 1100));
        let tally = meter.tally();
        assert_eq!((tally.retries, tally.saved_bytes), (1, 529));
        assert_eq!(tally.route(), Some(TransferRoute::Server));
    }

    #[test]
    fn a_direct_piece_counts_once_it_is_confirmed() {
        let meter = Meter::new(vec![0], Tally::default());
        let done = |meter: &Meter| lock(&meter.0).sample(Instant::now()).done;
        let lost = meter.begin(&piece(0, 1000), Way::Direct);
        lost.sealed(1029);
        lost.moved(1029);
        assert_eq!((done(&meter), meter.moved(Way::Direct).bytes), (0, 1029));
        assert_eq!(meter.moved(Way::Server).bytes, 0);
        drop(lost);
        meter.begin(&piece(0, 1000), Way::Direct).finish();
        meter.begin(&piece(0, 500), Way::Server).finish();
        assert_eq!(done(&meter), 1500);
        let both = |direct_bytes, server_bytes| {
            Some(TransferRoute::Both {
                direct_bytes,
                server_bytes,
            })
        };
        assert_eq!(meter.tally().route(), both(1000, 500));

        // What another attempt finds.
        for (there, route) in [
            (1500, both(1000, 500)),
            (1900, both(1400, 500)),
            (700, both(200, 500)),
            (300, Some(TransferRoute::Server)),
        ] {
            let again = Meter::new(vec![there], meter.tally());
            again.correct();
            let tally = again.tally();
            assert_eq!(tally.route(), route);
            assert_eq!(tally.direct_bytes + tally.server_bytes, there);
        }
    }

    #[test]
    fn a_piece_that_goes_both_ways_counts_once() {
        let meter = Meter::new(vec![0], Tally::default());
        let slower = meter.begin(&piece(0, 1000), Way::Server);
        slower.sealed(1000);
        slower.moved(900);
        meter.begin(&piece(0, 1000), Way::Direct).finish();
        slower.moved(50);
        let now = lock(&meter.0).sample(Instant::now());
        assert_eq!((now.done, now.over_network), (1000, 950));
    }

    #[test]
    fn the_time_left_counts_what_is_left_before_compression() {
        let start = Instant::now();
        let at = |ms, over_network, done| Sample {
            at: start + Duration::from_millis(ms),
            over_network,
            done,
        };
        let begun = at(0, 0, 0);
        assert_eq!(rate(&begun, &at(900, 90, 90), 1000), (None, None));
        let half = rate(&begun, &at(2000, 100, 400), 1000);
        assert_eq!(half, (Some(50), Some(3)));
        assert_eq!(rate(&begun, &at(5000, 0, 0), 1000), (None, None));
        // What moved can be lost again.
        let less = rate(&at(0, 0, 500), &at(2000, 100, 300), 1000);
        assert_eq!(less, (Some(50), None));
    }
}
