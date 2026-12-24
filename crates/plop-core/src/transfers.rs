//! Transfers of both directions: one task for each that isn't over, and what the person can do
//! with them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use plop_protocol::Id;
use plop_protocol::limits::MAX_TAGS;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::account::Session;
use crate::api::{Code, ServerState};
use crate::devices::retire_keys;
use crate::engine::{Backoff, Core, lock};
use crate::error::{Error, Result, disk_words};
use crate::events::retry_after;
use crate::view::{Direction, Event, Notice, TransferState, Trouble};
use crate::{receive, send, tags};

/// How often a transfer may be looked at again at once, before waiting in between.
const LOOKS_AT_ONCE: u32 = 5;
/// How often a received file may disappear before the transfer fails.
const DISAPPEARANCES: u32 = 3;
/// How many chunks of one transfer move at once, if the budget for all of them allows.
const AT_ONCE: usize = 8;
/// How long the others may go on after one of them failed.
const LAST_CHUNKS: Duration = Duration::from_secs(15);
/// How often progress is shown.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// Why a transfer's work stopped before its end.
pub(crate) enum Stop {
    /// Something in the way that may pass, and how long the server asked to wait.
    Wait(Trouble, Option<Duration>),
    /// Something in the way that only news can change.
    Hold(Trouble),
    /// A received file isn't on this PC any more.
    Vanished(PathBuf),
    /// It can't be delivered, for one of the protocol's reasons.
    Failed(&'static str),
    /// The server says it's over, or the person decided so: look again.
    Changed,
    Error(Error),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        let wait = retry_after(&error);
        match error {
            Error::Network(_) => Self::Wait(Trouble::Offline, None),
            Error::Api { ref code, .. } => match code {
                Code::RateLimited | Code::BufferFull | Code::Internal | Code::Unavailable => {
                    Self::Wait(Trouble::ServerBusy, wait)
                }
                Code::QuotaFull => Self::Wait(Trouble::QuotaFull, wait),
                Code::WrongState => Self::Changed,
                _ => Self::Error(error),
            },
            Error::Disk { path, source } => Self::Wait(disk_trouble(path, &source), None),
            _ => Self::Error(error),
        }
    }
}

/// Names what's wrong with a file or folder.
fn disk_trouble(path: PathBuf, error: &std::io::Error) -> Trouble {
    use std::io::ErrorKind;
    // Sharing violation and lock violation.
    const LOCKED: [i32; 2] = [32, 33];
    match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => {
            let folder = path.parent().unwrap_or(&path);
            Trouble::DiskFull {
                needed: 0,
                free: plop_os::free_space(folder).unwrap_or(0),
            }
        }
        ErrorKind::NotFound | ErrorKind::NotADirectory => Trouble::FileMissing { path },
        ErrorKind::PermissionDenied => Trouble::FileForbidden { path },
        _ if error.raw_os_error().is_some_and(|c| LOCKED.contains(&c)) => {
            Trouble::FileLocked { path }
        }
        _ => {
            let name = path.file_name().unwrap_or(path.as_os_str()).display();
            let words = disk_words(error);
            Trouble::Other {
                message: format!("\"{name}\" can't be used: {words}. Plop tries again by itself."),
            }
        }
    }
}

/// News for a running transfer: the last state an event gave, if there was one.
#[derive(Clone, Copy, Default)]
pub(crate) struct Hint {
    pub state: Option<ServerState>,
}

struct Running {
    hint: watch::Sender<Hint>,
    task: JoinHandle<()>,
}

/// The running transfers of a session.
#[derive(Default)]
pub(crate) struct Transfers(Mutex<HashMap<Id, Running>>);

impl Transfers {
    /// Wakes a transfer to look at how things are now. False if it isn't running.
    pub fn hint(&self, id: &Id, state: Option<ServerState>) -> bool {
        match lock(&self.0).get(id) {
            Some(running) => {
                running
                    .hint
                    .send_modify(|hint| hint.state = state.or(hint.state));
                true
            }
            None => false,
        }
    }

    pub fn hint_all(&self) {
        for running in lock(&self.0).values() {
            running.hint.send_modify(|_| {});
        }
    }

    fn is_running(&self, id: &Id) -> bool {
        lock(&self.0).contains_key(id)
    }

    pub fn start(core: &Arc<Core>, session: &Arc<Session>, id: Id, direction: Direction) {
        let mut running = lock(&session.transfers.0);
        if running.contains_key(&id) {
            return;
        }
        let (hint, heard) = watch::channel(Hint::default());
        let work = run(core.clone(), session.clone(), id, direction, heard);
        let task = tokio::spawn(work);
        running.insert(id, Running { hint, task });
    }

    /// Stops a transfer's task and waits until it's gone.
    async fn stop(&self, id: &Id) {
        let running = lock(&self.0).remove(id);
        if let Some(Running { task, .. }) = running {
            task.abort();
            let _ = task.await;
        }
    }

    pub fn stop_all(&self) {
        for (_, running) in lock(&self.0).drain() {
            running.task.abort();
        }
    }
}

/// Works on one transfer until it's over for both sides, however long that takes.
async fn run(
    core: Arc<Core>,
    session: Arc<Session>,
    id: Id,
    direction: Direction,
    mut hint: watch::Receiver<Hint>,
) {
    let mut backoff = Backoff::new(&core.options.timing);
    let mut checked = false;
    let (mut progress, mut changes, mut vanished) = (0, 0, 0);
    loop {
        hint.mark_unchanged();
        let ended = match direction {
            Direction::Incoming => {
                receive::work(&core, &session, id, &mut hint, &mut checked).await
            }
            Direction::Outgoing => send::work(&core, &session, id, &mut hint).await,
        };
        let Err(stop) = ended else { break };
        let done = core.store.transfer(&id).ok().flatten();
        let done = done.map_or(0, |t| t.view.done_bytes);
        if done > progress {
            progress = done;
            backoff.reset();
        }
        let stop = match stop {
            Stop::Vanished(path) => {
                tracing::warn!(transfer = %id, "a received file disappeared");
                vanished += 1;
                if vanished < DISAPPEARANCES {
                    Stop::Wait(removed_by_another(&path), None)
                } else {
                    Stop::Failed("chunks_lost")
                }
            }
            stop => stop,
        };
        let stop = match stop {
            Stop::Failed(reason) => {
                fail(&core, &id, reason).map_or_else(Stop::Error, |()| Stop::Changed)
            }
            stop => stop,
        };
        let (trouble, wait) = match stop {
            // Looking again at once is right a few times, but never forever.
            Stop::Changed | Stop::Failed(_) | Stop::Vanished(_) => {
                changes += 1;
                if changes % LOOKS_AT_ONCE == 0 {
                    tokio::time::sleep(backoff.next()).await;
                }
                continue;
            }
            Stop::Wait(trouble, wait) => {
                let wait = wait.unwrap_or_default().max(backoff.next());
                (trouble, Some(wait))
            }
            Stop::Hold(trouble) => (trouble, None),
            Stop::Error(error) => {
                tracing::warn!(transfer = %id, err = %error.for_log(), "a transfer stopped");
                if session.ended_by(&core, &error) {
                    break;
                }
                let trouble = Trouble::Other {
                    message: error.to_string(),
                };
                (
                    trouble,
                    Some(backoff.next().max(retry_after(&error).unwrap_or_default())),
                )
            }
        };
        let trouble = match (direction, trouble) {
            (Direction::Incoming, Trouble::FileMissing { .. }) => Trouble::FolderMissing {
                folder: core.receive_folder(),
            },
            // That's what a virus scanner or the indexer still reading a new file looks like.
            (Direction::Incoming, Trouble::FileForbidden { path }) => Trouble::FileLocked { path },
            (_, trouble) => trouble,
        };
        if let Err(error) = core.set_trouble(&id, Some(&trouble)) {
            tracing::warn!(transfer = %id, err = %error.for_log(), "couldn't record what a transfer waits for");
            core.heed(&error);
        }
        match wait {
            Some(wait) => {
                // Either way it's time to look again.
                let _ = tokio::time::timeout(wait, hint.changed()).await;
            }
            None => {
                let _ = hint.changed().await;
            }
        }
    }
    let missed = {
        let mut running = lock(&session.transfers.0);
        // Hints need the same lock, so this sees every one that came too late.
        let is_news = hint.has_changed().unwrap_or(false);
        let state = hint.borrow_and_update().state;
        running.remove(&id);
        state.filter(|_| is_news)
    };
    if let Some(state) = missed {
        session.work.transfer(id, state);
    }
}

fn removed_by_another(path: &Path) -> Trouble {
    let name = path.file_name().unwrap_or_default().display();
    Trouble::Other {
        message: format!(
            "Another program removed \"{name}\" while it was being received, perhaps a virus scanner. Plop gets it again."
        ),
    }
}

fn fail(core: &Core, id: &Id, reason: &str) -> Result<()> {
    if core.store.finish(id, TransferState::Failed, Some(reason))? {
        core.show(id)?;
        core.tell(Notice::Failed { transfer: *id });
    }
    Ok(())
}

/// The chunks of one transfer that are moving now.
pub(crate) struct Moving<T> {
    running: JoinSet<Result<T, Stop>>,
    /// Why no more are started, and how long the others may take to finish.
    stopped: Option<(Stop, tokio::time::Instant)>,
}

impl<T: Send + 'static> Moving<T> {
    pub fn new() -> Self {
        Self {
            running: JoinSet::new(),
            stopped: None,
        }
    }

    pub fn has_room(&self) -> bool {
        self.stopped.is_none() && self.running.len() < AT_ONCE
    }

    pub fn start(&mut self, work: impl Future<Output = Result<T, Stop>> + Send + 'static) {
        self.running.spawn(work);
    }

    /// The next one that's done. When something temporary stops one of them, the others still
    /// finish first: on a slow connection, what they already moved is worth keeping.
    pub async fn next(&mut self) -> Option<Result<T, Stop>> {
        loop {
            let next = match &self.stopped {
                Some((_, until)) => {
                    let next = tokio::time::timeout_at(*until, self.running.join_next()).await;
                    next.unwrap_or(None)
                }
                None => self.running.join_next().await,
            };
            let Some(next) = next else {
                return self.stopped.take().map(|(stop, _)| Err(stop));
            };
            match next.expect("moving a chunk doesn't panic") {
                Err(stop @ Stop::Wait(..)) => {
                    let until = tokio::time::Instant::now() + LAST_CHUNKS;
                    self.stopped.get_or_insert((stop, until));
                }
                done => return Some(done),
            }
        }
    }
}

/// Shows progress now and then, not for every chunk.
pub(crate) struct Progress<'a> {
    core: &'a Core,
    id: Id,
    pub done: u64,
    shown: Instant,
}

impl<'a> Progress<'a> {
    pub fn new(core: &'a Core, id: Id, done: u64) -> Self {
        let progress = Self {
            core,
            id,
            done,
            shown: Instant::now(),
        };
        progress.show();
        progress
    }

    pub fn add(&mut self, bytes: u64) {
        self.done += bytes;
        if self.shown.elapsed() >= PROGRESS_INTERVAL {
            self.shown = Instant::now();
            self.show();
        }
    }

    /// Shows where it stands now, however recently it was shown.
    pub fn show(&self) {
        self.core
            .emit(Event::Progress(Box::new(crate::view::Progress {
                transfer: self.id,
                stage: Some(crate::view::Stage::Moving),
                done_bytes: self.done,
                files: vec![],
                bytes_per_second: None,
                seconds_left: None,
                saved_bytes: 0,
                retries: 0,
                route: None,
            })));
    }
}

/// Lines up what's unfinished here with what's unfinished on the server.
pub(crate) async fn catch_up(core: &Arc<Core>, session: &Arc<Session>) -> Result<()> {
    let published = session.device(&session.me).map(|d| d.keys.key_no);
    let listed = session.api.unfinished_transfers().await?;
    // Unfinished ones go first, in the order they began; news about them is in the API.
    for (id, direction) in core.store.unsettled_transfers()? {
        if !session.transfers.hint(&id, None) {
            Transfers::start(core, session, id, direction);
        }
    }
    // Oldest first, as they were sent.
    for transfer in listed.iter().rev() {
        changed(core, session, transfer.id, transfer.state)?;
    }
    let used = listed.iter().filter(|t| t.destination_id == session.me);
    retire_keys(core, session, published, used.map(|t| t.key_no)).await
}

/// Starts work on a transfer the server says is new or changed, if there's any to do.
pub(crate) fn changed(
    core: &Arc<Core>,
    session: &Arc<Session>,
    id: Id,
    state: ServerState,
) -> Result<()> {
    if session.transfers.is_running(&id) || core.store.is_damaged(&id)? {
        return Ok(());
    }
    let direction = match core.store.transfer(&id)? {
        None => match core.store.forgotten(&id)? {
            // It's never received again, but the server may still have to hear how it ended.
            Some(known)
                if known.settled
                    && (known.direction == Direction::Outgoing || state.is_final()) =>
            {
                return Ok(());
            }
            Some(known) => known.direction,
            None if state.is_final() => return Ok(()),
            None => Direction::Incoming,
        },
        Some(known) => {
            let undelivered = known.view.state != TransferState::Delivered;
            let more_to_do = match known.view.direction {
                // Offered again after it ended here: its receipt was lost.
                Direction::Incoming => !state.is_final(),
                // Delivered after all.
                Direction::Outgoing => state == ServerState::Delivered && undelivered,
            };
            if known.settled && !more_to_do {
                return Ok(());
            }
            known.view.direction
        }
    };
    Transfers::start(core, session, id, direction);
    Ok(())
}

/// Records a transfer to send and starts it. It's sent even if Plop restarts in between.
pub(crate) async fn send(
    core: &Arc<Core>,
    to: Id,
    text: Option<String>,
    tags: Vec<String>,
    files: Vec<PathBuf>,
) -> Result<Id> {
    let session = core.session()?;
    if !session.is_trusted() {
        return Err(Error::refused(
            "This device is still waiting to be approved.",
        ));
    }
    let (core2, session2) = (core.clone(), session.clone());
    let prepare = move || send::prepare(&core2, &session2, to, text, tags, files);
    let id = tokio::task::spawn_blocking(prepare)
        .await
        .expect("preparing a transfer doesn't panic")?;
    core.show(&id)?;
    core.show_tags()?;
    tags::hand_in(core);
    Transfers::start(core, &session, id, Direction::Outgoing);
    Ok(id)
}

pub(crate) async fn send_again(core: &Arc<Core>, transfer: Id) -> Result<Id> {
    let known = find(core, &transfer, Direction::Outgoing)?;
    let files = known.view.files.into_iter().filter_map(|f| f.path);
    send(
        core,
        known.view.peer,
        known.view.text,
        known.view.tags.into_iter().take(MAX_TAGS).collect(),
        files.collect(),
    )
    .await
}

pub(crate) async fn cancel(core: &Arc<Core>, transfer: Id) -> Result<()> {
    let session = core.session()?;
    find(core, &transfer, Direction::Outgoing)?;
    let ended = core
        .store
        .finish(&transfer, TransferState::Canceled, None)?;
    end_by_person(core, &session, transfer, Direction::Outgoing, ended).await
}

/// Moving files into place isn't interrupted halfway: once that began, it's delivered.
pub(crate) async fn decline(core: &Arc<Core>, transfer: Id) -> Result<()> {
    let session = core.session()?;
    find(core, &transfer, Direction::Incoming)?;
    let (receiving, declined) = (TransferState::Receiving, TransferState::Declined);
    let ended = core.store.advance(&transfer, receiving, declined)?;
    end_by_person(core, &session, transfer, Direction::Incoming, ended).await
}

/// Goes on until the server knows that a transfer `ended` here.
async fn end_by_person(
    core: &Arc<Core>,
    session: &Arc<Session>,
    id: Id,
    direction: Direction,
    ended: bool,
) -> Result<()> {
    if !ended {
        return Err(Error::refused(
            "It's too late: the transfer is already over.",
        ));
    }
    // It's recorded, so work that starts from here on already knows.
    session.transfers.stop(&id).await;
    core.show(&id)?;
    Transfers::start(core, session, id, direction);
    Ok(())
}

pub(crate) fn retry(core: &Arc<Core>, transfer: Id) -> Result<()> {
    let session = core.session()?;
    session.transfers.hint(&transfer, None);
    Ok(())
}

fn find(core: &Core, id: &Id, direction: Direction) -> Result<crate::store::StoredTransfer> {
    core.store
        .transfer(id)?
        .filter(|t| t.view.direction == direction)
        .ok_or_else(|| Error::refused("There's no such transfer."))
}
