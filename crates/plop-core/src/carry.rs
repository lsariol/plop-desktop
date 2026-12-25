//! Carrying a large transfer's pieces over an open direct connection, one after the other. Dropping
//! either end closes the connection, and the other device hears so.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use plop_direct::{Arrived, Gots, Incoming, Outgoing, Stored};
use plop_protocol::Piece;
use tokio::sync::{OwnedSemaphorePermit, mpsc};
use tokio::task::{JoinSet, spawn_blocking};

use crate::chunks::ChunkSet;
use crate::direct::Talking;
use crate::pace::Pace;
use crate::progress::{Carried, Flow, Meter};
use crate::queue::Class;
use crate::routes::Way;
use crate::transfers::Stop;

const CLASS: Class = Class::Large;
/// Pieces that were written, but not looked at yet by the transfer's task.
const WRITTEN: usize = 4;

/// What makes a connection its transfer's only one, and one of few on this device. The one that
/// replaces it takes over its permit.
pub(crate) type Place = (Talking, Arc<OwnedSemaphorePermit>);

/// The sender's end.
pub(crate) struct Carrier {
    pieces: mpsc::Sender<(u64, Arc<Carried>)>,
    /// Those that the destination didn't confirm yet.
    given: BTreeMap<u64, Arc<Carried>>,
    gots: Gots,
    problem: mpsc::Receiver<Stop>,
    _work: JoinSet<()>,
    _place: Place,
}

pub(crate) enum News {
    /// Another piece can be given.
    HasRoom,
    /// The destination has this one safely.
    Got(u64, Arc<Carried>),
    /// The connection is over, broken or ended by the other device on purpose.
    Over { broke: bool },
}

impl Carrier {
    /// `seal` makes the sealed chunk of a number.
    pub fn new(
        (outgoing, gots): (Outgoing, Gots),
        place: Place,
        pace: &Arc<Pace>,
        seal: impl Fn(u64) -> Result<Vec<u8>, Stop> + Clone + Send + 'static,
    ) -> Self {
        let (pieces, given) = mpsc::channel(1);
        let (problems, problem) = mpsc::channel(1);
        let mut work = JoinSet::new();
        let pace = pace.clone();
        work.spawn(async move {
            if let Err(Halt::Stop(stop)) = carry(outgoing, given, &pace, seal).await {
                // Whoever would hear it may be gone.
                let _ = problems.send(stop).await;
            }
        });
        Self {
            pieces,
            given: BTreeMap::new(),
            gots,
            problem,
            _work: work,
            _place: place,
        }
    }

    /// Gives it a piece, which it has room for.
    pub fn give(&mut self, chunk: u64, carried: Carried) {
        let carried = Arc::new(carried);
        // If the connection just ended, that's heard next, and this one goes another way.
        let _ = self.pieces.try_send((chunk, carried.clone()));
        self.given.insert(chunk, carried);
    }

    /// Whether everything it was given arrived.
    pub fn is_empty(&self) -> bool {
        self.given.is_empty()
    }

    /// Whether it was given this piece, which didn't arrive yet as far as is known.
    pub fn has(&self, chunk: u64) -> bool {
        self.given.contains_key(&chunk)
    }

    /// The last piece it was given among those `which` allows.
    pub fn last_given(&self, mut which: impl FnMut(u64) -> bool) -> Option<u64> {
        self.given.keys().copied().rfind(|chunk| which(*chunk))
    }

    /// What happens next. Giving up waiting loses nothing.
    pub async fn next(&mut self, has_more: bool) -> Result<News, Stop> {
        loop {
            let got = tokio::select! {
                Some(stop) = self.problem.recv() => return Err(stop),
                got = self.gots.next() => got,
                Ok(_) = self.pieces.reserve(), if has_more => return Ok(News::HasRoom),
            };
            match got {
                Ok(number) => {
                    let chunk = u64::from(number);
                    if let Some(carried) = self.given.remove(&chunk) {
                        return Ok(News::Got(chunk, carried));
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "a direct connection ended");
                    let broke = error != plop_direct::Error::Ended;
                    return Ok(News::Over { broke });
                }
            }
        }
    }

    /// Closes the connection. The pieces it returns may have arrived or not.
    pub fn close(self) -> impl Iterator<Item = u64> {
        self.given.into_keys()
    }
}

/// Why no more is carried.
enum Halt {
    /// The connection is over, which the other handle hears too.
    Over,
    Stop(Stop),
}

impl From<plop_direct::Error> for Halt {
    fn from(_: plop_direct::Error) -> Self {
        Self::Over
    }
}

async fn carry(
    mut outgoing: Outgoing,
    mut pieces: mpsc::Receiver<(u64, Arc<Carried>)>,
    pace: &Arc<Pace>,
    seal: impl Fn(u64) -> Result<Vec<u8>, Stop> + Clone + Send + 'static,
) -> Result<(), Halt> {
    while let Some((chunk, carried)) = pieces.recv().await {
        let seal = seal.clone();
        let sealed = spawn_blocking(move || seal(chunk)).await;
        let sealed = sealed.expect("sealing doesn't panic").map_err(Halt::Stop)?;
        let flow = Flow::new(pace, CLASS, &carried);
        flow.sealed(sealed.len());
        let number = u32::try_from(chunk).expect("a transfer with more has no connection");
        let mut parts = outgoing.begin(number, sealed.into()).await?;
        while let Some(size) = parts.next_size() {
            flow.pass(size).await;
            parts.send_next().await?;
            flow.moved(size);
        }
    }
    Ok(())
}

/// The destination's end.
pub(crate) struct Taker {
    written: mpsc::Receiver<Result<u64, Stop>>,
    stored: Stored,
    /// Pieces that arrived, and the sender waits to hear about.
    owed: BTreeSet<u64>,
    _work: JoinSet<()>,
    _place: Place,
}

impl Taker {
    /// `piece` says what a chunk holds, and `write` puts it where it belongs.
    pub fn new(
        (incoming, stored): (Incoming, Stored),
        place: Place,
        pace: &Arc<Pace>,
        meter: &Arc<Meter>,
        piece: impl Fn(u64) -> Piece + Send + 'static,
        write: impl Fn(u64, Vec<u8>, Arc<Carried>) -> Result<(), Stop> + Clone + Send + 'static,
    ) -> Self {
        let (writes, written) = mpsc::channel(WRITTEN);
        let mut work = JoinSet::new();
        let (pace, meter) = (pace.clone(), meter.clone());
        work.spawn(async move { take(incoming, &writes, &pace, &meter, piece, write).await });
        Self {
            written,
            stored,
            owed: BTreeSet::new(),
            _work: work,
            _place: place,
        }
    }

    /// The next piece that arrived. None once the connection is over and everything that arrived was given.
    /// Giving up waiting loses nothing.
    pub async fn next(&mut self) -> Result<Option<u64>, Stop> {
        let written = self.written.recv().await.transpose()?;
        self.owed.extend(written);
        Ok(written)
    }

    /// Adds a piece that was written directly. It's known here sooner than from [`Self::next`], or only
    /// here if everything has arrived by then.
    pub fn owe(&mut self, chunk: u64) {
        self.owed.insert(chunk);
    }

    pub fn owes(&self) -> usize {
        self.owed.len()
    }

    /// Tells the sender which pieces are safe here.
    pub async fn confirm(&mut self, safe: &ChunkSet) {
        let owed = std::mem::take(&mut self.owed);
        let (now, later): (BTreeSet<_>, _) =
            owed.into_iter().partition(|chunk| safe.contains(*chunk));
        self.owed = later;
        for chunk in now {
            let number = u32::try_from(chunk).expect("it came with such a number");
            if self.stored.got(number).await.is_err() {
                // It's over, and the server tells the sender instead.
                break;
            }
        }
    }
}

async fn take(
    mut incoming: Incoming,
    writes: &mpsc::Sender<Result<u64, Stop>>,
    pace: &Arc<Pace>,
    meter: &Arc<Meter>,
    piece: impl Fn(u64) -> Piece,
    write: impl Fn(u64, Vec<u8>, Arc<Carried>) -> Result<(), Stop> + Clone + Send + 'static,
) {
    let mut current = None;
    loop {
        let Arrived {
            number,
            total,
            bytes,
            is_new,
            chunk,
        } = match incoming.next().await {
            Ok(Some(arrived)) => arrived,
            Ok(None) => return,
            Err(error) => {
                tracing::debug!(%error, "a direct connection ended");
                return;
            }
        };
        pace.pass(CLASS, bytes).await;
        if !is_new {
            continue;
        }
        let number = u64::from(number);
        let carried = current.take().unwrap_or_else(|| {
            let carried = Arc::new(meter.begin(&piece(number), Way::Direct));
            carried.sealed(total);
            carried
        });
        carried.moved(bytes);
        let Some(chunk) = chunk else {
            current = Some(carried);
            continue;
        };
        let write = write.clone();
        let written = spawn_blocking(move || write(number, chunk.sealed, carried)).await;
        let written = written.expect("writing doesn't panic").map(|()| number);
        let is_wrong = written.is_err();
        if writes.send(written).await.is_err() || is_wrong {
            return;
        }
    }
}
