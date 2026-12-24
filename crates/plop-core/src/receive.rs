//! Receiving a transfer: from the server's hint to the signed receipt.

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
use crate::engine::Core;
use crate::error::{Error, Result};
use crate::partial::{
    Content, Partial, file_names, finish_files, partial_folder, prepare, reason, remove_partial,
    resume_saving,
};
use crate::store::{Ended, NewTransfer, StoredTransfer, Unreadable};
use crate::tags;
use crate::transfers::{Hint, Moving, Progress, Stop};
use crate::view::{Notice, TransferState, Trouble};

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
        let (state, reason) = match record.state {
            ServerState::Canceled => (TransferState::Canceled, None),
            ServerState::Expired => (TransferState::Expired, None),
            _ => (TransferState::Failed, record.reason.as_deref()),
        };
        return ended(core, &known, state, reason).await;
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
        let (core, known, check) = (self.core.clone(), known.clone(), !*checked);
        let prepare = move || prepare(&core, &known, content, check);
        let partial = Arc::new(blocking(prepare).await?);
        *checked = true;

        self.fetch(&partial, hint).await?;
        self.core.set_trouble(&self.id, None)?;
        let trailer = self.trailer(&partial, hint).await?;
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
        partial: &Arc<Partial>,
        hint: &mut watch::Receiver<Hint>,
    ) -> Result<(), Stop> {
        let total = partial.content.manifest.chunks();
        let mut here = ChunkSet::new(total);
        let mut done = 0;
        for (chunk, _) in self.core.store.pieces(&self.id)? {
            here.insert(chunk);
            done += partial.piece(chunk).size;
        }
        let mut batch = Batch::new(self, partial, Progress::new(self.core, self.id, done));
        loop {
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
                .filter(|c| here.contains(*c) && stored.contains(*c) && !received.contains(*c));
            let unreported = to_ranges(unreported);
            if !unreported.is_empty() {
                self.session
                    .api
                    .report_received(&self.id, &unreported)
                    .await?;
            }
            if here.is_full() {
                return Ok(());
            }
            let ready: Vec<u64> = here.missing().filter(|c| stored.contains(*c)).collect();
            if ready.is_empty() {
                self.wait_for_news(hint).await?;
                continue;
            }
            let fetched = self
                .fetch_all(partial, ready, &mut here, &mut batch, hint)
                .await;
            // What arrived counts, whatever stopped the rest.
            batch.checkpoint().await?;
            fetched?;
        }
    }

    async fn fetch_all(
        &self,
        partial: &Arc<Partial>,
        ready: Vec<u64>,
        here: &mut ChunkSet,
        batch: &mut Batch<'_>,
        hint: &mut watch::Receiver<Hint>,
    ) -> Result<(), Stop> {
        let mut ready = ready.into_iter();
        let mut moving = Moving::new();
        loop {
            while moving.has_room()
                && let Some(chunk) = ready.next()
            {
                let (session, partial) = (self.session.clone(), partial.clone());
                moving.start(fetch_one(session, partial, self.id, chunk));
            }
            tokio::select! {
                next = moving.next() => {
                    let Some(next) = next else { return Ok(()) };
                    let Some((chunk, hash, size)) = next? else { continue };
                    here.insert(chunk);
                    batch.add(chunk, hash, size).await?;
                }
                news = hint.changed() => self.heed(news.is_ok(), hint)?,
            }
        }
    }

    /// Stops when the server ended the transfer, or the sender isn't trusted any more.
    fn heed(&self, is_open: bool, hint: &mut watch::Receiver<Hint>) -> Result<(), Stop> {
        let state = hint.borrow_and_update().state;
        if !is_open || state.is_some_and(ServerState::is_final) {
            return Err(Stop::Changed);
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

/// Fetches and writes one chunk. None if it isn't on the server yet.
async fn fetch_one(
    session: Arc<Session>,
    partial: Arc<Partial>,
    id: Id,
    chunk: u64,
) -> Result<Option<(u64, Hash, u64)>, Stop> {
    let size = partial.piece(chunk).size;
    let budget = session.chunk_budget.clone();
    let permit = budget.acquire_many_owned(size.div_ceil(1 << 10) as u32);
    let _permit = permit.await.expect("the budget is never closed");
    let sealed = match session.api.get_chunk(&id, chunk).await? {
        Chunk::Here(sealed) => sealed,
        Chunk::NotYet(wait) => {
            drop(_permit);
            tokio::time::sleep(wait).await;
            return Ok(None);
        }
    };
    let (hash, size) = blocking(move || partial.write(chunk, sealed)).await?;
    Ok(Some((chunk, hash, size)))
}

/// Pieces that are written but not yet flushed, recorded and reported.
struct Batch<'a> {
    receiving: &'a Receiving<'a>,
    partial: &'a Arc<Partial>,
    progress: Progress<'a>,
    pieces: Vec<(u64, Hash)>,
    bytes: u64,
    since: Instant,
}

impl<'a> Batch<'a> {
    fn new(
        receiving: &'a Receiving<'a>,
        partial: &'a Arc<Partial>,
        progress: Progress<'a>,
    ) -> Self {
        Self {
            receiving,
            partial,
            progress,
            pieces: vec![],
            bytes: 0,
            since: Instant::now(),
        }
    }

    async fn add(&mut self, chunk: u64, hash: Hash, size: u64) -> Result<(), Stop> {
        self.pieces.push((chunk, hash));
        self.bytes += size;
        self.progress.add(size);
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
        self.bytes = 0;
        pieces.sort_unstable_by_key(|(chunk, _)| *chunk);
        let Receiving {
            core, session, id, ..
        } = self.receiving;
        core.store.add_pieces(id, &pieces)?;
        core.store.set_done(id, self.progress.done)?;
        self.progress.show();
        let ranges = to_ranges(pieces.iter().map(|(chunk, _)| *chunk));
        session.api.report_received(id, &ranges).await?;
        Ok(())
    }
}
