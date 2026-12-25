//! Transfers of both directions: one task for each that isn't over, and what the person can do
//! with them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use plop_protocol::Id;
use plop_protocol::limits::MAX_TAGS;
use tokio::sync::{oneshot, watch};
use tokio::task::{AbortHandle, JoinError, JoinHandle, JoinSet};
use tokio::time::Instant;

use crate::account::Session;
use crate::api::{Code, ServerState};
use crate::devices::retire_keys;
use crate::engine::{Backoff, Core, lock};
use crate::error::{Error, Result, disk_words};
use crate::events::retry_after;
use crate::progress::Meter;
use crate::routes::Way;
use crate::send::Confirmed;
use crate::store::StoredTransfer;
use crate::view::{Direction, Notice, TransferState, Trouble};
use crate::{receive, send, tags};

/// How often a transfer may be looked at again at once, before waiting in between.
const LOOKS_AT_ONCE: u32 = 5;
/// How often a received file may disappear before the transfer fails.
const DISAPPEARANCES: u32 = 3;
/// How many chunks of one transfer move at once, if the budget for all of them allows.
const AT_ONCE: usize = 8;
/// How long nothing of the others may move after one of them failed, before they're given up too.
const LAST_CHUNKS: Duration = Duration::from_secs(15);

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
    /// The person asked for something else, such as a pause: look again, however often that is.
    Asked,
    Error(Error),
}

impl Stop {
    /// Whether only the server is in the way, so that a direct connection may go on.
    pub fn is_about_server(&self) -> bool {
        use Trouble::{Offline, QuotaFull, ServerBusy};
        matches!(self, Self::Wait(Offline | QuotaFull | ServerBusy, _))
    }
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

/// News for a running transfer.
#[derive(Clone, Copy, Default)]
pub(crate) struct Hint {
    /// The last one an event gave, if there was one.
    pub state: Option<ServerState>,
    /// Goes up with news that isn't from an event: a new connection, or something the person did.
    pub looks: u32,
}

struct Running {
    hint: watch::Sender<Hint>,
    task: JoinHandle<()>,
}

/// The running transfers of a session.
#[derive(Default)]
pub(crate) struct Transfers {
    running: Mutex<HashMap<Id, Running>>,
    /// The session is over. A command that was still being carried out starts nothing any more.
    is_over: AtomicBool,
    /// Who waits to hear what came of sending one to another device.
    redirects: Mutex<HashMap<Id, oneshot::Sender<Redirected>>>,
}

/// What came of sending a transfer to another device.
pub(crate) enum Redirected {
    To(Id),
    /// It goes to its first device after all, and never left the server.
    Kept,
    /// The first device had it already.
    Delivered,
    /// It ended some other way before.
    Over,
    /// The server can't be reached. It happens once it can.
    Later,
}

impl Transfers {
    /// Wakes a transfer to look at how things are now. False if it isn't running.
    pub fn hint(&self, id: &Id, state: Option<ServerState>) -> bool {
        match lock(&self.running).get(id) {
            Some(running) => {
                running.hint.send_modify(|hint| match state {
                    Some(_) => hint.state = state,
                    None => hint.looks += 1,
                });
                true
            }
            None => false,
        }
    }

    pub fn hint_all(&self) {
        for running in lock(&self.running).values() {
            running.hint.send_modify(|hint| hint.looks += 1);
        }
    }

    fn is_running(&self, id: &Id) -> bool {
        lock(&self.running).contains_key(id)
    }

    pub fn start(core: &Arc<Core>, session: &Arc<Session>, id: Id, direction: Direction) {
        let mut running = lock(&session.transfers.running);
        if running.contains_key(&id) || session.transfers.is_over.load(Ordering::Relaxed) {
            return;
        }
        let (hint, heard) = watch::channel(Hint::default());
        let work = run(core.clone(), session.clone(), id, direction, heard);
        let task = tokio::spawn(work);
        running.insert(id, Running { hint, task });
    }

    /// Stops a transfer's task and waits until it's gone.
    async fn stop(&self, id: &Id) {
        self.redirected(id, Redirected::Over);
        let running = lock(&self.running).remove(id);
        if let Some(Running { task, .. }) = running {
            task.abort();
            let _ = task.await;
        }
    }

    /// Stops every transfer's task, and returns them.
    pub fn stop_all(&self) -> Vec<JoinHandle<()>> {
        let mut running = lock(&self.running);
        self.is_over.store(true, Ordering::Relaxed);
        let tasks: Vec<_> = running.drain().map(|(_, running)| running.task).collect();
        drop(running);
        tasks.iter().for_each(JoinHandle::abort);
        lock(&self.redirects).clear();
        tasks
    }

    /// Hears what comes of sending a transfer to another device. Nothing does once the session is
    /// over.
    fn wait_for_redirect(&self, id: Id) -> oneshot::Receiver<Redirected> {
        let (waits, answer) = oneshot::channel();
        let mut redirects = lock(&self.redirects);
        if !self.is_over.load(Ordering::Relaxed) {
            redirects.insert(id, waits);
        }
        answer
    }

    /// Tells who waits for it what came of sending a transfer to another device.
    pub fn redirected(&self, id: &Id, how: Redirected) {
        if let Some(waits) = lock(&self.redirects).remove(id) {
            // Whoever asked may have stopped waiting.
            let _ = waits.send(how);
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
    let confirmed = Confirmed::default();
    let (mut progress, mut changes, mut vanished) = (0, 0, 0);
    loop {
        hint.mark_unchanged();
        let ended = match direction {
            Direction::Incoming => {
                receive::work(&core, &session, id, &mut hint, &mut checked).await
            }
            Direction::Outgoing => send::work(&core, &session, id, &mut hint, &confirmed).await,
        };
        core.end_progress(&id);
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
            Stop::Asked => {
                // With what moved until just now.
                if let Err(error) = core.show(&id) {
                    core.heed(&error);
                }
                continue;
            }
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
        let mut running = lock(&session.transfers.running);
        // Hints need the same lock, so this sees every one that came too late.
        let is_news = hint.has_changed().unwrap_or(false);
        let state = hint.borrow_and_update().state;
        running.remove(&id);
        state.filter(|_| is_news)
    };
    // Only now, since who asked before it was gone waits for this task.
    let ended = core.store.transfer(&id).ok().flatten();
    session.transfers.redirected(
        &id,
        match ended.map(|ended| ended.view.state) {
            Some(TransferState::Delivered) => Redirected::Delivered,
            Some(_) => Redirected::Over,
            // The one in its place goes to the other device.
            None => Redirected::Later,
        },
    );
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

/// The chunks of one transfer that move over the server now.
pub(crate) struct Moving<T> {
    running: JoinSet<Result<T, Stop>>,
    /// Why no more are started, and since when.
    stopped: Option<(Stop, Instant)>,
}

impl<T: Send + 'static> Moving<T> {
    pub fn new() -> Self {
        Self {
            running: JoinSet::new(),
            stopped: None,
        }
    }

    /// Whether there's nothing to wait for.
    pub fn is_empty(&self) -> bool {
        self.stopped.is_none() && self.running.is_empty()
    }

    pub fn has_room(&self) -> bool {
        self.stopped.is_none() && self.running.len() < AT_ONCE
    }

    /// Starts one more, which ends early if it's aborted.
    pub fn start(
        &mut self,
        work: impl Future<Output = Result<T, Stop>> + Send + 'static,
    ) -> AbortHandle {
        self.running.spawn(work)
    }

    /// The next one that's done. When something temporary stops one of them, the others still
    /// finish first, for as long as their bytes move: on a slow connection those are worth keeping.
    pub async fn next(&mut self, meter: &Meter) -> Option<Result<T, Stop>> {
        loop {
            let next = match &self.stopped {
                Some((_, since)) => {
                    let last = || meter.moved(Way::Server).last;
                    let moved_at = || last().map_or(*since, |at| at.max(*since));
                    let until = moved_at() + LAST_CHUNKS;
                    match tokio::time::timeout_at(until, self.running.join_next()).await {
                        Ok(next) => next,
                        Err(_) if moved_at() + LAST_CHUNKS > Instant::now() => continue,
                        Err(_) => None,
                    }
                }
                None => self.running.join_next().await,
            };
            let Some(next) = next else {
                return self.stopped.take().map(|(stop, _)| Err(stop));
            };
            if next.as_ref().is_err_and(JoinError::is_cancelled) {
                continue;
            }
            match next.expect("moving a chunk doesn't panic") {
                Err(stop @ Stop::Wait(..)) => {
                    self.stopped.get_or_insert((stop, Instant::now()));
                }
                done => return Some(done),
            }
        }
    }
}

/// Lines up what's unfinished here with what's unfinished on the server.
pub(crate) async fn catch_up(core: &Arc<Core>, session: &Arc<Session>) -> Result<()> {
    let published = session.device(&session.me).map(|d| d.keys.key_no);
    let listed = session.api.unfinished_transfers().await?;
    // The server answers again, so what it asked to wait for may be over.
    core.traffic.queue.try_again();
    // Unfinished ones go first, in the order they began; news about them is in the API.
    for (id, direction) in core.store.unsettled_transfers()? {
        if !session.transfers.hint(&id, None) {
            Transfers::start(core, session, id, direction);
        }
    }
    // Oldest first, as they were sent.
    for transfer in listed.iter().rev() {
        changed(core, session, transfer.id, transfer.state).await?;
    }
    let used = listed.iter().filter(|t| t.destination_id == session.me);
    retire_keys(core, session, published, used.map(|t| t.key_no)).await?;
    for id in core.store.all_taken_back()? {
        send::check_taken_back(core, session, &id).await?;
    }
    Ok(())
}

/// Starts work on a transfer the server says is new or changed, if there's any to do.
pub(crate) async fn changed(
    core: &Arc<Core>,
    session: &Arc<Session>,
    id: Id,
    state: ServerState,
) -> Result<()> {
    if session.transfers.is_running(&id) || core.store.is_damaged(&id)? {
        return Ok(());
    }
    if core.store.taken_back(&id)?.is_some() {
        return match state {
            ServerState::Delivered => send::check_taken_back(core, session, &id).await,
            _ => Ok(()),
        };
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
        return Err(too_late());
    }
    // It's recorded, so work that starts from here on already knows.
    session.transfers.stop(&id).await;
    core.show(&id)?;
    Transfers::start(core, session, id, direction);
    Ok(())
}

/// Stops a transfer from moving until it's resumed, also over a restart.
pub(crate) fn pause(core: &Arc<Core>, transfer: Id) -> Result<()> {
    find_any(core, &transfer)?;
    if !core.store.pause(&transfer)? {
        if find_any(core, &transfer)?.view.state.is_finished() {
            return Err(too_late());
        }
        return Err(Error::refused(
            "It's too late to pause it: everything has arrived already.",
        ));
    }
    core.show(&transfer)?;
    if let Ok(session) = core.session() {
        session.transfers.hint(&transfer, None);
    }
    Ok(())
}

pub(crate) fn resume(core: &Arc<Core>, transfer: Id) -> Result<()> {
    find_any(core, &transfer)?;
    core.store.resume(&transfer)?;
    core.show(&transfer)?;
    if let Ok(session) = core.session() {
        session.transfers.hint(&transfer, None);
    }
    Ok(())
}

/// Sends to another device what nobody received yet. The new transfer's ID, or none if the server
/// can't be reached: it's recorded then, and happens once it can. Until it happened, the person can
/// choose yet another device, or the first one again.
pub(crate) async fn redirect(core: &Arc<Core>, transfer: Id, to: Id) -> Result<Option<Id>> {
    let session = core.session()?;
    let known = find(core, &transfer, Direction::Outgoing)?;
    let (core2, session2) = (core.clone(), session.clone());
    let check = move || send::check_redirect(&core2, &session2, &known, &to);
    let checked = tokio::task::spawn_blocking(check).await;
    checked.expect("checking files doesn't panic")?;

    let answer = session.transfers.wait_for_redirect(transfer);
    if !core.store.redirect(&transfer, &to)? {
        lock(&session.transfers.redirects).remove(&transfer);
        // It ended since it was looked at just now.
        return Err(match find_any(core, &transfer)?.view.state {
            TransferState::Delivered => Error::Delivered,
            _ => too_late(),
        });
    }
    core.show(&transfer)?;
    if !session.transfers.hint(&transfer, None) {
        Transfers::start(core, &session, transfer, Direction::Outgoing);
    }
    match answer.await {
        Ok(Redirected::To(id)) => Ok(Some(id)),
        Ok(Redirected::Delivered) => Err(Error::Delivered),
        Ok(Redirected::Over) => Err(too_late()),
        // Signing out or closing Plop ends the wait too.
        Ok(Redirected::Kept | Redirected::Later) | Err(_) => Ok(None),
    }
}

pub(crate) fn retry(core: &Arc<Core>, transfer: Id) -> Result<()> {
    let session = core.session()?;
    core.traffic.queue.try_again();
    session.transfers.hint(&transfer, None);
    Ok(())
}

fn too_late() -> Error {
    Error::refused("It's too late: the transfer is already over.")
}

fn find(core: &Core, id: &Id, direction: Direction) -> Result<StoredTransfer> {
    let found = find_any(core, id)?;
    match found.view.direction == direction {
        true => Ok(found),
        false => Err(no_such_transfer()),
    }
}

fn find_any(core: &Core, id: &Id) -> Result<StoredTransfer> {
    core.store.transfer(id)?.ok_or_else(no_such_transfer)
}

fn no_such_transfer() -> Error {
    Error::refused("There's no such transfer.")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command goes on when Plop closes or the person signs out, and mustn't wait forever.
    #[tokio::test]
    async fn nobody_waits_for_a_redirect_once_the_session_is_over() {
        let transfers = Transfers::default();
        let before = transfers.wait_for_redirect(Id::random());
        transfers.stop_all();
        assert!(before.await.is_err());
        assert!(transfers.wait_for_redirect(Id::random()).await.is_err());
    }
}
