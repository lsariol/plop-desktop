//! Uploading a transfer's chunks: through the server from the start, and straight to the
//! destination once there's a connection, for as long as that's the better way.

use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio::time::Instant;

use super::{Sending, Source, Uploading};
use crate::account;
use crate::api::{Code, ServerState};
use crate::carry::{Carrier, News};
use crate::chunks::ChunkSet;
use crate::direct;
use crate::engine::{Backoff, lock};
use crate::progress::{Carried, Live, Meter};
use crate::queue::{Class, SMALL_TRANSFER};
use crate::routes::{Choice, Seen, Way};
use crate::transfers::{Hint, Moving, Stop};
use crate::view::{Direction, Trouble};

/// A destination tells the server at least this often what arrived directly.
const REPORTS: Duration = Duration::from_secs(3);
/// How long the last pieces may take directly before they go to the server as well.
const LAST_PIECES: Duration = Duration::from_secs(5);

/// A chunk on its way to the server.
struct Upload {
    task: AbortHandle,
    /// Whether it had its turn.
    begun: Arc<AtomicBool>,
}

/// A connection that's being opened, and which chunks the destination has when it's open.
type Opening = Pin<Box<dyn Future<Output = Opened> + Send>>;
type Opened = Result<(Carrier, ChunkSet), plop_direct::Error>;

struct Ways<'a> {
    sending: &'a Sending<'a>,
    uploading: Arc<Uploading>,
    meter: Arc<Meter>,
    /// Chunks the server or the destination has.
    there: ChunkSet,
    /// Those, and all that are on their way.
    taken: ChunkSet,
    choice: Choice,
    /// The server can't keep that much, so it's given nothing.
    only_directly: bool,
    to_server: Moving<(u64, Arc<Carried>)>,
    uploads: BTreeMap<u64, Upload>,
    /// Why the server takes none for now. The direct way still may.
    refused: Option<Stop>,
    /// When it's asked again, unless there's a connection by then.
    ask_server_at: Instant,
    backoff: Backoff,
    opening: Option<Opening>,
    carrier: Option<Carrier>,
    opened_at: Instant,
    /// When the connection was last given something.
    given_at: Instant,
    /// What was sent over a connection that ended, and may have arrived. The server knows once the
    /// destination told it.
    unsure: BTreeSet<u64>,
    ask_at: Instant,
    /// How often there was news from this device itself.
    looks: u32,
}

impl Sending<'_> {
    /// Returns once every chunk is on the server or the destination, `there` being those that were
    /// before.
    pub(super) async fn upload_all(
        &self,
        source: &Arc<Source>,
        there: ChunkSet,
        live: &mut Live<'_>,
        hint: &mut watch::Receiver<Hint>,
    ) -> Result<(), Stop> {
        let mut ways = Ways::new(self, source, there, &live.meter);
        ways.looks = hint.borrow().looks;
        if self.only_goes_directly() {
            ways.leave_server_out();
        }
        let mut ticks = Live::ticks();
        ways.try_direct();
        while !ways.there.is_full() {
            if !ways.is_direct() {
                ways.refused.take().map_or(Ok(()), Err)?;
            }
            ways.upload_more();
            let has_more = ways.next_direct().is_some();
            tokio::select! {
                uploaded = ways.to_server.next(&live.meter), if !ways.to_server.is_empty() => {
                    ways.uploaded(uploaded).await?;
                }
                opened = opened(&mut ways.opening) => ways.opened(opened)?,
                news = next(&mut ways.carrier, has_more) => ways.heed(news?),
                () = tokio::time::sleep_until(ways.ask_at), if !ways.unsure.is_empty() => {
                    ways.ask().await?;
                }
                news = hint.changed() => {
                    let heard = *hint.borrow_and_update();
                    if news.is_err() || heard.state.is_some_and(ServerState::is_final) {
                        return Err(Stop::Changed);
                    }
                    self.check_wishes()?;
                    self.check_destination()?;
                    ways.look_again(heard.looks);
                }
                _ = ticks.tick() => {
                    live.tick();
                    live.record_sometimes()?;
                    ways.choose();
                }
            }
        }
        Ok(())
    }
}

async fn opened(opening: &mut Option<Opening>) -> Opened {
    match opening {
        Some(opening) => opening.await,
        None => std::future::pending().await,
    }
}

async fn next(carrier: &mut Option<Carrier>, has_more: bool) -> Result<News, Stop> {
    match carrier {
        Some(carrier) => carrier.next(has_more).await,
        None => std::future::pending().await,
    }
}

impl<'a> Ways<'a> {
    fn new(
        sending: &'a Sending<'a>,
        source: &Arc<Source>,
        there: ChunkSet,
        meter: &Arc<Meter>,
    ) -> Self {
        Self {
            uploading: Arc::new(Uploading {
                core: sending.core.clone(),
                session: sending.session.clone(),
                source: source.clone(),
                id: sending.id,
                class: Class::of(sending.known.view.total_bytes),
                meter: meter.clone(),
            }),
            sending,
            meter: meter.clone(),
            taken: there.clone(),
            there,
            choice: Choice::new(),
            only_directly: false,
            to_server: Moving::new(),
            uploads: BTreeMap::new(),
            refused: None,
            ask_server_at: Instant::now(),
            backoff: Backoff::new(&sending.core.options.timing),
            opening: None,
            carrier: None,
            opened_at: Instant::now(),
            given_at: Instant::now(),
            unsure: BTreeSet::new(),
            ask_at: Instant::now(),
            looks: 0,
        }
    }

    /// Whether there's a connection, or may be soon.
    fn is_direct(&self) -> bool {
        self.opening.is_some() || self.carrier.is_some()
    }

    /// What didn't arrive yet.
    fn left(&self) -> u64 {
        let total = self.sending.known.view.total_bytes;
        total.saturating_sub(self.meter.done())
    }

    fn next_chunk(&self) -> Option<u64> {
        self.taken.missing().next()
    }

    /// The chunk to upload next. When there are no others, that's one the destination didn't confirm
    /// yet: a slow connection doesn't hold up the end then.
    fn next_upload(&self) -> Option<u64> {
        let is_better = self.choice.way() == Way::Server;
        let next = self.next_chunk();
        if next.is_some() {
            return next.filter(|_| is_better);
        }
        let waits = |chunk| !self.there.contains(chunk) && !self.uploads.contains_key(&chunk);
        let carrier = self.carrier.as_ref();
        carrier
            .filter(|_| is_better || self.given_at.elapsed() >= LAST_PIECES)?
            .last_given(waits)
    }

    fn upload_more(&mut self) {
        while self.refused.is_none()
            && self.to_server.has_room()
            && let Some(chunk) = self.next_upload()
        {
            let begun = Arc::<AtomicBool>::default();
            let uploading = self.uploading.clone().one(chunk, begun.clone());
            let task = self.to_server.start(uploading);
            self.uploads.insert(chunk, Upload { task, begun });
            self.taken.insert(chunk);
        }
    }

    /// The chunk to send directly next. The last ones are taken back from the server, which may
    /// need much longer for them.
    fn next_direct(&self) -> Option<u64> {
        if self.choice.way() != Way::Direct {
            return None;
        }
        let uploads = || self.uploads.keys().copied();
        let last_upload = || uploads().rfind(|chunk| !self.goes_directly(*chunk));
        self.next_chunk().or_else(last_upload)
    }

    fn goes_directly(&self, chunk: u64) -> bool {
        self.carrier
            .as_ref()
            .is_some_and(|carrier| carrier.has(chunk))
    }

    /// Offers a connection if there may be one and it's worth it. While the server takes nothing, that's
    /// also for the last few pieces, and however slow it was.
    fn try_direct(&mut self) {
        let Sending {
            core,
            session,
            id,
            destination,
            ..
        } = *self.sending;
        let server_is_better =
            || self.left() <= SMALL_TRANSFER || session.direct.is_slow(&destination);
        if self.is_direct()
            || self.uploading.class == Class::Small
            || (self.refused.is_none() && server_is_better())
            || session
                .direct
                .rests_until(&destination, self.only_directly)
                .is_some()
            || !direct::may_connect(core, session, &destination, Direction::Outgoing)
        {
            return;
        }
        let Ok(permit) = core.traffic.direct_up.clone().try_acquire_owned() else {
            return;
        };
        let (core, session, source) =
            (core.clone(), session.clone(), self.uploading.source.clone());
        let total = self.there.total();
        self.opening = Some(Box::pin(async move {
            let offered = direct::offer(&core, &session, id, destination, total).await;
            let offered = offered.ok_or(plop_direct::Error::NotOpened)?;
            let opened = offered.opened().await;
            let (ends, talking) =
                opened.inspect_err(|error| tracing::debug!(%error, "no direct connection"))?;
            let has = |chunk: &u64| u32::try_from(*chunk).is_ok_and(|chunk| ends.0.has(chunk));
            let there = ChunkSet::of(total, (0..total).filter(has));
            let up = core.traffic.up.clone();
            let seal = move |chunk| source.seal(&core, &id, chunk);
            let place = (talking, Arc::new(permit));
            Ok((Carrier::new(ends, place, &up, seal), there))
        }));
    }

    fn opened(&mut self, opened: Opened) -> Result<(), Stop> {
        self.opening = None;
        let (carrier, has) = match opened {
            Ok(opened) => opened,
            Err(plop_direct::Error::Declined) => {
                self.declined();
                return Ok(());
            }
            Err(_) => {
                self.failed(Duration::ZERO);
                return Ok(());
            }
        };
        self.carrier = Some(carrier);
        // It may have waited for this.
        self.sending.core.set_trouble(&self.sending.id, None)?;
        (self.opened_at, self.given_at) = (Instant::now(), Instant::now());
        self.choice.direct_opened();
        let known: Vec<u64> = (0..has.total())
            .filter(|chunk| has.contains(*chunk) && !self.there.contains(*chunk))
            .filter(|chunk| !self.uploads.contains_key(chunk))
            .collect();
        for chunk in known {
            // It arrived over an earlier connection.
            self.arrived_directly(chunk)?;
        }
        // What it doesn't have goes again, without asking the server.
        for chunk in std::mem::take(&mut self.unsure) {
            if !self.there.contains(chunk) {
                self.taken.remove(chunk);
            }
        }
        let waiting = self.uploads.iter();
        let waiting = waiting.filter(|(_, upload)| !upload.begun.load(Ordering::Relaxed));
        for chunk in waiting.map(|(chunk, _)| *chunk).collect::<Vec<_>>() {
            self.take_back(chunk);
        }
        Ok(())
    }

    fn failed(&self, lasted: Duration) {
        let Sending { core, session, .. } = self.sending;
        let timing = &core.options.timing;
        session
            .direct
            .failed(timing, self.sending.destination, lasted);
    }

    fn declined(&self) {
        let Sending { core, session, .. } = self.sending;
        let timing = &core.options.timing;
        session.direct.declined(timing, self.sending.destination);
    }

    /// Stops an upload, so that its chunk goes another way.
    fn take_back(&mut self, chunk: u64) {
        if let Some(upload) = self.uploads.remove(&chunk) {
            upload.task.abort();
            if !self.there.contains(chunk) && !self.goes_directly(chunk) {
                self.taken.remove(chunk);
            }
        }
    }

    fn arrived(&mut self, chunk: u64, carried: &Carried) {
        // It may have gone both ways, if it was taken back too late.
        if !self.there.contains(chunk) {
            self.there.insert(chunk);
            self.taken.insert(chunk);
            carried.finish();
        }
    }

    /// Counts a chunk that's said to be there. False if this device never read it: then it can't be.
    fn arrived_directly(&mut self, chunk: u64) -> Result<bool, Stop> {
        let Sending { core, id, .. } = self.sending;
        let was_read = core.store.piece(id, chunk)?.is_some();
        if was_read {
            let piece = self.uploading.source.piece(chunk);
            self.arrived(chunk, &self.meter.begin(&piece, Way::Direct));
        }
        Ok(was_read)
    }

    async fn uploaded(
        &mut self,
        uploaded: Option<Result<(u64, Arc<Carried>), Stop>>,
    ) -> Result<(), Stop> {
        match uploaded {
            Some(Ok((chunk, carried))) => {
                self.uploads.remove(&chunk);
                self.arrived(chunk, &carried);
            }
            Some(Err(Stop::Error(error))) if error.is(Code::TooLarge) => {
                self.too_large_for_server().await?;
            }
            Some(Err(stop)) if stop.is_about_server() => self.refuse(stop),
            Some(Err(stop)) => return Err(stop),
            // Only some that were taken back were left.
            None => {}
        }
        Ok(())
    }

    /// Sends the rest only directly for now, if that's possible.
    fn refuse(&mut self, stop: Stop) {
        tracing::debug!("the server takes no chunks, so they only go directly");
        while let Some((chunk, _)) = self.uploads.last_key_value() {
            self.take_back(*chunk);
        }
        let wait = match stop {
            Stop::Wait(_, wait) => wait.unwrap_or_default(),
            _ => Duration::ZERO,
        };
        self.ask_server_at = Instant::now() + wait.max(self.backoff.next());
        self.refused = Some(stop);
        self.choice.server_failed();
        self.try_direct();
    }

    /// The account may keep less on the server than this device knew. If that's so, it goes directly
    /// or not at all.
    async fn too_large_for_server(&mut self) -> Result<(), Stop> {
        account::refresh(self.sending.core, self.sending.session).await?;
        if !self.sending.only_goes_directly() {
            return Err(Stop::Failed("too_large"));
        }
        self.leave_server_out();
        Ok(())
    }

    fn leave_server_out(&mut self) {
        self.only_directly = true;
        self.refuse(Stop::Wait(Trouble::NoDirect, None));
    }

    fn heed(&mut self, news: News) {
        match news {
            News::HasRoom => {
                if let (Some(chunk), Some(carrier)) = (self.next_direct(), &mut self.carrier) {
                    let piece = self.uploading.source.piece(chunk);
                    carrier.give(chunk, self.meter.begin(&piece, Way::Direct));
                    if let Some(upload) = self.uploads.remove(&chunk) {
                        upload.task.abort();
                    }
                    self.taken.insert(chunk);
                    self.given_at = Instant::now();
                }
            }
            News::Got(chunk, carried) => {
                lock(self.sending.confirmed).insert(chunk);
                self.arrived(chunk, &carried);
                self.take_back(chunk);
            }
            News::Over { broke } => {
                self.close();
                match broke {
                    true => self.failed(self.opened_at.elapsed()),
                    false => self.declined(),
                }
            }
        }
    }

    /// Goes on through the server alone.
    fn close(&mut self) {
        self.opening = None;
        if let Some(carrier) = self.carrier.take() {
            self.choice.direct_closed();
            let (there, uploads) = (&self.there, &self.uploads);
            let is_unsure = |chunk: &u64| !there.contains(*chunk) && !uploads.contains_key(chunk);
            let unsure = carrier.close().filter(is_unsure);
            self.unsure.extend(unsure);
            self.ask_at = Instant::now() + REPORTS;
        }
    }

    /// Asks which chunks arrived before a connection ended. The others go again.
    async fn ask(&mut self) -> Result<(), Stop> {
        let Sending { session, id, .. } = self.sending;
        let status = match session.api.chunks(id).await.map_err(Stop::from) {
            Err(stop) if stop.is_about_server() && self.is_direct() => {
                self.ask_at = Instant::now() + REPORTS;
                return Ok(());
            }
            status => status?,
        };
        let has = [status.stored, status.received].concat();
        let has = ChunkSet::from_ranges(self.there.total(), &has);
        for chunk in std::mem::take(&mut self.unsure) {
            let is_there = has.contains(chunk) && self.arrived_directly(chunk)?;
            if !is_there && !self.there.contains(chunk) {
                self.taken.remove(chunk);
            }
        }
        Ok(())
    }

    /// Something may have changed: what the person wants, or that the server can be reached. It's not
    /// asked sooner for that, nor because of its own news about the transfer.
    fn look_again(&mut self, looks: u32) {
        let Sending {
            core,
            session,
            destination,
            ..
        } = self.sending;
        if !direct::may_go_on(core, session, destination, Direction::Outgoing) {
            self.close();
        }
        if self.looks != looks {
            self.looks = looks;
            self.ask_server_again();
        }
    }

    fn ask_server_again(&mut self) {
        if !self.only_directly && Instant::now() >= self.ask_server_at {
            self.refused = None;
            self.choice.server_is_back();
        }
    }

    /// Compares the two ways, now and then.
    fn choose(&mut self) {
        let Sending { core, session, .. } = self.sending;
        let direct_moves = self.carrier.as_ref().is_some_and(|c| !c.is_empty());
        self.choice.look(Seen {
            at: Instant::now(),
            server_bytes: self.meter.moved(Way::Server).bytes,
            direct_bytes: self.meter.moved(Way::Direct).bytes,
            server_moves: !self.uploads.is_empty(),
            direct_moves,
            left: self.next_chunk().map_or(0, |_| self.left()),
            limit: core.settings().limits.up,
        });
        if self.choice.gave_up_direct() {
            session.direct.was_slow(self.sending.destination);
            if !direct_moves {
                tracing::debug!("the server is faster than the direct connection");
                self.close();
            }
        }
        if self.carrier.is_none() {
            self.ask_server_again();
        }
        self.try_direct();
    }
}
