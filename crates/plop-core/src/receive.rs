//! Receiving a transfer: from the server's hint to the signed receipt.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use plop_protocol::{
    Error as Invalid, FileDigest, Hash, Id, Manifest, Outcome, Route, Sealer, Trailer, open_key,
    sha256, sign_receipt, verify_transfer,
};
use tokio::sync::watch;
use tokio::task::spawn_blocking;

use crate::account::Session;
use crate::api::{Chunk, Code, ServerState, TransferRecord};
use crate::chunks::{ChunkSet, to_ranges};
use crate::devices;
use crate::engine::{Backoff, Core};
use crate::error::{Error, Result};
use crate::partial::{
    Content, Partial, file_names, finish_files, partial_folder, prepare, reason, remove_partial,
    resume_saving,
};
use crate::progress::{Flow, Live, Meter};
use crate::queue::{Class, Lane, Need};
use crate::store::{Ended, NewTransfer, StoredTransfer, Unreadable};
use crate::tags;
use crate::transfers::{Hint, Moving, Stop};
use crate::view::{Notice, Stage, Transfer, TransferState, Trouble};

/// Received pieces are flushed to disk and reported after this much, or this long.
const CHECKPOINT_BYTES: u64 = 64 << 20;
const CHECKPOINT_TIME: Duration = Duration::from_secs(2);

/// Does whatever a transfer still needs. `checked` says whether this run of Plop has looked at
/// what an earlier one left on disk.
pub(crate) async fn work(
    core: &Arc<Core>,
    session: &Arc<Session>,
    id: Id,
    hint: &mut watch::Receiver<Hint>,
    checked: &mut bool,
) -> Result<(), Stop> {
    let known = core.store.transfer(&id)?;
    match &known {
        Some(known) if known.view.state.is_finished() => {
            return answer(core, session, &known.ended()).await;
        }
        Some(known) if known.view.state == TransferState::Saving => {
            let (core, known) = (core.clone(), known.clone());
            return blocking(move || resume_saving(&core, &known)).await;
        }
        Some(known) if known.paused => return rest(core, session, known, hint).await,
        Some(_) => {}
        None => {
            // One the person removed is never received again, whatever the server still has.
            if let Some(forgotten) = core.store.forgotten(&id)? {
                return answer(core, session, &forgotten).await;
            }
        }
    }

    let record = match session.api.transfer(&id).await {
        // The server forgets a transfer some days after it ended.
        Err(error) if error.is(Code::NotFound) => {
            return match known {
                Some(known) => ended(core, &known, TransferState::Expired, None).await,
                None => Ok(()),
            };
        }
        record => record?,
    };
    if record.state.is_final() {
        let Some(known) = known else { return Ok(()) };
        return ended_there(core, &known, &record).await;
    }
    if record.destination_id != session.me || record.sender_id == session.me {
        return Ok(());
    }
    check_sender(session, &record.sender_id)?;
    let content = match open(session, &record)? {
        Ok(content) => content,
        Err(reason) if known.is_some() => return Err(Stop::Failed(reason)),
        Err(reason) => {
            refuse_unreadable(core, session, &record, reason)?;
            return Err(Stop::Changed);
        }
    };
    let known = match known {
        Some(known) if known.manifest_hash != content.manifest_hash => {
            return Err(Stop::Failed("invalid_manifest"));
        }
        Some(known) => known,
        None => add(core, session, &record, &content)?,
    };
    let receiving = Receiving {
        core,
        session,
        id,
        sender: record.sender_id,
    };
    receiving.run(&known, content, hint, checked).await
}

/// Does nothing until the person resumes it. Once, and after each new connection, it asks whether
/// the sender or the server ended it meanwhile.
async fn rest(
    core: &Core,
    session: &Session,
    known: &StoredTransfer,
    hint: &mut watch::Receiver<Hint>,
) -> Result<(), Stop> {
    let mut looks = None;
    loop {
        // First, so that whatever is asked for after the check wakes this again.
        let news = *hint.borrow_and_update();
        if !core.store.is_asked(&known.view.id)? {
            break;
        }
        if looks != Some(news.looks) || news.state.is_some_and(ServerState::is_final) {
            looks = Some(news.looks);
            match session.api.transfer(&known.view.id).await {
                Ok(record) if record.state.is_final() => {
                    return ended_there(core, known, &record).await;
                }
                Err(error) if error.is(Code::NotFound) => {
                    return ended(core, known, TransferState::Expired, None).await;
                }
                // Nothing hurries: the next connection asks again.
                _ => {}
            }
        }
        if hint.changed().await.is_err() {
            break;
        }
    }
    Err(Stop::Asked)
}

/// Nothing is opened for a device this one doesn't trust.
fn check_sender(session: &Session, sender: &Id) -> Result<(), Stop> {
    if session.trusts(sender) {
        return Ok(());
    }
    tracing::warn!(device = %sender, "a transfer waits: its sender isn't trusted");
    session.work.devices();
    Err(Stop::Hold(Trouble::UntrustedSender))
}

/// Checks the signature, then opens the key and manifest. The inner error is a reason to fail.
fn open(session: &Session, record: &TransferRecord) -> Result<Result<Content, &'static str>> {
    let missing = || Error::BadAnswer("a transfer without its sealed parts".into());
    let sealed_key = record.sealed_key.as_ref().ok_or_else(missing)?;
    let sealed_manifest = record.sealed_manifest.as_ref().ok_or_else(missing)?;
    let signature = record.signature.as_ref().ok_or_else(missing)?;
    let sender = session
        .device(&record.sender_id)
        .ok_or_else(|| Error::BadAnswer("a sender it doesn't list".into()))?;

    let route = Route {
        account: session.account,
        transfer: record.id,
        sender: record.sender_id,
        destination: session.me,
        key_no: record.key_no,
    };
    let sender = &sender.keys.sign_pub;
    if verify_transfer(&route, sender, &sealed_key.0, &sealed_manifest.0, signature).is_err() {
        return Ok(Err("invalid_signature"));
    }
    let keys = session.keys();
    let Some(identity) = keys.number(record.key_no) else {
        return Ok(Err("cannot_open"));
    };
    let opened = open_key(&route, identity, &sealed_key.0).and_then(|key| {
        let sealer = Sealer::new(record.id, &key);
        let manifest = Manifest::open(&sealer, &sealed_manifest.0)?;
        Ok((sealer, manifest))
    });
    Ok(match opened {
        Ok((_, manifest)) if manifest.chunks() != record.chunks => Err("invalid_manifest"),
        Ok((sealer, manifest)) => Ok(Content {
            sealer,
            manifest,
            manifest_hash: sha256(&sealed_manifest.0),
        }),
        Err(Invalid::Invalid(_)) => Err("invalid_manifest"),
        Err(error) => Err(reason(&error)),
    })
}

fn add(
    core: &Core,
    session: &Session,
    record: &TransferRecord,
    content: &Content,
) -> Result<StoredTransfer> {
    let sender = session.device(&record.sender_id);
    let mut shown = content.manifest.clone();
    for (file, name) in shown.files.iter_mut().zip(file_names(&content.manifest)) {
        file.name = name;
    }
    core.store.add_transfer(&NewTransfer {
        id: record.id,
        account: session.account,
        peer: record.sender_id,
        peer_name: sender.as_ref().map_or("", |d| &d.name),
        key_no: record.key_no,
        manifest: &shown,
        manifest_hash: content.manifest_hash,
        outgoing: None,
    })?;
    core.show(&record.id)?;
    core.show_tags()?;
    tags::hand_in(core);
    let added = core.store.transfer(&record.id)?;
    Ok(added.expect("it was just added"))
}

/// Records a transfer that failed before there was anything to show of it.
fn refuse_unreadable(
    core: &Core,
    session: &Session,
    record: &TransferRecord,
    reason: &str,
) -> Result<()> {
    let sender = session.device(&record.sender_id);
    let manifest = record.sealed_manifest.as_ref();
    core.store.add_unreadable(
        &Unreadable {
            id: record.id,
            account: session.account,
            peer: record.sender_id,
            peer_name: sender.as_ref().map_or("", |d| &d.name),
            key_no: record.key_no,
            manifest_hash: sha256(manifest.map_or(&[][..], |m| &m.0)),
        },
        reason,
    )?;
    core.show(&record.id)?;
    core.tell(Notice::Failed {
        transfer: record.id,
    });
    Ok(())
}

/// Tells the server how a transfer ended here, as often as it takes.
async fn answer(core: &Core, session: &Session, known: &Ended) -> Result<(), Stop> {
    let id = known.id;
    clean_up(core, known).await?;
    let outcome = match known.state {
        TransferState::Delivered => Outcome::Delivered,
        TransferState::Declined => Outcome::Declined,
        TransferState::Failed => Outcome::Failed,
        _ => {
            core.store.settle(&id)?;
            return Ok(());
        }
    };
    let route = Route {
        account: known.account,
        transfer: id,
        sender: known.peer,
        destination: session.me,
        key_no: known.key_no,
    };
    let receipt = sign_receipt(&session.identity(), &route, &known.manifest_hash, outcome);
    let reason = known.reason.as_deref();
    match session
        .api
        .send_receipt(&id, outcome, reason, &receipt)
        .await
    {
        // The server forgot it, or had already ended it another way.
        Err(error)
            if matches!(
                error.code(),
                Some(Code::NotFound | Code::WrongState | Code::Conflict)
            ) => {}
        result => result?,
    }
    core.store.settle(&id)?;
    core.show(&id)?;
    Ok(())
}

async fn ended_there(
    core: &Core,
    known: &StoredTransfer,
    record: &TransferRecord,
) -> Result<(), Stop> {
    let (state, reason) = match record.state {
        ServerState::Canceled => (TransferState::Canceled, None),
        ServerState::Expired => (TransferState::Expired, None),
        _ => (TransferState::Failed, record.reason.as_deref()),
    };
    ended(core, known, state, reason).await
}

/// Records that the server ended a transfer. There's nobody to send a receipt to.
async fn ended(
    core: &Core,
    known: &StoredTransfer,
    state: TransferState,
    reason: Option<&str>,
) -> Result<(), Stop> {
    let id = known.view.id;
    clean_up(core, &known.ended()).await?;
    let is_news = core.store.finish(&id, state, reason)?;
    core.store.settle(&id)?;
    core.show(&id)?;
    if is_news {
        core.tell(Notice::Failed { transfer: id });
    }
    Ok(())
}

/// Removes what was received of a transfer that won't be saved.
async fn clean_up(core: &Core, known: &Ended) -> Result<()> {
    let Some(root) = known.root.clone() else {
        return Ok(());
    };
    let folder = partial_folder(core, &root, &known.id);
    blocking(move || remove_partial(&folder)).await
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    spawn_blocking(work).await.expect("file work doesn't panic")
}

/// One attempt at receiving a transfer.
struct Receiving<'a> {
    core: &'a Arc<Core>,
    session: &'a Arc<Session>,
    id: Id,
    sender: Id,
}

impl Receiving<'_> {
    async fn run(
        &self,
        known: &StoredTransfer,
        content: Content,
        hint: &mut watch::Receiver<Hint>,
        checked: &mut bool,
    ) -> Result<(), Stop> {
        let (core, stored, check) = (self.core.clone(), known.clone(), !*checked);
        let prepare = move || prepare(&core, &stored, content, check);
        let partial = Arc::new(blocking(prepare).await?);
        *checked = true;

        self.fetch(known, &partial, hint).await?;
        self.core.set_trouble(&self.id, None)?;
        let trailer = self.trailer(&known.view, &partial, hint).await?;
        self.core.show_stage(&known.view, Stage::Finishing);
        self.check_digests(&partial, &trailer)?;

        // The last look at who is trusted, just before anything becomes visible.
        devices::refresh(self.core, self.session).await?;
        check_sender(self.session, &self.sender)?;
        let (core, id) = (self.core.clone(), self.id);
        blocking(move || finish_files(&core, &id, partial)).await
    }

    /// Fetches every chunk that isn't here yet, also while the sender is still uploading.
    async fn fetch(
        &self,
        known: &StoredTransfer,
        partial: &Arc<Partial>,
        hint: &mut watch::Receiver<Hint>,
    ) -> Result<(), Stop> {
        let mut here = ChunkSet::new(partial.content.manifest.chunks());
        let mut files = vec![0; known.view.files.len()];
        for (chunk, _) in self.core.store.pieces(&self.id)? {
            here.insert(chunk);
            let piece = partial.piece(chunk);
            files[piece.place.file as usize] += piece.size;
        }
        let mut live = Live::new(self.core, known, files);
        let mut batch = Batch::new(self, partial, live.meter.clone(), here.clone());
        let fetched = self
            .fetch_all(partial, here, &mut batch, &mut live, hint)
            .await;
        // What arrived counts, whatever stopped the rest.
        batch.checkpoint().await?;
        fetched?;
        live.show(Stage::Finishing);
        Ok(())
    }

    /// Keeps chunks moving, and asks the server for more whenever there may be some.
    async fn fetch_all(
        &self,
        partial: &Arc<Partial>,
        mut here: ChunkSet,
        batch: &mut Batch<'_>,
        live: &mut Live<'_>,
        hint: &mut watch::Receiver<Hint>,
    ) -> Result<(), Stop> {
        let fetching = Arc::new(Fetching {
            core: self.core.clone(),
            session: self.session.clone(),
            partial: partial.clone(),
            id: self.id,
            class: Class::of(partial.content.manifest.total_size()),
            meter: live.meter.clone(),
        });
        let mut on_way = ChunkSet::new(partial.content.manifest.chunks());
        let mut ready = VecDeque::new();
        let mut may_have_more = true;
        let mut moving = Moving::new();
        let mut ticks = Live::ticks();
        loop {
            if may_have_more && ready.is_empty() {
                let stored = self.look(&here, &batch.recorded).await?;
                let next = here.missing();
                ready.extend(next.filter(|c| stored.contains(*c) && !on_way.contains(*c)));
                may_have_more = false;
            }
            if here.is_full() {
                return Ok(());
            }
            while moving.has_room()
                && let Some(chunk) = ready.pop_front()
            {
                on_way.insert(chunk);
                moving.start(fetching.clone().one(chunk));
            }
            let is_idle = moving.is_empty();
            if is_idle {
                // The server may need the room of what's here for what's missing.
                batch.checkpoint().await?;
                live.show(Stage::WaitingForDevice);
            }
            tokio::select! {
                next = moving.next(&live.meter), if !is_idle => match next {
                    Some(fetched) => {
                        let (chunk, hash) = fetched?;
                        on_way.remove(chunk);
                        may_have_more |= hash.is_none() || moving.is_empty();
                        if let Some(hash) = hash {
                            here.insert(chunk);
                            batch.add(chunk, hash).await?;
                        }
                    }
                    None => may_have_more = true,
                },
                news = hint.changed() => {
                    self.heed(news.is_ok(), hint)?;
                    may_have_more = true;
                }
                _ = ticks.tick(), if !is_idle => live.tick(),
                () = tokio::time::sleep(self.core.options.timing.poll), if is_idle => {
                    may_have_more = true;
                }
            }
        }
    }

    /// Asks which chunks the server has, and tells it again which are here if it didn't hear.
    async fn look(&self, here: &ChunkSet, recorded: &ChunkSet) -> Result<ChunkSet, Stop> {
        let total = here.total();
        let status = self.session.api.chunks(&self.id).await?;
        let stored = ChunkSet::from_ranges(total, &status.stored);
        let received = ChunkSet::from_ranges(total, &status.received);
        // The server may have deleted these, believing they were safe here.
        if here
            .missing()
            .any(|c| received.contains(c) && !stored.contains(c))
        {
            return Err(Stop::Failed("chunks_lost"));
        }
        self.core.set_trouble(&self.id, None)?;
        // A lost report is made again, or the server would keep these for nothing.
        let unreported = (0..total)
            .filter(|c| recorded.contains(*c) && stored.contains(*c) && !received.contains(*c));
        let unreported = to_ranges(unreported);
        if !unreported.is_empty() {
            let api = &self.session.api;
            api.report_received(&self.id, &unreported).await?;
        }
        Ok(stored)
    }

    /// Stops when the server ended the transfer, or the sender isn't trusted any more.
    fn heed(&self, is_open: bool, hint: &mut watch::Receiver<Hint>) -> Result<(), Stop> {
        let state = hint.borrow_and_update().state;
        if !is_open || state.is_some_and(ServerState::is_final) {
            return Err(Stop::Changed);
        }
        if self.core.store.is_asked(&self.id)? {
            return Err(Stop::Asked);
        }
        check_sender(self.session, &self.sender)
    }

    async fn wait_for_news(&self, hint: &mut watch::Receiver<Hint>) -> Result<(), Stop> {
        match tokio::time::timeout(self.core.options.timing.poll, hint.changed()).await {
            Ok(news) => self.heed(news.is_ok(), hint),
            Err(_) => Ok(()),
        }
    }

    /// Waits until the sender is finished, and opens the files' digests.
    async fn trailer(
        &self,
        shown: &Transfer,
        partial: &Partial,
        hint: &mut watch::Receiver<Hint>,
    ) -> Result<Trailer, Stop> {
        loop {
            let record = self.session.api.transfer(&self.id).await?;
            if record.state.is_final() {
                return Err(Stop::Changed);
            }
            if let (ServerState::Ready, Some(sealed)) = (record.state, &record.sealed_trailer) {
                let Content {
                    sealer, manifest, ..
                } = &partial.content;
                return Trailer::open(sealer, &sealed.0, manifest.files.len()).map_err(|error| {
                    Stop::Failed(match error {
                        Invalid::UnsupportedVersion => "unsupported_version",
                        _ => "invalid_trailer",
                    })
                });
            }
            self.core.show_stage(shown, Stage::WaitingForDevice);
            self.wait_for_news(hint).await?;
        }
    }

    fn check_digests(&self, partial: &Partial, trailer: &Trailer) -> Result<(), Stop> {
        let manifest = &partial.content.manifest;
        let pieces = self.core.store.pieces(&self.id)?;
        let mut pieces = pieces.iter();
        for (file, expected) in manifest.files.iter().zip(&trailer.digests) {
            let mut digest = FileDigest::new(file.size, manifest.chunk_size);
            let count = file.size.div_ceil(manifest.chunk_size) as usize;
            pieces.by_ref().take(count).for_each(|(_, h)| digest.add(h));
            if digest.finish() != *expected {
                return Err(Stop::Failed("digest_mismatch"));
            }
        }
        Ok(())
    }
}

/// What fetching each chunk of a transfer needs.
struct Fetching {
    core: Arc<Core>,
    session: Arc<Session>,
    partial: Arc<Partial>,
    id: Id,
    class: Class,
    meter: Arc<Meter>,
}

impl Fetching {
    /// Fetches and writes one chunk. It has no hash if the server doesn't have it yet.
    async fn one(self: Arc<Self>, chunk: u64) -> Result<(u64, Option<Hash>), Stop> {
        let piece = self.partial.piece(chunk);
        let traffic = &self.core.traffic;
        let mut backoff = Backoff::new(&self.core.options.timing);
        loop {
            let turn = traffic.queue.turn(Need {
                transfer: self.id,
                class: self.class,
                lane: Lane::Download,
                bytes: piece.size,
            });
            let turn = turn.await;
            let carried = Arc::new(self.meter.begin(&piece));
            let flow = Flow::new(&traffic.down, self.class, &carried);
            let started = Instant::now();
            let sealed = match self.session.api.get_chunk(&self.id, chunk, &flow).await {
                Ok(Chunk::Here(sealed)) => sealed,
                Ok(Chunk::NotYet(wait)) => {
                    drop((flow, carried, turn));
                    traffic.queue.rest(wait).await;
                    return Ok((chunk, None));
                }
                Err(error) => {
                    if matches!(error, Error::Network(_)) {
                        self.meter.retry();
                    }
                    let wait = traffic.retry_in(Lane::Download, &error, &mut backoff);
                    let Some(wait) = wait else {
                        return Err(error.into());
                    };
                    drop((flow, carried, turn));
                    traffic.queue.rest(wait).await;
                    continue;
                }
            };
            drop(flow);
            let took = started.elapsed();
            traffic.queue.arrived(Lane::Download, piece.size, took);
            let partial = self.partial.clone();
            let hash = blocking(move || partial.write(chunk, sealed)).await?;
            carried.finish();
            return Ok((chunk, Some(hash)));
        }
    }
}

/// Pieces that are written but not yet flushed, recorded and reported.
struct Batch<'a> {
    receiving: &'a Receiving<'a>,
    partial: &'a Arc<Partial>,
    meter: Arc<Meter>,
    /// Those that a restart wouldn't lose.
    recorded: ChunkSet,
    done: u64,
    pieces: Vec<(u64, Hash)>,
    bytes: u64,
    since: Instant,
}

impl<'a> Batch<'a> {
    fn new(
        receiving: &'a Receiving<'a>,
        partial: &'a Arc<Partial>,
        meter: Arc<Meter>,
        recorded: ChunkSet,
    ) -> Self {
        Self {
            receiving,
            partial,
            done: meter.done(),
            meter,
            recorded,
            pieces: vec![],
            bytes: 0,
            since: Instant::now(),
        }
    }

    async fn add(&mut self, chunk: u64, hash: Hash) -> Result<(), Stop> {
        self.pieces.push((chunk, hash));
        self.bytes += self.partial.piece(chunk).size;
        if self.bytes >= CHECKPOINT_BYTES || self.since.elapsed() >= CHECKPOINT_TIME {
            self.checkpoint().await?;
        }
        Ok(())
    }

    /// Pieces are recorded only once they're safely on disk, and reported only once recorded.
    async fn checkpoint(&mut self) -> Result<(), Stop> {
        self.since = Instant::now();
        if self.pieces.is_empty() {
            return Ok(());
        }
        let partial = self.partial.clone();
        blocking(move || partial.flush()).await?;
        let mut pieces = std::mem::take(&mut self.pieces);
        pieces.sort_unstable_by_key(|(chunk, _)| *chunk);
        let Receiving {
            core, session, id, ..
        } = self.receiving;
        core.store.add_pieces(id, &pieces)?;
        self.done += std::mem::take(&mut self.bytes);
        let tally = self.meter.tally();
        core.store.set_progress(id, self.done, &tally)?;
        let pieces = pieces.iter().map(|(chunk, _)| *chunk);
        pieces.clone().for_each(|chunk| self.recorded.insert(chunk));
        let ranges = to_ranges(pieces);
        session.api.report_received(id, &ranges).await?;
        Ok(())
    }
}
