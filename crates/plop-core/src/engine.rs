//! The engine an interface holds, and the state its parts share.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use plop_protocol::Id;
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;

use crate::error::{Error, Result};
use crate::partial::hex;
use crate::queue::Traffic;
use crate::secrets::{SecretStore, Vault};
use crate::store::{NewTransfer, Replacing, Store, StoredTransfer, now, remove_copies};
use crate::view::{
    Account, Choices, Command, Connection, Cursor, Day, Event, ItemDetails, LOWEST_LIMIT, Limits,
    MissingFile, Notice, Page, Problem, Progress, Query, Reply, Sending, Settings, Snapshot, Stage,
    Tag, Transfer, TransferState, Trouble,
};
use crate::{account, devices, export, library, pairing, tags, transfers};

/// How many events an interface may fall behind before it gets the whole snapshot instead.
const EVENT_BACKLOG: usize = 256;
const DATABASE: &str = "plop.db";
const RECEIVE_FOLDER: &str = "receive_folder";
const LIBRARY_KEEPS: &str = "library_keeps";
const LIMITS: &str = "limits";
const DIRECT: &str = "direct";
const PARTIALS: &str = "partials";
const DATABASE_WORKED: &str = "database_worked";

/// Where an engine keeps things, and as what it introduces itself.
#[derive(Clone)]
pub struct Options {
    /// Holds the database.
    pub data_folder: PathBuf,
    /// Where received files go until the person chooses another folder.
    pub receive_folder: PathBuf,
    /// What the server is told, such as `desktop/0.1.0`.
    pub client: String,
    pub secrets: Arc<dyn SecretStore>,
    pub timing: Timing,
    /// How many bytes a folder's drive has left. Only tests change this.
    pub free_space: fn(&Path) -> io::Result<u64>,
    /// Moves files to the Recycle Bin. Only tests change this.
    pub recycle: fn(&[PathBuf]) -> Vec<io::Result<PathBuf>>,
}

impl Options {
    /// Options for the `desktop` client at `version`.
    pub fn new(
        data_folder: PathBuf,
        receive_folder: PathBuf,
        secrets: Arc<dyn SecretStore>,
        version: &str,
    ) -> Self {
        Self {
            data_folder,
            receive_folder,
            client: format!("desktop/{version}"),
            secrets,
            timing: Timing::default(),
            free_space: plop_os::free_space,
            recycle: plop_os::recycle::recycle,
        }
    }
}

/// How long things may take. Only tests change these.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// The event connection is dropped after hearing nothing for this long.
    pub silence: Duration,
    /// Retries wait this long at first, then twice as long each time.
    pub first_retry: Duration,
    pub longest_retry: Duration,
    /// How long a QR code can be used.
    pub pairing: Duration,
    /// How long a transfer waits for news before asking.
    pub poll: Duration,
    /// The same once it's sent, then twice as long each time, up to an hour.
    pub ask_again: Duration,
    /// How long opening a direct connection may take.
    pub open_direct: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            silence: Duration::from_secs(75),
            first_retry: Duration::from_secs(1),
            longest_retry: Duration::from_secs(60),
            pairing: Duration::from_secs(600),
            poll: Duration::from_secs(30),
            ask_again: Duration::from_secs(300),
            open_direct: Duration::from_secs(5),
        }
    }
}

/// Plop without an interface. It works until it's dropped, in the Tokio runtime it was started
/// in. Dropping it at any moment is safe: what was unfinished goes on at the next start.
pub struct Engine {
    core: Arc<Core>,
    runtime: Handle,
    /// What it does by itself, whether or not anyone is signed in.
    tasks: [JoinHandle<()>; 2],
}

impl Engine {
    /// Opens the database, and connects if this device is signed in. Must be called inside a
    /// Tokio runtime; everything else can be called from any thread and awaited anywhere.
    pub fn start(options: Options) -> Result<Self, Problem> {
        let open = || {
            let core = Core::open(options)?;
            account::resume(&core)?;
            Ok(core)
        };
        let core = open().inspect_err(|error: &Error| {
            tracing::error!(err = %error.for_log(), "the engine couldn't start");
        })?;
        core.traces.notify_one();
        Ok(Self {
            tasks: [
                tokio::spawn(library::keep_tidy(
                    Arc::downgrade(&core),
                    core.connected.clone(),
                )),
                tokio::spawn(library::keep_clear(
                    Arc::downgrade(&core),
                    core.traces.clone(),
                )),
            ],
            core,
            runtime: Handle::current(),
        })
    }

    /// Carries out a command. It goes on even if the caller stops waiting for the answer.
    pub async fn run(&self, command: Command) -> Result<Reply, Problem> {
        let core = self.core.clone();
        let running = self
            .runtime
            .spawn(async move { carry_out(&core, command).await });
        match running.await {
            Ok(result) => Ok(result.inspect_err(|error| {
                tracing::warn!(err = %error.for_log(), "a command failed");
            })?),
            Err(_) => Err(closing()),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.core.view().snapshot.clone()
    }

    // The library, always read away from the caller's thread

    /// A page of what `query` finds, from its first item or after a page's `next`.
    pub async fn library(
        &self,
        query: Query,
        after: Option<Cursor>,
        limit: usize,
    ) -> Result<Page, Problem> {
        self.read(move |core| library::page(core, &query, after, limit))
            .await
    }

    pub async fn library_count(&self, query: Query) -> Result<u64, Problem> {
        self.read(move |core| core.store.count_items(&query)).await
    }

    /// How many items each day has, in the order of the query. Days without any are left out.
    pub async fn library_days(&self, query: Query) -> Result<Vec<Day>, Problem> {
        self.read(move |core| library::days(core, &query)).await
    }

    /// What there is to filter by.
    pub async fn library_choices(&self) -> Result<Choices, Problem> {
        self.read(library::choices).await
    }

    /// Everything about an item. None when it isn't in the library any more.
    pub async fn item(&self, id: Id) -> Result<Option<ItemDetails>, Problem> {
        self.read(move |core| library::item(core, &id)).await
    }

    /// Which files of these items aren't where they were. It looks at the disk, so ask only about
    /// what's on the screen.
    pub async fn look_for_files(&self, items: Vec<Id>) -> Result<Vec<MissingFile>, Problem> {
        self.read(move |core| library::look_for_files(core, &items))
            .await
    }

    /// Every tag, by name.
    pub async fn tags(&self) -> Result<Vec<Tag>, Problem> {
        self.read(tags::all).await
    }

    /// The few tags to show ready to tap where something is sent.
    pub async fn quick_tags(&self) -> Result<Vec<Tag>, Problem> {
        self.read(tags::quick).await
    }

    /// Tags that fit what was typed so far, the best first.
    pub async fn suggest_tags(&self, typed: String) -> Result<Vec<Tag>, Problem> {
        self.read(move |core| tags::suggest(core, &typed)).await
    }

    async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Core) -> Result<T> + Send + 'static,
    ) -> Result<T, Problem> {
        let core = self.core.clone();
        match self.runtime.spawn_blocking(move || read(&core)).await {
            Ok(result) => Ok(result.inspect_err(|error| {
                tracing::warn!(err = %error.for_log(), "the library couldn't be read");
            })?),
            Err(_) => Err(closing()),
        }
    }

    /// Follows what happens, starting with everything as it is now.
    pub fn events(&self) -> Events {
        let view = self.core.view();
        Events {
            first: Some(Event::Everything(Box::new(view.snapshot.clone()))),
            receiver: view.sender.subscribe(),
            core: Arc::downgrade(&self.core),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
        if let Some(session) = lock(&self.core.session).take() {
            session.stop();
        }
    }
}

/// For a PC whose Plop is being deleted with its data: takes it out of the account, and deletes its
/// keys and sign-in even when the server can't be told within `patience`.
pub async fn remove_for_good(options: Options, patience: Duration) -> Result<(), Problem> {
    let vault = Vault(options.secrets.clone());
    let database = options.data_folder.join(DATABASE);
    if let Ok(engine) = Engine::start(options) {
        // If it isn't told, the account's other devices still show this one, and can remove it.
        let _ = tokio::time::timeout(patience, engine.run(Command::Leave)).await;
    }
    let copies = remove_copies(&database);
    vault.forget_sign_in()?;
    vault.forget_keys()?;
    Ok(copies?)
}

/// A stream of events. It ends when the engine is dropped.
pub struct Events {
    first: Option<Event>,
    receiver: broadcast::Receiver<Event>,
    core: Weak<Core>,
}

impl Events {
    pub async fn next(&mut self) -> Option<Event> {
        if let Some(first) = self.first.take() {
            return Some(first);
        }
        match self.receiver.recv().await {
            Ok(event) => Some(event),
            Err(RecvError::Closed) => None,
            Err(RecvError::Lagged(_)) => {
                let core = self.core.upgrade()?;
                let view = core.view();
                self.receiver = view.sender.subscribe();
                Some(Event::Everything(Box::new(view.snapshot.clone())))
            }
        }
    }
}

fn closing() -> Problem {
    Error::refused("Plop is closing, or ran into a mistake of its own.").into()
}

async fn carry_out(core: &Arc<Core>, command: Command) -> Result<Reply> {
    use Command as C;
    match command {
        C::Register {
            server,
            invite,
            username,
            password,
            device_name,
        } => account::register(core, &server, &invite, &username, &password, &device_name).await?,
        C::SignIn {
            server,
            username,
            password,
            device_name,
        } => account::sign_in(core, &server, &username, &password, &device_name).await?,
        C::ResetPassword {
            server,
            username,
            code,
            password,
            device_name,
        } => {
            account::reset_password(core, &server, &username, &code, &password, &device_name)
                .await?;
        }
        C::ChangePassword { password } => account::change_password(core, &password).await?,
        C::JoinLink { link, device_name } => {
            account::join_by_link(core, &link, &device_name).await?;
        }
        C::JoinCode {
            server,
            code,
            device_name,
        } => account::join_by_code(core, &server, &code, &device_name).await?,
        C::SignOut => account::sign_out(core).await?,
        C::PlanLeave => return Ok(Reply::WouldLose(account::plan_leave(core)?)),
        C::Leave => account::leave(core).await?,
        C::Connect => core.session()?.reconnect.notify_one(),
        C::Invite => pairing::invite(core).await?,
        C::CancelInvite => pairing::cancel_invite(core).await?,
        C::Compare { device } => pairing::compare(core, device).await?,
        C::NumbersMatch => pairing::numbers_match(core).await?,
        C::NumbersDiffer => pairing::numbers_differ(core).await?,
        C::Reject { device } => pairing::reject(core, device).await?,
        C::PlanRevoke { device } => {
            return Ok(Reply::WouldLose(devices::plan_revoke(core, device)?));
        }
        C::Revoke {
            device,
            keep,
            remove,
            keep_received,
        } => devices::revoke(core, device, &keep, &remove, keep_received).await?,
        C::Rename { device, name } => devices::rename(core, device, &name).await?,
        C::ReplaceKey => devices::replace_key(core).await?,
        C::SetDeviceDefault { device, to } => {
            devices::set_device_default(core, device, to).await?;
        }
        C::SetAccountDefault { to } => devices::set_account_default(core, to).await?,
        C::Send {
            to,
            text,
            tags,
            files,
        } => {
            return Ok(Reply::Sending(
                transfers::send(core, to, text, tags, files).await?,
            ));
        }
        C::SendAgain { transfer } => {
            return Ok(Reply::Sending(transfers::send_again(core, transfer).await?));
        }
        C::Cancel { transfer } => transfers::cancel(core, transfer).await?,
        C::Decline { transfer } => transfers::decline(core, transfer).await?,
        C::Retry { transfer } => transfers::retry(core, transfer)?,
        C::Pause { transfer } => transfers::pause(core, transfer)?,
        C::Resume { transfer } => transfers::resume(core, transfer)?,
        C::Redirect { transfer, to } => {
            if let Some(id) = transfers::redirect(core, transfer, to).await? {
                return Ok(Reply::Sending(id));
            }
        }
        C::SetLimits { up, down } => core.set_limits(Limits { up, down })?,
        C::SetDirect { on } => core.set_direct(on)?,
        C::SetReceiveFolder { folder } => core.set_receive_folder(folder)?,
        C::SetTags { items, add, remove } => {
            blocking(core, move |core| {
                library::set_tags(core, &items, &add, &remove)
            })
            .await?;
        }
        C::SetFavorite { items, on } => {
            blocking(core, move |core| library::set_favorite(core, &items, on)).await?;
        }
        C::SetRead { items, on } => {
            blocking(core, move |core| library::set_read(core, &items, on)).await?;
        }
        C::Forget { items } => {
            let forget = move |core: &Core| library::forget(core, &items);
            return Ok(Reply::LeftAlone(blocking(core, forget).await?));
        }
        C::DeleteFiles { items } => {
            let delete = move |core: &Core| library::delete_files(core, &items);
            return Ok(Reply::LeftAlone(blocking(core, delete).await?));
        }
        C::Locate {
            item,
            position,
            path,
        } => {
            blocking(core, move |core| {
                library::locate(core, &item, position, &path)
            })
            .await?;
        }
        C::CreateTag { name, color } => return Ok(Reply::Tag(tags::create(core, &name, color)?)),
        C::ChangeTag { tag, change } => tags::edit(core, &tag, change)?,
        C::MergeTags { tag, into } => tags::merge(core, &tag, &into)?,
        C::DeleteTag { tag } => tags::delete(core, &tag)?,
        C::ExportLibrary { path } => {
            let items = blocking(core, move |core| export::library(core, &path)).await?;
            return Ok(Reply::Exported { items });
        }
        C::SetLibraryKeeps { days } => {
            library::set_keeps(core, days).await?;
        }
    }
    Ok(Reply::Done)
}

/// For work that may touch thousands of items, or files.
pub(crate) async fn blocking<T: Send + 'static>(
    core: &Arc<Core>,
    work: impl FnOnce(&Core) -> Result<T> + Send + 'static,
) -> Result<T> {
    let core = core.clone();
    let working = tokio::task::spawn_blocking(move || work(&core));
    working.await.expect("work on the library doesn't panic")
}

/// What every part of the engine shares.
pub(crate) struct Core {
    pub options: Options,
    pub store: Store,
    pub vault: Vault,
    /// The folder for this Plop's unfinished transfers in a receive folder that others may share.
    pub partials: String,
    pub traffic: Traffic,
    view: Mutex<View>,
    /// How far the transfers are that something is being done for. It's newer than what's recorded.
    live: Mutex<HashMap<Id, Progress>>,
    session: Mutex<Option<Arc<crate::account::Session>>>,
    /// How often the database failed since it last worked. None while it works.
    database_failures: Mutex<Option<u64>>,
    /// Something that was forgotten left traces that couldn't be cleared yet.
    pub traces: Arc<Notify>,
    /// The server was reached.
    pub connected: Arc<Notify>,
    /// Held by a command that changes who is signed in.
    pub signing: tokio::sync::Mutex<()>,
}

struct View {
    snapshot: Snapshot,
    sender: broadcast::Sender<Event>,
}

impl Core {
    pub fn open(options: Options) -> Result<Arc<Self>> {
        let store = Store::open(&options.data_folder.join(DATABASE), options.free_space)?;
        let receive_folder = store.setting(RECEIVE_FOLDER)?;
        let partials = match store.setting(PARTIALS)? {
            Some(partials) => partials,
            None => {
                let new = hex(&Id::random().0);
                store.set(PARTIALS, &new)?;
                new
            }
        };
        let snapshot = Snapshot {
            account: Account::SignedOut { why: None },
            connection: Connection::Offline,
            devices: vec![],
            invite: None,
            comparison: None,
            transfers: store.recent_transfers()?,
            sending: store.setting(account::SENDING)?.unwrap_or_default(),
            settings: Settings {
                receive_folder: receive_folder.unwrap_or_else(|| options.receive_folder.clone()),
                library_keeps: store.setting(LIBRARY_KEEPS)?,
                limits: store.setting(LIMITS)?.unwrap_or_default(),
                direct: store.setting(DIRECT)?.unwrap_or(true),
            },
            database_problem: None,
        };
        Ok(Arc::new(Self {
            traffic: Traffic::new(snapshot.settings.limits),
            live: Mutex::default(),
            vault: Vault(options.secrets.clone()),
            options,
            store,
            partials,
            view: Mutex::new(View {
                snapshot,
                sender: broadcast::Sender::new(EVENT_BACKLOG),
            }),
            session: Mutex::new(None),
            database_failures: Mutex::new(None),
            traces: Arc::default(),
            connected: Arc::default(),
            signing: tokio::sync::Mutex::new(()),
        }))
    }

    fn view(&self) -> MutexGuard<'_, View> {
        lock(&self.view)
    }

    /// Changes the snapshot and tells the interface, in the same order for everyone.
    pub fn emit(&self, event: Event) {
        let mut view = self.view();
        let news =
            match &event {
                Event::Devices(devices) => view.snapshot.devices != *devices,
                Event::Connection(connection) => view.snapshot.connection != *connection,
                Event::Invite(invite) => view.snapshot.invite != *invite,
                Event::Comparison(comparison) => view.snapshot.comparison != *comparison,
                Event::Sending(sending) => view.snapshot.sending != *sending,
                Event::DatabaseProblem(problem) => view.snapshot.database_problem != *problem,
                // One that was paused or is over only just before doesn't move any more.
                Event::Progress(progress) => view.snapshot.transfers.iter().any(|t| {
                    t.id == progress.transfer && t.stage.is_some_and(|s| s != Stage::Paused)
                }),
                _ => true,
            };
        if news {
            view.snapshot.apply(&event);
            // No receivers is fine: nobody is looking.
            let _ = view.sender.send(event);
        }
    }

    pub fn tell(&self, notice: Notice) {
        self.emit(Event::Notice(notice));
    }

    /// Shows an error that is the database's, which the database can't record itself.
    pub fn heed(self: &Arc<Self>, error: &Error) {
        if !matches!(error, Error::Database(_)) {
            return;
        }
        let mut failures = lock(&self.database_failures);
        self.emit(Event::DatabaseProblem(Some(error.to_string())));
        match &mut *failures {
            Some(failures) => *failures += 1,
            None => {
                *failures = Some(1);
                tokio::spawn(watch_database(Arc::downgrade(self)));
            }
        }
    }

    /// Records what a transfer waits for, or that nothing is in its way.
    pub fn set_trouble(&self, id: &Id, trouble: Option<&Trouble>) -> Result<()> {
        if self.store.set_trouble(id, trouble)? {
            self.show(id)?;
        }
        Ok(())
    }

    /// Shows how far a transfer is, until `end_progress`.
    pub fn show_progress(&self, progress: Progress) {
        let mut live = lock(&self.live);
        if live.get(&progress.transfer) == Some(&progress) {
            return;
        }
        live.insert(progress.transfer, progress.clone());
        // Before the lock is gone, so nothing older is shown later.
        self.emit(Event::Progress(Box::new(progress)));
    }

    /// Shows what's being done for a transfer whose pieces don't move.
    pub fn show_stage(&self, transfer: &Transfer, stage: Stage) {
        let known = lock(&self.live).get(&transfer.id).cloned();
        let mut progress = known.unwrap_or_else(|| transfer.progress());
        (progress.bytes_per_second, progress.seconds_left) = (None, None);
        progress.stage = Some(stage);
        self.show_progress(progress);
    }

    pub fn end_progress(&self, id: &Id) {
        lock(&self.live).remove(id);
    }

    /// Shows a transfer as it's recorded now, with its progress as far as that's newer.
    fn show_recorded(&self, id: &Id) -> Result<Option<StoredTransfer>> {
        // Held from the reading on, so nothing older is shown later.
        let live = lock(&self.live);
        let Some(found) = self.store.transfer(id)? else {
            return Ok(None);
        };
        let mut view = found.view.clone();
        let is_moving = matches!(
            view.state,
            TransferState::Receiving | TransferState::Sending
        );
        if is_moving
            && view.trouble.is_none()
            && !found.paused
            && let Some(progress) = live.get(&view.id)
        {
            view.apply(progress);
        }
        self.emit(Event::Transfer(Box::new(view)));
        Ok(Some(found))
    }

    /// Shows a transfer as it's recorded now, also in the library once it belongs there.
    pub fn show(&self, id: &Id) -> Result<()> {
        let known = |t: &&Transfer| t.id == *id;
        let before = self.view().snapshot.transfers.iter().find(known).cloned();
        let Some(found) = self.show_recorded(id)? else {
            return Ok(());
        };
        if let Some(change) = library::change(before.as_ref(), &found) {
            self.emit(Event::Library(change));
        }
        if !self.store.exists(id)? {
            // The person removed it in between.
            self.emit(library::gone(vec![*id]));
        }
        Ok(())
    }

    /// Puts a new transfer in the place of an unfinished one, as the store does, and shows it there.
    pub fn replace_transfer(&self, old: Id, new: &NewTransfer<'_>, why: Replacing) -> Result<bool> {
        // Neither is shown by anything else in between.
        let _live = lock(&self.live);
        if !self.store.replace_transfer(&old, new, why)? {
            return Ok(false);
        }
        if let Some(new) = self.store.transfer(&new.id)? {
            let new = Box::new(new.view);
            self.emit(Event::Replaced { old, new });
        }
        Ok(true)
    }

    /// Tells that the tags changed, or what has them.
    pub fn show_tags(&self) -> Result<()> {
        let shown: Vec<_> = {
            let view = self.view();
            let shown = view.snapshot.transfers.iter();
            shown.map(|t| (t.id, t.tags.clone())).collect()
        };
        for (id, tags) in shown {
            if let Some(found) = self.store.transfer(&id)?
                && found.view.tags != tags
            {
                self.show_recorded(&id)?;
            }
        }
        self.emit(Event::Tags);
        Ok(())
    }

    pub fn is_online(&self) -> bool {
        self.view().snapshot.connection == Connection::Online
    }

    /// What the server last said it allows this account and can do for it.
    pub fn sending(&self) -> Sending {
        self.view().snapshot.sending.clone()
    }

    fn change_settings(&self, change: impl FnOnce(&mut Settings)) {
        let mut settings = self.view().snapshot.settings.clone();
        change(&mut settings);
        self.emit(Event::Settings(settings));
    }

    pub fn settings(&self) -> Settings {
        self.view().snapshot.settings.clone()
    }

    pub fn library_keeps(&self) -> Option<u32> {
        self.view().snapshot.settings.library_keeps
    }

    pub fn set_library_keeps(&self, days: Option<u32>) -> Result<()> {
        self.store.set(LIBRARY_KEEPS, &days)?;
        self.change_settings(|settings| settings.library_keeps = days);
        Ok(())
    }

    fn set_limits(&self, limits: Limits) -> Result<()> {
        let wanted = limits.up.into_iter().chain(limits.down);
        if wanted.min().is_some_and(|limit| limit < LOWEST_LIMIT) {
            return Err(Error::refused(format!(
                "A limit has to be at least {} KB per second.",
                LOWEST_LIMIT >> 10
            )));
        }
        self.store.set(LIMITS, &limits)?;
        self.traffic.set_limits(limits);
        self.change_settings(|settings| settings.limits = limits);
        self.direct_may_have_changed();
        Ok(())
    }

    fn set_direct(&self, on: bool) -> Result<()> {
        self.store.set(DIRECT, &on)?;
        self.change_settings(|settings| settings.direct = on);
        self.direct_may_have_changed();
        Ok(())
    }

    /// Whoever has a direct connection looks again whether it's still wanted.
    fn direct_may_have_changed(&self) {
        if let Ok(session) = self.session() {
            session.transfers.hint_all();
            session.work.account();
        }
    }

    pub fn receive_folder(&self) -> PathBuf {
        self.view().snapshot.settings.receive_folder.clone()
    }

    /// Refuses a path the person chose if it's in the folder of Plop's own data.
    pub fn check_isnt_own(&self, path: &Path) -> Result<()> {
        // Where it really is, since links and other cases lead there too.
        let own = fs::canonicalize(&self.options.data_folder)
            .map_err(Error::disk(&self.options.data_folder))?;
        let mut nearest = path.ancestors().filter_map(|at| fs::canonicalize(at).ok());
        match nearest.next().is_some_and(|there| there.starts_with(&own)) {
            true => Err(Error::refused(
                "That folder holds Plop's own data. Choose another one.",
            )),
            false => Ok(()),
        }
    }

    fn set_receive_folder(&self, folder: PathBuf) -> Result<()> {
        if !folder.is_absolute() {
            return Err(Error::refused(
                "The folder must be a full path, like C:\\Users\\You\\Documents\\Plop.",
            ));
        }
        self.check_isnt_own(&folder)?;
        if folder.to_str().is_none() {
            return Err(Error::refused(
                "That folder's name can't be written as text.",
            ));
        }
        self.store.set(RECEIVE_FOLDER, &folder)?;
        self.change_settings(|settings| settings.receive_folder = folder);
        if let Ok(session) = self.session() {
            session.transfers.hint_all();
        }
        Ok(())
    }

    pub fn session(&self) -> Result<Arc<crate::account::Session>> {
        lock(&self.session).clone().ok_or(Error::SignedOut)
    }

    pub fn set_session(&self, session: Arc<crate::account::Session>) {
        *lock(&self.session) = Some(session);
    }

    /// Stops everything that uses the sign-in, and waits until it's gone, so nothing is written for
    /// an account that's then forgotten. Transfers stay recorded and can go on later.
    pub async fn end_session(&self) {
        let session = lock(&self.session).take();
        for task in session.map(|session| session.stop()).unwrap_or_default() {
            // It was stopped, so how it ended says nothing.
            let _ = task.await;
        }
    }
}

/// Clears the database's problem once it can be written and nothing failed for a while.
async fn watch_database(core: Weak<Core>) {
    let failures = || Some(*lock(&core.upgrade()?.database_failures));
    let Some(longest_retry) = core.upgrade().map(|c| c.options.timing.longest_retry) else {
        return;
    };
    while let Some(before) = failures() {
        // By then, whatever failed was tried again.
        tokio::time::sleep(longest_retry * 2).await;
        let Some(core) = core.upgrade() else { return };
        let mut failures = lock(&core.database_failures);
        if *failures == before && core.store.set(DATABASE_WORKED, &now()).is_ok() {
            *failures = None;
            core.emit(Event::DatabaseProblem(None));
            return;
        }
    }
}

/// Locks a mutex even if a panic left it locked: every value guarded this way is whole between
/// statements.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits that double, with up to half as much again added at random.
pub(crate) struct Backoff {
    first: Duration,
    longest: Duration,
    next: Duration,
}

impl Backoff {
    pub fn new(timing: &Timing) -> Self {
        Self {
            first: timing.first_retry,
            longest: timing.longest_retry,
            next: timing.first_retry,
        }
    }

    pub fn reset(&mut self) {
        self.next = self.first;
    }

    pub fn next(&mut self) -> Duration {
        let wait = self.next;
        self.next = (wait * 2).min(self.longest);
        let random = u16::from_be_bytes(plop_protocol::random());
        wait + wait.mul_f64(f64::from(random) / f64::from(u16::MAX) / 2.0)
    }
}

#[cfg(test)]
mod tests {
    use plop_protocol::{Fixed, Manifest};

    use super::*;
    use crate::secrets::MemorySecrets;

    #[test]
    fn nothing_older_is_shown_than_what_was_recorded_last() {
        let name = hex(&Id::random().0);
        let folder = std::env::temp_dir().join(format!("plop-test-shown-{name}"));
        let secrets = Arc::new(MemorySecrets::default());
        let core = Core::open(Options::new(folder.clone(), folder.clone(), secrets, "0")).unwrap();
        let manifest = Manifest {
            v: 1,
            created_at: 1,
            text: Some("hello".into()),
            tags: vec![],
            chunk_size: 4 << 20,
            files: vec![],
        };
        let id = Id::random();
        let new = NewTransfer {
            id,
            account: Id::random(),
            peer: Id::random(),
            peer_name: "Phone",
            key_no: 1,
            manifest: &manifest,
            manifest_hash: Fixed([0; 32]),
            outgoing: None,
        };
        core.store.add_transfer(&new).unwrap();
        std::thread::scope(|scope| {
            let live = lock(&core.live);
            let showing = scope.spawn(|| core.show(&id).unwrap());
            // Long enough for it to have read the old state, if it did that too early.
            std::thread::sleep(Duration::from_millis(100));
            assert!(core.store.pause(&id).unwrap());
            drop(live);
            showing.join().unwrap();
        });
        let stage = core.view().snapshot.transfers[0].stage;
        assert_eq!(stage, Some(Stage::Paused));
        drop(core);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn waits_double_up_to_a_minute_with_some_chance() {
        let mut backoff = Backoff::new(&Timing::default());
        for want in [1, 2, 4, 8, 16, 32, 60, 60] {
            let wait = backoff.next().as_secs_f64();
            assert!((want as f64..=want as f64 * 1.5).contains(&wait), "{wait}");
        }
        backoff.reset();
        assert!(backoff.next() <= Duration::from_millis(1500));
    }
}
