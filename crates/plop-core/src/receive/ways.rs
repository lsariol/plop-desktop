//! Getting a transfer's chunks: from the server, and straight from the sender once it connected.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use plop_direct::Chunks;
use plop_protocol::{Hash, Piece};
use tokio::sync::{OwnedSemaphorePermit, watch};
use tokio::time::Instant;

use super::{Batch, Fetched, Fetching, Receiving};
use crate::carry::Taker;
use crate::chunks::{ChunkSet, Range, to_ranges};
use crate::direct::{self, Offer, Offers};
use crate::engine::lock;
use crate::partial::Partial;
use crate::progress::{Carried, Live};
use crate::queue::Class;
use crate::routes::Way;
use crate::transfers::{Hint, Moving, Stop};
use crate::view::{Direction, Stage, Trouble};

/// The sender goes on while at most 16 pieces wait for their confirmation. They're flushed together
/// once there are so many, or at the next tick.
const OWED: usize = 6;
/// How long a request may keep the direct way waiting.
const PATIENCE: Duration = Duration::from_secs(5);

/// Where pieces are written: each once, also if it comes both ways.
pub(super) struct Landing {
    partial: Arc<Partial>,
    state: Mutex<Landed>,
}

struct Landed {
    /// Those that are written, or being written.
    claimed: ChunkSet,
    /// Those that are written, for the transfer's task to take in. Whoever brought one may be gone
    /// by then.
    news: Vec<(u64, Hash, Arc<Carried>)>,
}

impl Landing {
    pub fn piece(&self, chunk: u64) -> Piece {
        self.partial.piece(chunk)
    }

    /// Does nothing if the piece is or was written already.
    pub fn write(&self, chunk: u64, sealed: Vec<u8>, carried: Arc<Carried>) -> Result<(), Stop> {
        {
            let claimed = &mut lock(&self.state).claimed;
            if claimed.contains(chunk) {
                return Ok(());
            }
            claimed.insert(chunk);
        }
        let written = self.partial.write(chunk, sealed);
        let mut state = lock(&self.state);
        match written {
            Ok(hash) => state.news.push((chunk, hash, carried)),
            Err(stop) => {
                state.claimed.remove(chunk);
                return Err(stop);
            }
        }
        Ok(())
    }

    fn take(&self) -> Vec<(u64, Hash, Arc<Carried>)> {
        std::mem::take(&mut lock(&self.state).news)
    }
}

type Work<T> = Pin<Box<dyn Future<Output = T> + Send>>;
/// An answer on its way to become a connection.
type Opening = Work<Option<Taker>>;

struct Ways<'a, 'b> {
    receiving: &'a Receiving<'a>,
    landing: Arc<Landing>,
    fetching: Arc<Fetching>,
    batch: &'a mut Batch<'b>,
    here: ChunkSet,
    from_server: Moving<(u64, Fetched)>,
    /// Chunks that are being fetched from the server, and those that can be.
    on_way: ChunkSet,
    ready: VecDeque<u64>,
    may_have_more: bool,
    look_at: Instant,
    /// Why the server is left alone for now. The direct way goes on.
    refused: Option<Stop>,
    /// The sender's offers. Small transfers have none.
    offers: Option<Offers>,
    /// An offer that's being checked. There's nothing to open if it's no good, or declined.
    answering: Option<Work<Option<Opening>>>,
    opening: Option<Opening>,
    taker: Option<Taker>,
    /// What this transfer's connection keeps from others, also while a newer one replaces it.
    permit: Weak<OwnedSemaphorePermit>,
}

impl Receiving<'_> {
    /// Keeps chunks moving, and asks the server for more whenever there may be some.
    pub(super) async fn fetch_all(
        &self,
        partial: &Arc<Partial>,
        here: ChunkSet,
        batch: &mut Batch<'_>,
        live: &mut Live<'_>,
        hint: &mut watch::Receiver<Hint>,
    ) -> Result<(), Stop> {
        let mut ways = Ways::new(self, partial, here, batch, live);
        let fetched = ways.run(live, hint).await;
        // What arrived counts, whatever stopped the rest.
        ways.take_in();
        fetched
    }
}

async fn next(taker: &mut Option<Taker>) -> Result<Option<u64>, Stop> {
    match taker {
        Some(taker) => taker.next().await,
        None => std::future::pending().await,
    }
}

async fn offered(offers: &Option<Offers>) -> Offer {
    match offers {
        Some(offers) => offers.next().await,
        None => std::future::pending().await,
    }
}

async fn done<T>(work: &mut Option<Work<T>>) -> T {
    match work {
        Some(work) => work.await,
        None => std::future::pending().await,
    }
}

impl<'a, 'b> Ways<'a, 'b> {
    fn new(
        receiving: &'a Receiving<'a>,
        partial: &Arc<Partial>,
        here: ChunkSet,
        batch: &'a mut Batch<'b>,
        live: &Live<'_>,
    ) -> Self {
        let class = Class::of(partial.content.manifest.total_size());
        let landing = Arc::new(Landing {
            partial: partial.clone(),
            state: Mutex::new(Landed {
                claimed: here.clone(),
                news: vec![],
            }),
        });
        let fetching = Arc::new(Fetching {
            core: receiving.core.clone(),
            session: receiving.session.clone(),
            landing: landing.clone(),
            id: receiving.id,
            class,
            meter: live.meter.clone(),
        });
        let direct = &receiving.session.direct;
        Self {
            receiving,
            landing,
            fetching,
            batch,
            from_server: Moving::new(),
            on_way: ChunkSet::new(here.total()),
            here,
            ready: VecDeque::new(),
            may_have_more: true,
            look_at: Instant::now(),
            refused: None,
            offers: (class == Class::Large).then(|| direct.listen(receiving.id)),
            answering: None,
            opening: None,
            taker: None,
            permit: Weak::new(),
        }
    }

    async fn run(
        &mut self,
        live: &mut Live<'_>,
        hint: &mut watch::Receiver<Hint>,
    ) -> Result<(), Stop> {
        let mut ticks = Live::ticks();
        loop {
            if !self.is_direct() {
                self.refused.take().map_or(Ok(()), Err)?;
            }
            self.take_in();
            if self.batch.is_due() {
                self.checkpoint().await?;
            }
            self.look().await?;
            if self.here.is_full() {
                return self.finish().await;
            }
            self.fetch_more();
            let is_fetching = !self.from_server.is_empty();
            let is_idle = !is_fetching && self.taker.is_none();
            if is_idle {
                // The server may need the room of what's here for what's missing.
                self.checkpoint().await?;
                live.show(Stage::WaitingForDevice);
            }
            let can_answer = self.answering.is_none();
            tokio::select! {
                fetched = self.from_server.next(&live.meter), if is_fetching => {
                    self.fetched(fetched).await?;
                }
                written = next(&mut self.taker) => self.written(written?).await?,
                offer = offered(&self.offers), if can_answer => self.answer(offer),
                opening = done(&mut self.answering) => {
                    self.answering = None;
                    if opening.is_some() {
                        // The sender gave up the one before.
                        (self.opening, self.taker) = (opening, None);
                    }
                }
                taker = done(&mut self.opening) => (self.opening, self.taker) = (None, taker),
                news = hint.changed() => {
                    self.receiving.heed(news.is_ok(), hint)?;
                    self.look_again().await?;
                }
                _ = ticks.tick(), if !is_idle => {
                    live.tick();
                    self.settle_directs().await?;
                }
                () = tokio::time::sleep_until(self.look_at), if !is_fetching => {
                    self.may_have_more = true;
                    self.refused = None;
                }
            }
        }
    }

    /// Whether there's a connection, or may be soon.
    fn is_direct(&self) -> bool {
        self.answering.is_some() || self.opening.is_some() || self.taker.is_some()
    }

    /// Leaves the server alone for a while if it couldn't do something and there's another way.
    fn bear<T>(&mut self, result: Result<T, Stop>) -> Result<Option<T>, Stop> {
        match result {
            Ok(done) => Ok(Some(done)),
            Err(stop) if stop.is_about_server() && self.is_direct() => {
                tracing::debug!("the server can't be asked, so chunks only come directly");
                self.refused = Some(stop);
                let timing = &self.receiving.core.options.timing;
                self.look_at = Instant::now()
                    + match self.taker {
                        // Often enough that the sender hears in time what came directly.
                        Some(_) => timing.poll / 3,
                        None => timing.first_retry,
                    };
                Ok(None)
            }
            Err(stop) => Err(stop),
        }
    }

    /// Finds out which chunks the server has, if there may be more.
    async fn look(&mut self) -> Result<(), Stop> {
        if !self.may_have_more || !self.ready.is_empty() || self.refused.is_some() {
            return Ok(());
        }
        let looking = self.receiving.look(&self.here, &self.batch.recorded);
        let looked = in_time(self.is_direct(), looking).await;
        self.may_have_more = false;
        self.look_at = Instant::now() + self.receiving.core.options.timing.poll;
        if let Some(stored) = self.bear(looked)? {
            let next = self.here.missing();
            let next = next.filter(|c| stored.contains(*c) && !self.on_way.contains(*c));
            self.ready.extend(next);
        }
        Ok(())
    }

    fn fetch_more(&mut self) {
        while self.refused.is_none()
            && self.from_server.has_room()
            && let Some(chunk) = self.ready.pop_front()
        {
            if !self.here.contains(chunk) {
                self.on_way.insert(chunk);
                self.from_server.start(self.fetching.clone().one(chunk));
            }
        }
    }

    async fn fetched(&mut self, fetched: Option<Result<(u64, Fetched), Stop>>) -> Result<(), Stop> {
        let Some(fetched) = fetched else {
            self.may_have_more = true;
            return Ok(());
        };
        let Some((chunk, fetched)) = self.bear(fetched)? else {
            // Others that still move are fetched again with it.
            self.from_server = Moving::new();
            self.on_way = ChunkSet::new(self.here.total());
            self.ready.clear();
            self.may_have_more = true;
            return Ok(());
        };
        self.on_way.remove(chunk);
        self.may_have_more |= matches!(fetched, Fetched::NotYet) || self.from_server.is_empty();
        Ok(())
    }

    /// Counts the pieces that were written since the last time.
    fn take_in(&mut self) {
        for (chunk, hash, carried) in self.landing.take() {
            self.here.insert(chunk);
            carried.finish();
            if carried.way == Way::Direct
                && let Some(taker) = &mut self.taker
            {
                taker.owe(chunk);
            }
            self.batch.add(chunk, hash);
        }
    }

    async fn written(&mut self, written: Option<u64>) -> Result<(), Stop> {
        if written.is_none() {
            self.taker = None;
            // The sender hears from the server what it has to send again.
            self.take_in();
            return self.batch.checkpoint().await;
        }
        if self.taker.as_ref().is_some_and(|t| t.owes() >= OWED) {
            self.settle_directs().await?;
        }
        Ok(())
    }

    /// Confirms what came directly, once it's safe, and tells the server now and then.
    async fn settle_directs(&mut self) -> Result<(), Stop> {
        self.take_in();
        let Some(taker) = &mut self.taker else {
            return Ok(());
        };
        if taker.owes() > 0 {
            self.batch.keep().await?;
            taker.confirm(&self.batch.recorded).await;
        }
        Ok(())
    }

    /// Records what arrived, and tells the server unless that's left alone.
    async fn checkpoint(&mut self) -> Result<(), Stop> {
        self.batch.keep().await?;
        if self.refused.is_none() {
            let reported = in_time(self.is_direct(), self.batch.report()).await;
            self.bear(reported)?;
        }
        Ok(())
    }

    /// Everything is here. The server hears it first, since the sender completes the transfer as
    /// soon as everything is confirmed.
    async fn finish(&mut self) -> Result<(), Stop> {
        self.batch.keep().await?;
        let reported = in_time(self.is_direct(), self.batch.report()).await;
        if let Some(taker) = &mut self.taker {
            taker.confirm(&self.batch.recorded).await;
        }
        reported
    }

    fn answer(&mut self, offer: Offer) {
        let Receiving {
            core,
            session,
            id,
            sender,
        } = self.receiving;
        let (id, sender) = (*id, *sender);
        let (core, session) = (Arc::clone(core), Arc::clone(session));
        let new = || core.traffic.direct_down.clone().try_acquire_owned();
        let permit = self.permit.upgrade().or_else(|| new().ok().map(Arc::new));
        let permit =
            permit.filter(|_| direct::may_go_on(&core, &session, &sender, Direction::Incoming));
        let Some(permit) = permit else {
            self.answering = Some(Box::pin(async move {
                direct::decline(&core, &session, id, sender, offer).await;
                None
            }));
            return;
        };
        self.permit = Arc::downgrade(&permit);
        let total = self.here.total();
        let recorded = (0..total).filter(|chunk| self.batch.recorded.contains(*chunk));
        let have = to_ranges(recorded).into_iter().map(|Range(first, last)| {
            let number = |chunk| u32::try_from(chunk).unwrap_or(u32::MAX);
            (number(first), number(last))
        });
        let landing = self.landing.clone();
        let size = move |chunk: u32| {
            let chunk = u64::from(chunk);
            (chunk < total).then(|| landing.piece(chunk).size)
        };
        let chunks = Chunks {
            have: have.collect(),
            piece_size: Box::new(size),
        };
        let (landing, meter) = (self.landing.clone(), self.fetching.meter.clone());
        self.answering = Some(Box::pin(async move {
            let answered = direct::answer(&core, &session, id, sender, offer, chunks).await?;
            let opening: Opening = Box::pin(async move {
                let opened = answered.opened().await;
                let (ends, talking) = opened
                    .inspect_err(|error| tracing::debug!(%error, "no direct connection"))
                    .ok()?;
                let of = landing.clone();
                Some(Taker::new(
                    ends,
                    (talking, permit),
                    &core.traffic.down,
                    &meter,
                    move |chunk| of.piece(chunk),
                    move |chunk, sealed, carried| landing.write(chunk, sealed, carried),
                ))
            });
            Some(opening)
        }));
    }

    /// Something may have changed: what the person wants, or what the server has.
    async fn look_again(&mut self) -> Result<(), Stop> {
        self.may_have_more = true;
        self.refused = None;
        let Receiving {
            core,
            session,
            sender,
            ..
        } = self.receiving;
        if self.is_direct() && !direct::may_go_on(core, session, sender, Direction::Incoming) {
            (self.answering, self.opening, self.taker) = (None, None, None);
            self.take_in();
            self.batch.checkpoint().await?;
        }
        Ok(())
    }
}

/// Waits for the server, but not for long while chunks come directly.
async fn in_time<T>(
    is_direct: bool,
    asking: impl Future<Output = Result<T, Stop>>,
) -> Result<T, Stop> {
    if !is_direct {
        return asking.await;
    }
    let answer = tokio::time::timeout(PATIENCE, asking).await;
    answer.unwrap_or(Err(Stop::Wait(Trouble::Offline, None)))
}
