//! Sending a transfer: from the person's files to the destination's signed receipt.

mod ways;

use std::collections::BTreeSet;
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind};
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use plop_protocol::limits::DEFAULT_CHUNK_SIZE;
use plop_protocol::{
    Bytes, Codec, ContentKey, FileDigest, FileEntry, Hash, Id, Manifest, Outcome, Piece, Route,
    Sealer, Trailer, encode_piece, piece_hash, seal_key, sha256, sign_transfer, verify_receipt,
};
use tokio::sync::watch;
use tokio::task::spawn_blocking;
use tokio::time::Instant;

use crate::account::Session;
use crate::api::{Code, NewTransfer as ServerTransfer, ServerState, TransferRecord};
use crate::chunks::ChunkSet;
use crate::devices;
use crate::direct;
use crate::engine::{Backoff, Core, lock};
use crate::error::{Error, Result};
use crate::kinds;
use crate::partial::read_at;
use crate::progress::{Carried, Flow, Live, Meter};
use crate::queue::{Class, Lane, Need};
use crate::routes::Way;
use crate::store::{Addressed, KnownDevice, NewTransfer, Outgoing, Replacing, StoredTransfer, now};
use crate::tags;
use crate::transfers::{Hint, Redirected, Stop, Transfers};
use crate::view::{
    Direction, Notice, Passage, Stage, TransferState, Trouble, allowance, sealed_size,
};

/// How often one transfer is started before it's given up. Whatever keeps it from finishing would
/// otherwise make it upload the same bytes forever.
const MOST_STARTS: u64 = 5;
/// The reason of one that ran out of time without ever being uploaded completely.
const NEVER_UPLOADED: &str = "never_uploaded";
/// How long to wait at most before asking again about a transfer nobody signed for yet.
const SELDOM: Duration = Duration::from_secs(3600);
/// How long the destination may need to tell the server of the chunks that went directly. It's
/// longer than it waits before it connects again.
const LAST_REPORTS: Duration = Duration::from_secs(64);

/// Checks and records a transfer, ready to be sent.
pub(crate) fn prepare(
    core: &Core,
    session: &Session,
    to: Id,
    text: Option<String>,
    tags: Vec<String>,
    files: Vec<PathBuf>,
) -> Result<Id> {
    let destination = destination(session, &to)?;
    if core.sending().needs_online {
        check_reachable(core, session, &destination)?;
    }
    let mut paths = Vec::with_capacity(files.len());
    let mut entries = Vec::with_capacity(files.len());
    for file in files {
        let path = std::path::absolute(&file).map_err(Error::disk(&file))?;
        let entry = describe(&path)?;
        check_size(&destination, &entry)?;
        paths.push(path);
        entries.push(entry);
    }
    let manifest = Manifest {
        v: 1,
        created_at: now(),
        text: text.filter(|t| !t.is_empty()),
        tags: tags::rules::unique(&tags),
        chunk_size: DEFAULT_CHUNK_SIZE,
        files: entries,
    };
    if let Passage::TooLarge(most) = passage(core, session, &destination, &manifest) {
        return Err(Error::refused(format!(
            "That's too much for one send: your account allows {}. Send it in parts.",
            allowance(most)
        )));
    }
    let id = Id::random();
    let sealed = seal(session, &id, &destination, &manifest)?;
    core.store.add_transfer(&NewTransfer {
        id,
        account: session.account,
        peer: to,
        peer_name: &destination.name,
        key_no: destination.keys.key_no,
        manifest: &manifest,
        manifest_hash: sha256(&sealed.sealed_manifest),
        outgoing: Some((&sealed, &paths)),
    })?;
    Ok(id)
}

/// How a transfer can get to a device, as things are now.
fn passage(
    core: &Core,
    session: &Session,
    destination: &KnownDevice,
    manifest: &Manifest,
) -> Passage {
    let directly = destination.capabilities.direct
        && direct::may_go_on(core, session, &destination.id, Direction::Outgoing);
    let sizes = manifest.files.iter().map(|file| file.size);
    core.sending().passage(sizes, directly)
}

/// The destination, if it may be sent anything.
fn destination(session: &Session, id: &Id) -> Result<KnownDevice> {
    let device = session
        .device(id)
        .filter(|d| session.trusts(&d.id) && d.id != session.me)
        .ok_or_else(|| Error::refused("That device isn't one of your trusted devices."))?;
    if device.keys_refused {
        return Err(Error::refused(format!(
            "The server gave keys for {} that contradict earlier ones, so nothing is sent to it. \
             Remove it and add it again.",
            device.name
        )));
    }
    if !device.capabilities.receive {
        return Err(Error::refused(format!(
            "{} can't receive anything.",
            device.name
        )));
    }
    Ok(device)
}

/// Nothing waits on a server that only passes things on.
fn check_reachable(core: &Core, session: &Session, destination: &KnownDevice) -> Result<()> {
    if !core.is_online() {
        return Err(Error::refused(
            "This PC isn't connected to the server. Send it once it is.",
        ));
    }
    if !session.known().online.contains(&destination.id) {
        return Err(Error::refused(format!(
            "{name} is offline, and your server doesn't keep anything for it. Open Plop on {name}, then send it.",
            name = destination.name
        )));
    }
    Ok(())
}

/// Whether a file may be read, found out by opening it once. One that another program has open
/// counts, since that passes, and one that opening would download isn't tried.
pub fn check_readable(path: &Path, found: &Metadata) -> io::Result<()> {
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const LOCKED: [i32; 2] = [32, 33];
    if found.file_attributes() & RECALL_ON_OPEN != 0 {
        return Ok(());
    }
    match File::open(path) {
        Err(error) if !error.raw_os_error().is_some_and(|c| LOCKED.contains(&c)) => Err(error),
        _ => Ok(()),
    }
}

fn describe(path: &Path) -> Result<FileEntry> {
    let why = |error: io::Error| match error.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => Error::refused(format!(
            "{} isn't there any more. Choose it again.",
            path.display()
        )),
        ErrorKind::PermissionDenied => Error::refused(format!(
            "Windows doesn't let Plop read {}. Change its permissions in File Explorer, or choose another file.",
            path.display()
        )),
        _ => Error::disk(path)(error),
    };
    let found = std::fs::metadata(path).map_err(why)?;
    if !found.is_file() {
        return Err(Error::refused(format!(
            "{} isn't a file. To send a folder, choose the files in it.",
            path.display()
        )));
    }
    check_readable(path, &found).map_err(why)?;
    let name = path.to_str().and(path.file_name()).and_then(|n| n.to_str());
    let name = name.ok_or_else(|| {
        Error::refused(format!(
            "{} has a name that can't be sent. Rename it first.",
            path.display()
        ))
    })?;
    Ok(FileEntry {
        name: name.to_owned(),
        size: found.len(),
        media_type: None,
        modified_at: modified_at(&found),
    })
}

fn modified_at(file: &Metadata) -> Option<i64> {
    let since = file.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(since.as_secs()).ok()
}

/// Checks what can be known before a transfer is taken back from its first device.
pub(crate) fn check_redirect(
    core: &Core,
    session: &Session,
    known: &StoredTransfer,
    to: &Id,
) -> Result<()> {
    if known.view.state == TransferState::Delivered {
        return Err(Error::Delivered);
    }
    let destination = destination(session, to)?;
    let going_to = known.redirect_to.unwrap_or(known.view.peer);
    if destination.id == known.view.peer && destination.id != going_to {
        return Ok(());
    }
    if destination.id == going_to {
        return Err(Error::refused(format!(
            "It's on its way to {} already.",
            destination.name
        )));
    }
    if core.sending().needs_online {
        check_reachable(core, session, &destination)?;
    }
    let Some(sealed) = core.store.outgoing(&known.view.id)? else {
        // It's over, which the caller finds out.
        return Ok(());
    };
    let sealer = Sealer::new(known.view.id, &sealed.key);
    let manifest = Manifest::open(&sealer, &sealed.sealed_manifest)?;
    if let Passage::TooLarge(most) = passage(core, session, &destination, &manifest) {
        return Err(Error::refused(format!(
            "That's too much for {}: your account allows {} on the way there.",
            destination.name,
            allowance(most)
        )));
    }
    for (path, before) in paths(known).iter().zip(&manifest.files) {
        let now = describe(path)?;
        check_size(&destination, &now)?;
        if (now.size, now.modified_at) != (before.size, before.modified_at) {
            return Err(Error::refused(format!(
                "{} has changed since you sent it. Send it to {} as something new.",
                before.name, destination.name
            )));
        }
    }
    Ok(())
}

fn check_size(destination: &KnownDevice, file: &FileEntry) -> Result<()> {
    let limit = destination.capabilities.max_file_bytes;
    match limit.is_some_and(|limit| file.size > limit) {
        true => Err(Error::refused(format!(
            "{} is too large for {} to receive.",
            file.name, destination.name
        ))),
        false => Ok(()),
    }
}

fn paths(known: &StoredTransfer) -> Vec<PathBuf> {
    let files = known.view.files.iter().map(|file| file.path.clone());
    files
        .map(|path| path.expect("a transfer to send has a path for each file"))
        .collect()
}

/// Seals a manifest under a new content key for the destination, and signs it.
fn seal(
    session: &Session,
    id: &Id,
    destination: &KnownDevice,
    manifest: &Manifest,
) -> Result<Outgoing> {
    let route = Route {
        account: session.account,
        transfer: *id,
        sender: session.me,
        destination: destination.id,
        key_no: destination.keys.key_no,
    };
    let key = ContentKey::random();
    let sealed_key = seal_key(&route, &destination.keys.enc_pub, &key)?;
    let sealed_manifest = manifest.seal(&Sealer::new(*id, &key))?;
    let signature = sign_transfer(&session.identity(), &route, &sealed_key, &sealed_manifest);
    Ok(Outgoing {
        key,
        sealed_key,
        sealed_manifest,
        signature,
    })
}

/// Does whatever a transfer still needs, until the destination signed for it or it failed.
pub(crate) async fn work(
    core: &Arc<Core>,
    session: &Arc<Session>,
    id: Id,
    hint: &mut watch::Receiver<Hint>,
    confirmed: &Confirmed,
) -> Result<(), Stop> {
    let Some(known) = core.store.transfer(&id)? else {
        return forget(core, session, id).await;
    };
    let sending = Sending {
        core,
        session,
        id,
        destination: known.view.peer,
        known: &known,
        confirmed,
    };
    let state = known.view.state;
    match (state, known.redirect_to) {
        (TransferState::Sending | TransferState::Sent, Some(to)) => {
            return sending.redirect(to, hint).await;
        }
        (TransferState::Sending, None) if known.paused => return sending.rest(hint).await,
        _ => {}
    }
    match state {
        TransferState::Sending => sending.send(hint).await,
        TransferState::Sent => sending.wait_for_receipt(hint).await,
        _ => sending.withdraw().await,
    }
}

/// Makes sure the server drops a transfer whose record is gone from here.
async fn forget(core: &Core, session: &Session, id: Id) -> Result<(), Stop> {
    match session.api.cancel(&id).await {
        Err(error)
            if !matches!(
                error.code(),
                Some(Code::NotFound | Code::WrongState | Code::Conflict)
            ) =>
        {
            Err(error.into())
        }
        _ => Ok(core.store.settle(&id)?),
    }
}

/// One attempt at sending a transfer.
struct Sending<'a> {
    core: &'a Arc<Core>,
    session: &'a Arc<Session>,
    id: Id,
    destination: Id,
    known: &'a StoredTransfer,
    confirmed: &'a Confirmed,
}

/// Chunks the destination said it has safely, during this run of Plop. The server may hear that
/// later.
pub(crate) type Confirmed = Mutex<BTreeSet<u64>>;

impl Sending<'_> {
    async fn send(&self, hint: &mut watch::Receiver<Hint>) -> Result<(), Stop> {
        // From before the try on, so that no chance is missed.
        let (looks, chances) = (hint.borrow().looks, self.session.direct.chances());
        match self.try_to_send(hint).await {
            Err(Stop::Wait(Trouble::NoDirect, _)) => {
                self.wait_for_direct(hint, looks, chances).await
            }
            sent => sent,
        }
    }

    /// Whether it's more than the server can keep.
    fn only_goes_directly(&self) -> bool {
        let sizes = self.known.view.files.iter().map(|file| file.size);
        self.core.sending().passage(sizes, true) == Passage::OnlyDirect
    }

    /// Waits until a connection to the destination is worth another try, for as long as something may
    /// wait on the server.
    async fn wait_for_direct(
        &self,
        hint: &mut watch::Receiver<Hint>,
        looks: u32,
        mut chances: watch::Receiver<()>,
    ) -> Result<(), Stop> {
        let Sending { core, session, .. } = *self;
        let begun_at = core.store.begun_at(&self.id)?;
        core.set_trouble(&self.id, Some(&Trouble::NoDirect))?;
        core.end_progress(&self.id);
        loop {
            let news = *hint.borrow_and_update();
            if news.looks != looks || news.state.is_some_and(ServerState::is_final) {
                return Err(Stop::Asked);
            }
            self.check_destination()?;
            if !direct::takes_direct(session, &self.destination) {
                return Err(Stop::Failed("direct_off"));
            }
            let waited = now().saturating_sub(begun_at).max(0).cast_unsigned();
            let left = core
                .sending()
                .waits_for
                .map(|most| most.saturating_sub(waited));
            if left == Some(0) {
                return Err(Stop::Failed("no_direct"));
            }
            let is_possible =
                direct::may_connect(core, session, &self.destination, Direction::Outgoing);
            let next_try = async {
                if !is_possible {
                    std::future::pending::<()>().await;
                }
                if let Some(until) = session.direct.rests_until(&self.destination, true) {
                    tokio::time::sleep_until(until).await;
                }
                // Another transfer may have the only connection.
                let _ = core.traffic.direct_up.acquire().await;
            };
            // Now and then the clock is looked at, which goes on while the computer sleeps.
            let left = Duration::from_secs(left.unwrap_or(u64::MAX)).min(SELDOM);
            tokio::select! {
                () = next_try => return Err(Stop::Asked),
                news = hint.changed() => news.map_err(|_| Stop::Changed)?,
                _ = chances.changed() => {}
                () = tokio::time::sleep(left) => {}
            }
        }
    }

    async fn try_to_send(&self, hint: &mut watch::Receiver<Hint>) -> Result<(), Stop> {
        self.check_destination()?;
        let sealed = self.core.store.outgoing(&self.id)?;
        let sealed = sealed.ok_or(Stop::Failed("signed_out"))?;
        let sealer = Sealer::new(self.id, &sealed.key);
        let manifest = Manifest::open(&sealer, &sealed.sealed_manifest).map_err(Error::from)?;
        if self.known.view.trouble.is_none() {
            self.core.show_stage(&self.known.view, Stage::Connecting);
        }
        let mut record = match self.create(&sealed, &manifest).await {
            Err(Stop::Error(error)) if error.is(Code::StaleKey) => {
                return self.reseal(&manifest).await;
            }
            record => record?,
        };
        let destination = self.session.device(&self.destination);
        let best = destination.map_or(Codec::Gzip, |d| d.capabilities.codec());
        let codecs = manifest.files.iter().map(|file| match () {
            () if kinds::is_compressed(&file.name) => Codec::Stored,
            () => best,
        });
        let source = Arc::new(Source {
            paths: paths(self.known),
            first_chunks: manifest.first_chunks(),
            codecs: codecs.collect(),
            sealer,
            manifest,
        });
        if record.expired_unfinished() {
            return self.start_over(&source).await;
        }
        if record.state.is_final() {
            return self.conclude(&record);
        }
        if !self.only_goes_directly() {
            self.core.set_trouble(&self.id, None)?;
        }

        if record.state == ServerState::Open {
            self.upload(&source, hint).await?;
            self.check_wishes()?;
            record = self.complete(&source).await?;
            if record.state.is_final() {
                return self.conclude(&record);
            }
        }
        self.is_sent(&record)
    }

    fn check_destination(&self) -> Result<(), Stop> {
        if self.session.trusts(&self.destination) {
            Ok(())
        } else {
            Err(Stop::Failed("destination_revoked"))
        }
    }

    /// Creating it again repeats the same bytes, so an answer that got lost does no harm.
    async fn create(&self, sealed: &Outgoing, manifest: &Manifest) -> Result<TransferRecord, Stop> {
        let (core, session) = (self.core, self.session);
        let is_large = Class::of(self.known.view.total_bytes) == Class::Large;
        // One that ran out of time waiting for room on the server waits for the room first.
        let may_be_direct = self.only_goes_directly()
            || is_large
                && core.store.starts(&self.id)? <= 1
                && direct::has_hope(core, session, &self.destination);
        let direct = core.store.tell_direct(&self.id, may_be_direct)?;
        let new = ServerTransfer {
            id: self.id,
            destination_id: self.destination,
            key_no: self.known.key_no,
            sealed_key: Bytes(sealed.sealed_key.clone()),
            sealed_manifest: Bytes(sealed.sealed_manifest.clone()),
            signature: sealed.signature,
            chunks: manifest.chunks(),
            bytes: sealed_size(manifest.files.iter().map(|f| f.size)),
            direct,
        };
        let created = self.session.api.create_transfer(&new).await;
        created.map_err(|error| match error.code() {
            Some(Code::DestinationRevoked) => Stop::Failed("destination_revoked"),
            Some(Code::DestinationOffline) => Stop::Failed("destination_offline"),
            Some(Code::TooLarge) => Stop::Failed("too_large"),
            Some(Code::Conflict) => Stop::Failed("conflict"),
            _ => error.into(),
        })
    }

    /// The destination replaced its key before the transfer reached the server.
    async fn reseal(&self, manifest: &Manifest) -> Result<(), Stop> {
        devices::refresh(self.core, self.session).await?;
        self.check_destination()?;
        let destination = destination(self.session, &self.destination)?;
        if destination.keys.key_no == self.known.key_no {
            return Err(Stop::Wait(Trouble::ServerBusy, None));
        }
        let sealed = seal(self.session, &self.id, &destination, manifest)?;
        let hash = sha256(&sealed.sealed_manifest);
        let key_no = destination.keys.key_no;
        self.core.store.reseal(&self.id, key_no, &hash, &sealed)?;
        Err(Stop::Changed)
    }

    /// The server stopped waiting for the rest, so nobody received it: a new transfer takes this
    /// one's place. A file that can't be read is waited for first, since the new one would end the
    /// same way.
    async fn start_over(&self, source: &Arc<Source>) -> Result<(), Stop> {
        if !self.only_goes_directly() && self.core.store.starts(&self.id)? >= MOST_STARTS {
            return self.end(TransferState::Expired, Some(NEVER_UPLOADED));
        }
        let total = source.manifest.chunks();
        let read = self.core.store.pieces(&self.id)?;
        let read = ChunkSet::of(total, read.iter().map(|(chunk, _)| *chunk));
        let stopped_at = read.missing().next();
        let files = source.clone();
        let check = spawn_blocking(move || files.check(stopped_at));
        check.await.expect("reading a file doesn't panic")?;

        let destination = destination(self.session, &self.destination)?;
        self.replace(&destination, &source.manifest, Replacing::Expired)?;
        Ok(())
    }

    /// Uploads the chunks the server doesn't have.
    async fn upload(
        &self,
        source: &Arc<Source>,
        hint: &mut watch::Receiver<Hint>,
    ) -> Result<(), Stop> {
        let total = source.manifest.chunks();
        if total == 0 {
            return Ok(());
        }
        let status = self.session.api.chunks(&self.id).await?;
        let there = [status.stored, status.received].concat();
        let mut there = ChunkSet::from_ranges(total, &there);
        // One this device never read can't be there, whatever the server says.
        let read = self.core.store.pieces(&self.id)?;
        there.keep_only(&ChunkSet::of(total, read.iter().map(|(chunk, _)| *chunk)));
        lock(self.confirmed).iter().for_each(|c| there.insert(*c));

        let mut files = vec![0; source.paths.len()];
        for piece in (0..total)
            .filter(|c| there.contains(*c))
            .map(|c| source.piece(c))
        {
            files[piece.place.file as usize] += piece.size;
        }
        let mut live = Live::new(self.core, self.known, files);
        live.meter.correct();
        let uploaded = self.upload_all(source, there, &mut live, hint).await;
        live.record()?;
        uploaded?;
        live.show(Stage::Finishing);
        Ok(())
    }

    /// Stops when the person paused it, or wants it to go to another device.
    fn check_wishes(&self) -> Result<(), Stop> {
        match self.core.store.is_asked(&self.id)? {
            true => Err(Stop::Asked),
            false => Ok(()),
        }
    }

    /// Does nothing until the person resumes it. Once, and after each new connection, it asks
    /// whether it's over: another device or the server may have ended it, or an answer got lost.
    async fn rest(&self, hint: &mut watch::Receiver<Hint>) -> Result<(), Stop> {
        let mut looks = None;
        loop {
            // First, so that whatever is asked for after the check wakes this again.
            let news = *hint.borrow_and_update();
            self.check_paused()?;
            if looks != Some(news.looks) || news.state.is_some_and(ServerState::is_final) {
                looks = Some(news.looks);
                match self.session.api.transfer(&self.id).await {
                    // It starts over once it's resumed.
                    Ok(record) if record.expired_unfinished() => {}
                    Ok(record) if record.state.is_final() => return self.conclude(&record),
                    Ok(record) if record.state == ServerState::Ready => {
                        return self.is_sent(&record);
                    }
                    // Nothing hurries: the next connection asks again.
                    _ => {}
                }
            }
            if hint.changed().await.is_err() {
                return Err(Stop::Changed);
            }
        }
    }

    fn check_paused(&self) -> Result<(), Stop> {
        let now = self.core.store.transfer(&self.id)?;
        match now.is_some_and(|now| now.paused && now.redirect_to.is_none()) {
            true => Ok(()),
            false => Err(Stop::Asked),
        }
    }

    /// Records that everything is on the server, also when it was paused only just before.
    fn is_sent(&self, record: &TransferRecord) -> Result<(), Stop> {
        self.keeps_until(record)?;
        let (sending, sent) = (TransferState::Sending, TransferState::Sent);
        self.core.store.advance(&self.id, sending, sent)?;
        self.core.show(&self.id)?;
        Err(Stop::Changed)
    }

    /// Takes the transfer back from the server, then sends it to the device the person chose.
    async fn redirect(&self, to: Id, hint: &mut watch::Receiver<Hint>) -> Result<(), Stop> {
        if !self.core.is_online() {
            // It's tried all the same, but nobody should have to wait for that.
            self.tell(Redirected::Later);
        }
        // What this PC knows may be out of date: an answer or an event may have been lost.
        let found = match self.session.api.transfer(&self.id).await {
            Ok(record) => Some(record),
            Err(error) if error.is(Code::NotFound) => None,
            Err(error) => {
                self.tell(Redirected::Later);
                return Err(error.into());
            }
        };
        if to == self.destination {
            let ended = found.as_ref().filter(|r| r.state == ServerState::Canceled);
            let declined = ended.filter(|r| self.has_receipt(r, Outcome::Declined));
            if ended.is_none() || declined.is_some() {
                // Nothing was taken back yet, or the device doesn't want it, so it isn't sent there
                // again. However else it ended is found out as usual.
                self.core.store.forget_redirect(&self.id, &to)?;
                self.tell(Redirected::Kept);
                return declined.map_or(Err(Stop::Asked), |record| self.conclude(record));
            }
        }
        let is_ready = found.is_some_and(|r| r.state == ServerState::Ready);
        let sealed = self.core.store.outgoing(&self.id)?;
        let sealed = sealed.ok_or(Stop::Failed("signed_out"))?;
        let sealer = Sealer::new(self.id, &sealed.key);
        let manifest = Manifest::open(&sealer, &sealed.sealed_manifest).map_err(Error::from)?;
        let taken_back = async {
            // It may be putting everything in its place just now, and then signs for it.
            let may_be_done = is_ready && self.has_all(manifest.chunks()).await?;
            let record = self.take_back().await?;
            if !may_be_done || record.state != ServerState::Canceled {
                return Ok(record);
            }
            let is_delivered = |hint: &Hint| hint.state == Some(ServerState::Delivered);
            let patience = self.core.options.timing.first_retry * 2;
            let _ = tokio::time::timeout(patience, hint.wait_for(is_delivered)).await;
            self.session.api.transfer(&self.id).await
        };
        match taken_back.await {
            Ok(record) if record.state == ServerState::Delivered => {
                self.core.store.forget_redirect(&self.id, &to)?;
                self.tell(Redirected::Delivered);
                return self.conclude(&record);
            }
            Ok(record) if record.state.is_final() => {}
            // The server didn't cancel it after all: ask again.
            Ok(_) => return Err(Stop::Wait(Trouble::ServerBusy, None)),
            Err(error) if error.is(Code::NotFound) => {
                // It never got there, or was forgotten long after it ended, however that was.
                if self.known.view.state == TransferState::Sent {
                    return self.end(TransferState::Expired, None);
                }
            }
            Err(error) => {
                self.tell(Redirected::Later);
                return Err(error.into());
            }
        }
        let Ok(destination) = destination(self.session, &to) else {
            let name = self.session.device(&to).map(|device| device.name);
            let name = name.as_ref().unwrap_or(&self.known.view.peer_name);
            if !self.core.store.address_anew(&self.id, &to, name)? {
                return Err(Stop::Changed);
            }
            // It must not go to the first one instead.
            return self.end(TransferState::Failed, Some("destination_revoked"));
        };
        let new = self.replace(&destination, &manifest, Replacing::Redirected)?;
        self.tell(Redirected::To(new));
        Ok(())
    }

    fn tell(&self, how: Redirected) {
        self.session.transfers.redirected(&self.id, how);
    }

    /// Whether the destination is there and said that it has every chunk.
    async fn has_all(&self, total: u64) -> Result<bool> {
        if !self.session.known().online.contains(&self.destination) {
            return Ok(false);
        }
        let status = self.session.api.chunks(&self.id).await?;
        Ok(ChunkSet::from_ranges(total, &status.received).is_full())
    }

    /// Cancels it on the server. If that's too late, the record says how it ended.
    async fn take_back(&self) -> Result<TransferRecord> {
        match self.session.api.cancel(&self.id).await {
            Err(error) if matches!(error.code(), Some(Code::WrongState | Code::Conflict)) => {
                self.session.api.transfer(&self.id).await
            }
            answer => answer,
        }
    }

    /// Lets a new transfer with the same content take this one's place. Returns its ID.
    fn replace(
        &self,
        destination: &KnownDevice,
        manifest: &Manifest,
        why: Replacing,
    ) -> Result<Id, Stop> {
        let id = Id::random();
        let sealed = seal(self.session, &id, destination, manifest)?;
        let new = NewTransfer {
            id,
            account: self.session.account,
            peer: destination.id,
            peer_name: &destination.name,
            key_no: destination.keys.key_no,
            manifest,
            manifest_hash: sha256(&sealed.sealed_manifest),
            outgoing: Some((&sealed, &paths(self.known))),
        };
        if !self.core.replace_transfer(self.id, &new, why)? {
            return Err(Stop::Changed);
        }
        Transfers::start(self.core, self.session, id, Direction::Outgoing);
        Ok(id)
    }

    async fn complete(&self, source: &Source) -> Result<TransferRecord, Stop> {
        let manifest = &source.manifest;
        let pieces = self.core.store.pieces(&self.id)?;
        let mut pieces = pieces.iter();
        let digests = manifest.files.iter().map(|file| {
            let mut digest = FileDigest::new(file.size, manifest.chunk_size);
            let count = file.size.div_ceil(manifest.chunk_size) as usize;
            pieces
                .by_ref()
                .take(count)
                .for_each(|(_, hash)| digest.add(hash));
            digest.finish()
        });
        let trailer = Trailer {
            v: 1,
            digests: digests.collect(),
        };
        let sealed = trailer.seal(&source.sealer);
        let until = Instant::now() + LAST_REPORTS;
        let mut wait = LAST_REPORTS / 256;
        loop {
            let completed = self.session.api.complete(&self.id, sealed.clone()).await;
            match completed {
                Err(error) if error.is(Code::MissingChunks) => {
                    if lock(self.confirmed).is_empty() {
                        // The next attempt asks which ones, and uploads them.
                        return Err(Stop::Wait(Trouble::ServerBusy, None));
                    }
                    if Instant::now() > until {
                        // The destination can't tell the server. That's nobody's trouble yet.
                        lock(self.confirmed).clear();
                        return Err(Stop::Changed);
                    }
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(LAST_REPORTS / 32);
                    self.check_wishes()?;
                }
                completed => return Ok(completed?),
            }
        }
    }

    /// Nothing is left to do but hear from the destination, so this asks only when there's news.
    /// Events say when it's over. Now and then it's asked as well, in case one got lost.
    async fn wait_for_receipt(&self, hint: &mut watch::Receiver<Hint>) -> Result<(), Stop> {
        let mut wait = self.core.options.timing.ask_again;
        loop {
            self.check_wishes()?;
            self.check_destination()?;
            match self.session.api.transfer(&self.id).await {
                Ok(record) if record.state.is_final() => return self.conclude(&record),
                Ok(record) => {
                    if self.keeps_until(&record)? {
                        self.core.show(&self.id)?;
                    }
                }
                Err(error) if error.is(Code::NotFound) => {
                    return self.end(TransferState::Expired, None);
                }
                Err(error) => return Err(error.into()),
            }
            self.core.set_trouble(&self.id, None)?;
            loop {
                match tokio::time::timeout(wait, hint.changed()).await {
                    Ok(Ok(())) => break,
                    Ok(Err(_)) => return Err(Stop::Changed),
                    Err(_) => wait = (wait * 2).min(SELDOM),
                }
                // A new connection asks about everything anyway.
                if self.core.is_online() {
                    break;
                }
            }
        }
    }

    /// Records until when the server waits for the destination. True if that's news.
    fn keeps_until(&self, record: &TransferRecord) -> Result<bool> {
        let until = record.expires_at.map(|at| at.as_second());
        self.core.store.set_expiry(&self.id, until)
    }

    /// The transfer is over here; makes sure the server knows, and hears if it was delivered
    /// before that.
    async fn withdraw(&self) -> Result<(), Stop> {
        match self.take_back().await {
            Ok(record) => self.conclude(&record),
            Err(error) if error.is(Code::NotFound) => Ok(self.core.store.settle(&self.id)?),
            Err(error) => Err(error.into()),
        }
    }

    /// Records how the server says it ended. "Delivered" takes the destination's signature.
    fn conclude(&self, record: &TransferRecord) -> Result<(), Stop> {
        if !self.core.store.exists(&self.id)? {
            return Ok(self.core.store.settle(&self.id)?);
        }
        match record.state {
            ServerState::Delivered if self.has_receipt(record, Outcome::Delivered) => {
                let id = &self.id;
                if self.core.store.finish(id, TransferState::Delivered, None)? {
                    self.core.store.set_done(id, self.known.view.total_bytes)?;
                } else {
                    self.core.store.deliver_late(id)?;
                }
                self.core.store.settle(id)?;
                self.core.show(id)?;
                self.core.tell(Notice::Delivered { transfer: *id });
                Ok(())
            }
            ServerState::Delivered if self.known.view.state.is_finished() => {
                tracing::warn!(transfer = %self.id, "a delivery without a valid receipt");
                Ok(self.core.store.settle(&self.id)?)
            }
            ServerState::Delivered => Err(Stop::Hold(Trouble::UnverifiedReceipt)),
            ServerState::Canceled if self.has_receipt(record, Outcome::Declined) => {
                self.end(TransferState::Declined, None)
            }
            ServerState::Canceled => self.end(TransferState::Canceled, None),
            ServerState::Expired => self.end(TransferState::Expired, None),
            ServerState::Failed => self.end(TransferState::Failed, record.reason.as_deref()),
            // The server didn't cancel it after all: ask again.
            ServerState::Open | ServerState::Ready => Err(Stop::Wait(Trouble::ServerBusy, None)),
        }
    }

    fn end(&self, state: TransferState, reason: Option<&str>) -> Result<(), Stop> {
        let is_news = self.core.store.finish(&self.id, state, reason)?;
        self.core.store.settle(&self.id)?;
        self.core.show(&self.id)?;
        if is_news {
            self.core.tell(Notice::Failed { transfer: self.id });
        }
        Ok(())
    }

    fn has_receipt(&self, record: &TransferRecord, outcome: Outcome) -> bool {
        has_receipt(self.session, &self.known.addressed(), record, outcome)
    }
}

/// Whether the destination itself signed this outcome.
fn has_receipt(
    session: &Session,
    sent: &Addressed,
    record: &TransferRecord,
    outcome: Outcome,
) -> bool {
    let Some(receipt) = &record.receipt else {
        return false;
    };
    let Some(destination) = session.device(&sent.peer) else {
        return false;
    };
    let route = Route {
        account: sent.account,
        transfer: sent.id,
        sender: session.me,
        destination: sent.peer,
        key_no: sent.key_no,
    };
    let key = &destination.keys.sign_pub;
    verify_receipt(&route, key, &sent.manifest_hash, outcome, receipt).is_ok()
}

/// Asks whether the device a transfer was taken back from had received it before that, and shows it
/// on the one in its place. The server knows for a few days after it ended.
pub(crate) async fn check_taken_back(core: &Core, session: &Session, id: &Id) -> Result<()> {
    let Some(sent) = core.store.taken_back(id)? else {
        return Ok(());
    };
    let had_received = match session.api.transfer(id).await {
        Ok(record) if record.state == ServerState::Delivered => {
            let is_signed = has_receipt(session, &sent, &record, Outcome::Delivered);
            if !is_signed {
                tracing::warn!(transfer = %id, "a delivery without a valid receipt");
            }
            is_signed
        }
        // It may still say so.
        Ok(_) => return Ok(()),
        Err(error) if error.is(Code::NotFound) => false,
        Err(error) => return Err(error),
    };
    let item = core.store.end_taken_back(id, had_received)?;
    item.filter(|_| had_received)
        .map_or(Ok(()), |item| core.show(&item))
}

/// The files being sent.
struct Source {
    paths: Vec<PathBuf>,
    first_chunks: Vec<u64>,
    codecs: Vec<Codec>,
    sealer: Sealer,
    manifest: Manifest,
}

impl Source {
    fn piece(&self, chunk: u64) -> Piece {
        self.manifest
            .piece(&self.first_chunks, chunk)
            .expect("only chunks the manifest has are asked for")
    }

    /// Whether every file can still be sent, and the piece can be read where it stopped.
    fn check(&self, stopped_at: Option<u64>) -> Result<(), Stop> {
        for at in 0..self.paths.len() {
            self.open(at)?;
        }
        if let Some(chunk) = stopped_at {
            self.read(&self.piece(chunk))?;
        }
        Ok(())
    }

    /// Opens a file, unless it isn't what the manifest describes any more.
    fn open(&self, at: usize) -> Result<File, Stop> {
        let (path, entry) = (&self.paths[at], &self.manifest.files[at]);
        let file = File::open(path).map_err(Error::disk(path))?;
        let now = file.metadata().map_err(Error::disk(path))?;
        if now.len() != entry.size || modified_at(&now) != entry.modified_at {
            return Err(Stop::Failed("file_changed"));
        }
        Ok(file)
    }

    fn read(&self, piece: &Piece) -> Result<Vec<u8>, Stop> {
        let at = piece.place.file as usize;
        let file = self.open(at)?;
        let mut data = vec![0; piece.size as usize];
        let read = read_at(&file, &mut data, piece.offset).map_err(Error::disk(&self.paths[at]))?;
        read.then_some(data).ok_or(Stop::Failed("file_changed"))
    }

    /// Reads and seals a chunk. Its hash is recorded before the server can have it.
    fn seal(&self, core: &Core, id: &Id, chunk: u64) -> Result<Vec<u8>, Stop> {
        let piece = self.piece(chunk);
        let data = self.read(&piece)?;
        let hash = piece_hash(&data);
        match core.store.piece(id, chunk)? {
            Some(before) if before != hash => return Err(Stop::Failed("file_changed")),
            Some(_) => {}
            None => core.store.add_pieces(id, &[(chunk, hash)])?,
        }
        let coded = encode_piece(self.codecs[piece.place.file as usize], &data);
        drop(data);
        Ok(self.sealer.seal_chunk(&piece.place, &coded))
    }
}

/// What uploading each chunk of a transfer needs.
struct Uploading {
    core: Arc<Core>,
    session: Arc<Session>,
    source: Arc<Source>,
    id: Id,
    class: Class,
    meter: Arc<Meter>,
}

impl Uploading {
    /// Uploads one chunk, slowing down when the server asks for it. `begun` is set once it has its
    /// turn.
    async fn one(
        self: Arc<Self>,
        chunk: u64,
        begun: Arc<AtomicBool>,
    ) -> Result<(u64, Arc<Carried>), Stop> {
        let piece = self.source.piece(chunk);
        let traffic = &self.core.traffic;
        let mut backoff = Backoff::new(&self.core.options.timing);
        loop {
            let turn = traffic.queue.turn(Need {
                transfer: self.id,
                class: self.class,
                lane: Lane::Upload,
                bytes: piece.size,
            });
            let turn = turn.await;
            begun.store(true, Ordering::Relaxed);
            let carried = Arc::new(self.meter.begin(&piece, Way::Server));
            let this = self.clone();
            let (sealed, hash) = spawn_blocking(move || {
                let sealed = this.source.seal(&this.core, &this.id, chunk)?;
                let hash = sha256(&sealed);
                Ok::<(Vec<u8>, Hash), Stop>((sealed, hash))
            })
            .await
            .expect("sealing doesn't panic")?;
            let flow = Flow::new(&traffic.up, self.class, &carried);
            let api = &self.session.api;
            let started = Instant::now();
            match api.put_chunk(&self.id, chunk, sealed, &hash, flow).await {
                Ok(()) => {
                    let took = started.elapsed();
                    traffic.queue.arrived(Lane::Upload, piece.size, took);
                    return Ok((chunk, carried));
                }
                Err(error) => {
                    if matches!(error, Error::Network(_)) {
                        self.meter.retry();
                    }
                    let wait = traffic.retry_in(Lane::Upload, &error, &mut backoff);
                    let Some(wait) = wait else {
                        return Err(error.into());
                    };
                    drop((carried, turn));
                    traffic.queue.rest(wait).await;
                }
            }
        }
    }
}
