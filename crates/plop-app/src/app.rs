//! Plop while it runs: follows the engine, and looks after the tray icon, notifications, the
//! window and updates.

use std::collections::{HashSet, VecDeque};
#[cfg(test)]
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedReceiver;
use futures::future::{self, Either};
use futures::lock::Mutex;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Context, Entity, EventEmitter,
    GraphicalEnvironment, PathPromptOptions, Render, TitlebarOptions, Window, WindowBounds,
    WindowOptions, WindowingRequest, point, px, size,
};
use gpui_component::Root;
use jiff::Timestamp;
use plop_core::{
    Account, Command, Connection, Direction, Event, Id, LibraryChange, Notice, Problem,
    ProblemKind, Reply, Snapshot, Tag, Transfer,
};
use plop_os::hotkey::Hotkey;
use plop_os::startup::Startup;
use plop_os::toast::Toast;
use plop_os::tray::Tray;

use crate::alarms::{self, Alarms};
use crate::drafts::{Drafts, Place};
use crate::engine::{self, Answer, Engine, Events, Started};
use crate::notices::{self, Arrivals, Click};
use crate::outbox::Outbox;
use crate::preferences::{OnClose, Placement, Preferences, folder_problem};
use crate::present::{self, Part, Stage, Standing, Tone};
use crate::profile::Profile;
use crate::quick::{Recording, Shortcut};
use crate::removal::Removal;
use crate::removing::Chosen;
use crate::things::page_of;
use crate::ui::Shell;
use crate::updates::{self, Schedule, Update};
use crate::{health, text, theme, tray};

/// Waits for more arrivals before showing a notification.
const GATHER: Duration = Duration::from_millis(400);
const LOOK_AROUND: Duration = Duration::from_secs(60);
/// A second click this soon is part of the first.
pub const DOUBLE_CLICK: Duration = Duration::from_secs(1);

/// Something from outside GPUI: the tray, a notification, or another start of Plop.
pub enum Ask {
    Tray(String),
    Click(Click),
    /// Quick Send's shortcut was pressed.
    Shortcut,
    /// A line from another process, and where the answer goes.
    Line(String, mpsc::Sender<String>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Received,
    Send,
    Sent,
    Tags,
    Devices,
    Settings,
}

/// What the pages with the library read again for.
pub enum News {
    /// The engine started, or another account is signed in.
    Everything,
    Library(LibraryChange),
    /// Something on its way goes on as another transfer, in the same place.
    Replaced {
        old: Id,
        new: Id,
    },
    /// `Plop::tags` are new.
    Tags,
}

impl EventEmitter<News> for Plop {}

/// What Received or Sent shows, as far as notifications have to know.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InSight {
    /// The top of the whole list, where everything new appears.
    Newest,
    /// One thing by itself.
    Thing(Id),
    /// Some other part, or only what fits a search.
    #[default]
    Other,
}

/// A question in front of everything else.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    /// Quitting would interrupt a transfer.
    Quit,
    /// So would installing an update.
    Install,
    SignOut,
    ChangePassword,
    /// Which other device gets something nobody received yet.
    Redirect {
        transfer: Id,
        to: Option<Id>,
    },
    /// Another name for a device.
    Rename(Id),
    Remove(Removal),
    /// Takes things off the list. What was saved of them stays.
    Forget(Chosen),
    /// Moves what was saved of them to the Recycle Bin too.
    Delete(Chosen),
    /// Forgets what's older than so many days, from now on.
    Keeps(u32),
    NewTag,
    RenameTag(Id),
    MergeTag {
        tag: Id,
        into: Id,
    },
    DeleteTag(Id),
}

pub struct Plop {
    pub profile: Rc<Profile>,
    pub preferences: Preferences,
    /// None until the engine told everything once.
    pub snapshot: Option<Snapshot>,
    /// Why the engine couldn't start.
    pub broken: Option<String>,
    pub update: Update,
    pub startup: Startup,
    pub page: Page,
    /// Something to tell on the page that's open.
    pub message: Option<(Tone, String)>,
    /// What was copied a moment ago.
    pub copied: Option<(Id, Part)>,
    /// All of the account's.
    pub tags: Vec<Tag>,
    /// What a click on a notification leads to, until its page shows it.
    pub wanted: Option<(Direction, Id)>,
    /// On the page that's open, if it's Received or Sent.
    pub in_sight: InSight,
    pub asking: Option<Asking>,
    /// Asked once the open question is closed.
    more_questions: VecDeque<Asking>,
    pub(crate) engine: Option<Rc<dyn Engine>>,
    /// The engine is being started, away from the window's thread.
    pub is_starting: bool,
    /// False once Plop let go of the engine, even while it's still being started.
    wants_engine: bool,
    arrivals: Arrivals,
    /// Transfers that ended without arriving and weren't told yet.
    lost: Vec<Transfer>,
    gathering: bool,
    alarms: Alarms,
    /// Clicks on notifications that came before the engine was ready.
    clicks: Vec<Click>,
    /// What's written but not sent.
    pub outbox: Outbox,
    /// Transfers that are being sent again.
    sending_again: HashSet<Id>,
    tray: Option<Tray>,
    window: Option<AnyWindowHandle>,
    opening: bool,
    /// Quick Send's window.
    pub(crate) quick: Option<AnyWindowHandle>,
    pub(crate) opening_quick: bool,
    /// Held while Plop takes the graphics card or lets go of it.
    pub(crate) attach: Rc<Mutex<()>>,
    pub(crate) hotkey: Option<Hotkey>,
    pub shortcut: Shortcut,
    pub recording: Option<Recording>,
    /// Windows of a demo stay behind what the person is doing.
    pub quiet: bool,
    pub is_demo: bool,
    #[cfg(test)]
    pub(crate) shown: Vec<Toast>,
    /// How often the window was asked for.
    #[cfg(test)]
    opened: usize,
    started: Instant,
    update_checks: Schedule,
    /// How often a code for a phone that ran out is still replaced without asking.
    invites_left: u8,
}

/// Codes shown by themselves after the one asked for: an hour in all.
const MORE_INVITES: u8 = 5;

impl Plop {
    pub fn start(profile: Rc<Profile>, asks: UnboundedReceiver<Ask>, cx: &mut App) -> Entity<Self> {
        let preferences = Preferences::load(&profile.settings);
        let outbox = Outbox::new(Drafts::load(&profile.data));
        let started = Instant::now();
        let plop = cx.new(|_| Self {
            startup: profile.startup.state(),
            profile,
            preferences,
            snapshot: None,
            broken: None,
            update: Update::NotCheckedYet,
            page: Page::default(),
            message: None,
            copied: None,
            tags: Vec::new(),
            wanted: None,
            in_sight: InSight::default(),
            asking: None,
            more_questions: VecDeque::new(),
            engine: None,
            is_starting: false,
            wants_engine: false,
            arrivals: Arrivals::default(),
            lost: Vec::new(),
            gathering: false,
            alarms: Alarms::default(),
            clicks: Vec::new(),
            outbox,
            sending_again: HashSet::new(),
            tray: None,
            window: None,
            opening: false,
            quick: None,
            opening_quick: false,
            attach: Rc::default(),
            hotkey: None,
            shortcut: Shortcut::default(),
            recording: None,
            quiet: false,
            is_demo: false,
            #[cfg(test)]
            shown: Vec::new(),
            #[cfg(test)]
            opened: 0,
            started,
            update_checks: Schedule::new(started),
            invites_left: 0,
        });

        cx.on_window_closed({
            let plop = plop.clone();
            move |cx, _| {
                let open = cx.windows();
                plop.update(cx, |this, cx| this.window_closed(&open, cx));
            }
        })
        .detach();
        cx.on_app_quit({
            let plop = plop.clone();
            move |cx| {
                plop.update(cx, |this, _| this.let_go());
                tracing::info!("Plop ends");
                async {}
            }
        })
        .detach();
        plop.update(cx, |_, cx| {
            cx.spawn(async move |this, cx| {
                let mut asks = asks;
                while let Some(ask) = asks.next().await {
                    if this.update(cx, |this, cx| this.answer(ask, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        });
        plop
    }

    /// Whether it may use what it shares with other programs, such as notifications. A demo and
    /// tests mustn't.
    pub(crate) fn is_real(&self) -> bool {
        !self.is_demo && !cfg!(test)
    }

    // The engine

    pub fn start_engine(&mut self, cx: &mut Context<Self>) {
        let start = engine::starter(&self.profile);
        self.start_engine_with(start, cx);
    }

    fn start_engine_with(
        &mut self,
        start: impl FnOnce() -> Started + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.wants_engine = true;
        // Two would open the same database.
        if self.is_starting {
            return;
        }
        self.is_starting = true;
        let starting = cx.background_executor().spawn(async move { start() });
        cx.spawn(async move |this, cx| {
            let started = starting.await;
            let _ = this.update(cx, |this, cx| {
                this.is_starting = false;
                if this.wants_engine {
                    this.engine_started(started, cx);
                }
            });
        })
        .detach();
        self.refresh_tray();
        cx.notify();
    }

    fn engine_started(&mut self, started: Started, cx: &mut Context<Self>) {
        match started {
            Ok((engine, events)) => {
                self.broken = None;
                let engine: Rc<dyn Engine + Send> = engine.into();
                self.use_engine(engine, events, cx);
            }
            Err(problem) => {
                let words = Some(present::problem_words(&problem));
                // It's tried again every minute, which would fill the log.
                if self.broken != words {
                    tracing::error!(why = ?problem.kind, "the engine couldn't start");
                }
                self.broken = words;
                // Done much later, what was clicked would only surprise.
                if !std::mem::take(&mut self.clicks).is_empty() {
                    self.open(None, cx);
                }
            }
        }
        self.look_for_alarms(cx);
        self.refresh_tray();
        cx.notify();
    }

    pub fn use_engine(
        &mut self,
        engine: Rc<dyn Engine>,
        mut events: Events,
        cx: &mut Context<Self>,
    ) {
        self.engine = Some(engine);
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if this.update(cx, |this, cx| this.follow(event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Hands a command to the engine. It's carried out even if the answer is dropped.
    pub fn run(&self, command: Command) -> Answer {
        match &self.engine {
            Some(engine) => engine.run(command),
            None => {
                let why = self.no_engine();
                async { Err(why) }.boxed()
            }
        }
    }

    pub fn no_engine(&self) -> Problem {
        match self.is_starting {
            true => engine::getting_ready(),
            false => engine::closing(),
        }
    }

    /// Runs a command whose failure is told on the open page.
    pub fn run_and_tell(&mut self, command: Command, cx: &mut Context<Self>) {
        self.message = None;
        if matches!(command, Command::Invite) {
            self.invites_left = MORE_INVITES;
        }
        let answer = self.run(command);
        cx.spawn(async move |this, cx| {
            if let Err(problem) = answer.await {
                let _ = this.update(cx, |this, cx| {
                    this.tell(Tone::Bad, present::problem_words(&problem), cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Sends a transfer again, once for a double-click.
    pub fn send_again(&mut self, transfer: Id, cx: &mut Context<Self>) {
        if !self.sending_again.insert(transfer) {
            return;
        }
        self.message = None;
        let answer = self.run(Command::SendAgain { transfer });
        let pause = cx.background_executor().timer(DOUBLE_CLICK);
        cx.spawn(async move |this, cx| {
            if let Err(problem) = answer.await {
                let _ = this.update(cx, |this, cx| {
                    this.tell(Tone::Bad, present::problem_words(&problem), cx);
                });
            }
            pause.await;
            let _ = this.update(cx, |this, _| this.sending_again.remove(&transfer));
        })
        .detach();
        cx.notify();
    }

    /// Asks which other device gets it, and suggests the only one there is.
    pub fn ask_to_redirect(&mut self, transfer: Id, cx: &mut Context<Self>) {
        let Some((sent, snapshot)) = self.on_way(&transfer) else {
            return;
        };
        let others: Vec<_> = present::other_devices(sent, snapshot).collect();
        let to = match others[..] {
            [only] => Some(only.id),
            _ => sent.redirect_to,
        };
        self.message = None;
        self.ask(Some(Asking::Redirect { transfer, to }), cx);
    }

    /// Something that isn't over, and everything else that's known.
    pub fn on_way(&self, transfer: &Id) -> Option<(&Transfer, &Snapshot)> {
        let snapshot = self.snapshot.as_ref()?;
        let mut transfers = snapshot.transfers.iter();
        let found = transfers.find(|t| t.id == *transfer && !t.state.is_finished());
        found.map(|transfer| (transfer, snapshot))
    }

    /// Sends something to another device instead, and tells where it goes now.
    pub fn redirect(&mut self, transfer: Id, to: Id, cx: &mut Context<Self>) {
        let Some((sent, snapshot)) = self.on_way(&transfer) else {
            self.ask(None, cx);
            return self.tell(Tone::Calm, "It isn't on its way any more.", cx);
        };
        let first = present::peer_name(sent);
        let name = present::short_device_name(snapshot, &to);
        if sent.redirect_to.unwrap_or(sent.peer) == to {
            self.ask(None, cx);
            return self.tell(Tone::Calm, format!("It goes to {name} already."), cx);
        }
        let (is_paused, is_first) = (present::is_paused(sent), sent.peer == to);
        let has_to_wait =
            snapshot.sending.needs_online && snapshot.connection != Connection::Online;
        let work = move |plop: &Self, _: &App| {
            let answer = plop.run(Command::Redirect { transfer, to });
            async move {
                match answer.await {
                    Ok(Reply::Sending(_)) if is_paused => {
                        Ok((Tone::Calm, format!("It goes to {name} once you resume it.")))
                    }
                    Ok(Reply::Sending(_)) => Ok((Tone::Good, format!("It goes to {name} now."))),
                    Ok(_) if is_first => Ok((Tone::Good, format!("It goes to {name} after all."))),
                    Err(problem) if problem.kind == ProblemKind::Refused && has_to_wait => {
                        let words = format!(
                            "It still goes to {first}. Your server doesn't keep anything, so sending it to {name} has to wait until this PC is connected."
                        );
                        Ok((Tone::Warning, words))
                    }
                    Ok(_) => {
                        let words = format!("It goes to {name} once this PC is connected again.");
                        Ok((Tone::Calm, words))
                    }
                    Err(problem) if problem.kind == ProblemKind::Delivered => {
                        let words =
                            format!("{first} received it already, so it didn't go to {name}.");
                        Ok((Tone::Calm, words))
                    }
                    Err(problem) => Err(problem),
                }
            }
        };
        self.go_ahead("Sending it to the other device…", work, cx);
    }

    /// Does what helps against the connection that's missing.
    pub fn reconnect(&mut self, cx: &mut Context<Self>) {
        let too_old = |s: &Snapshot| s.connection == Connection::TooOld;
        if !self.snapshot.as_ref().is_some_and(too_old) {
            self.run_and_tell(Command::Connect, cx);
            return;
        }
        self.go_to(Page::Settings, cx);
        match self.update {
            Update::Ready(_) => self.ask_to_install(cx),
            _ => self.check_for_update(cx),
        }
    }

    /// Shows a new code when one ran out, so a phone never scans an old one.
    fn renew_invite(&mut self, cx: &mut Context<Self>) {
        let is_shown = self.window.is_some() || self.is_demo;
        if is_shown && let Some(left) = self.invites_left.checked_sub(1) {
            self.run_and_tell(Command::Invite, cx);
            self.invites_left = left;
        }
    }

    fn follow(&mut self, event: Event, cx: &mut Context<Self>) {
        let invite = self.snapshot.as_ref().and_then(|s| s.invite.as_ref());
        let ran_out = matches!(event, Event::Invite(None))
            && invite.is_some_and(|i| i.expires_at <= Timestamp::now().as_second());
        match &mut self.snapshot {
            Some(snapshot) => {
                let before = snapshot.devices.clone();
                snapshot.apply(&event);
                for device in notices::no_longer_waiting(&before, &snapshot.devices) {
                    let tag = notices::tag(&device);
                    if !self.is_demo && !cfg!(test) {
                        self.profile.sender.withdraw(notices::WAITING, &tag);
                    }
                }
            }
            None => {
                if let Event::Everything(snapshot) = &event {
                    self.snapshot = Some((**snapshot).clone());
                    if self.is_real() && !snapshot.devices.iter().any(|device| device.waiting) {
                        // Left from before Plop was closed.
                        self.profile.sender.withdraw_group(notices::WAITING);
                    }
                    for click in std::mem::take(&mut self.clicks) {
                        self.click(click, cx);
                    }
                }
            }
        }
        if !matches!(event, Event::Progress { .. } | Event::Notice(_)) {
            self.look_after_drafts(cx);
        }
        if self.quick.is_some() && self.stage() != Stage::Main {
            self.close_quick_send(cx);
        }
        let is_in_sight = match &event {
            Event::Progress(progress) => self.shows_progress_of(&progress.transfer),
            _ => true,
        };
        match event {
            Event::Everything(_) => {
                self.forget_removed_destination();
                self.spread(News::Everything, cx);
            }
            Event::Library(change) => self.spread(News::Library(change), cx),
            Event::Replaced { old, new } => {
                let new = new.id;
                if let Some(Asking::Redirect { transfer, .. }) = &mut self.asking
                    && *transfer == old
                {
                    *transfer = new;
                }
                cx.emit(News::Replaced { old, new });
            }
            Event::Tags => self.spread(News::Tags, cx),
            Event::Devices(_) => self.forget_removed_destination(),
            Event::Notice(notice) => self.notice(&notice, cx),
            Event::Invite(None) if ran_out => self.renew_invite(cx),
            Event::Connection(Connection::TooOld) if !matches!(self.update, Update::Ready(_)) => {
                self.check_for_update(cx);
            }
            _ => {}
        }
        self.remember_server(cx);
        self.look_for_alarms(cx);
        self.refresh_tray();
        // Numbers that move twice a second would draw a page again that doesn't show them.
        if is_in_sight {
            cx.notify();
        }
    }

    /// Nothing is sent to a device that was removed after it was chosen.
    fn forget_removed_destination(&mut self) {
        if let Some(Asking::Redirect { transfer, to }) = &self.asking
            && let Some((sent, snapshot)) = self.on_way(transfer)
            && !present::other_devices(sent, snapshot).any(|device| Some(device.id) == *to)
        {
            let transfer = *transfer;
            self.asking = Some(Asking::Redirect { transfer, to: None });
        }
    }

    fn shows_progress_of(&self, transfer: &Id) -> bool {
        let mut transfers = self.snapshot.iter().flat_map(|s| &s.transfers);
        let found = transfers.find(|t| t.id == *transfer);
        self.window.is_some() && found.is_some_and(|t| page_of(t.direction) == self.page)
    }

    /// Signing in again starts with the server used before.
    fn remember_server(&mut self, cx: &mut Context<Self>) {
        if let Some(Account::Ready(signed_in)) = self.snapshot.as_ref().map(|s| &s.account)
            && self.preferences.server.as_ref() != Some(&signed_in.server)
        {
            let server = signed_in.server.clone();
            self.change(cx, |p| p.server = Some(server));
        }
    }

    pub fn server(&self) -> String {
        let used_before = self.preferences.server.as_ref();
        used_before.unwrap_or(&self.profile.server).clone()
    }

    pub fn stage(&self) -> Stage {
        present::stage(
            self.snapshot.as_ref(),
            self.broken.is_some(),
            self.preferences.set_up,
        )
    }

    fn is_transferring(&self) -> bool {
        self.snapshot.as_ref().is_some_and(present::is_transferring)
    }

    #[cfg(debug_assertions)]
    pub fn show_scene(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        if let Some(engine) = &self.engine {
            engine.show(snapshot.clone());
        }
        self.snapshot = Some(snapshot);
        self.spread(News::Everything, cx);
        self.refresh_tray();
        cx.notify();
    }

    // Notifications

    fn notice(&mut self, notice: &Notice, cx: &mut Context<Self>) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        match notice {
            Notice::Received { transfer } => {
                if let Some(transfer) = snapshot.transfers.iter().find(|t| t.id == *transfer) {
                    let transfer = transfer.clone();
                    self.arrived(transfer, cx);
                }
                return;
            }
            Notice::Failed { transfer } => {
                let lost = snapshot.transfers.iter().find(|t| t.id == *transfer);
                if let Some(transfer) = lost.filter(|t| alarms::is_lost(t)) {
                    self.lost.push(transfer.clone());
                    self.gather(cx);
                }
                return;
            }
            Notice::Paired { name, .. } => {
                self.message = Some((Tone::Good, format!("{} was added.", text::plain(name))));
            }
            Notice::ComparisonEnded { device, why } => {
                let name = present::device_name(snapshot, device);
                self.message = Some((Tone::Bad, present::comparison_end_words(*why, &name)));
            }
            Notice::TagNotRenamed { tag, existing, .. } => {
                let (tag, into) = (*tag, *existing);
                self.ask_in_turn(Asking::MergeTag { tag, into }, cx);
            }
            Notice::TagsFull { name } => {
                let name = text::shorten(&text::plain(name), present::SHORT_NAME);
                let words = format!(
                    "Your account has no room for another tag, so only this PC knows “{name}” for now. Delete a tag you don't need."
                );
                self.message = Some((Tone::Warning, words));
            }
            _ => {}
        }
        if let Some(toast) = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| notices::announce(notice, snapshot))
            && !(self.is_looking_at(Page::Devices, cx)
                && matches!(notice, Notice::DeviceWaiting { .. }))
        {
            self.show(toast);
        }
    }

    fn arrived(&mut self, transfer: Transfer, cx: &mut Context<Self>) {
        self.arrivals.add(transfer, Instant::now());
        self.gather(cx);
    }

    /// Waits a moment for more to tell, then tells it all at once.
    fn gather(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.gathering, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GATHER).await;
            let _ = this.update(cx, |this, cx| {
                this.gathering = false;
                let lost = std::mem::take(&mut this.lost);
                let lost_ids = |direction| {
                    let lost = lost.iter().filter(|t| t.direction == direction);
                    lost.map(|t| t.id).collect::<Vec<_>>()
                };
                let (from, to) = (Direction::Incoming, Direction::Outgoing);
                let toasts = [
                    (from, this.arrivals.ids(), this.arrivals.toast()),
                    (from, lost_ids(from), notices::lost(from, &lost)),
                    (to, lost_ids(to), notices::lost(to, &lost)),
                ];
                for (direction, things, toast) in toasts {
                    let is_seen = this.is_looking_at_things(direction, &things, cx);
                    if let Some(toast) = toast.filter(|_| !is_seen) {
                        this.show(toast);
                    }
                }
            });
        })
        .detach();
    }

    /// Tells the problems that are new, unless the window is there to show them.
    fn look_for_alarms(&mut self, cx: &mut Context<Self>) {
        let (new, over) = self.alarms.follow(
            self.snapshot.as_ref(),
            self.broken.as_deref(),
            self.preferences.set_up,
            Instant::now(),
        );
        for kind in over {
            self.withdraw(notices::alarm_place(kind));
        }
        let is_seen = self.opening || (self.window.is_some() && cx.active_window() == self.window);
        for alarm in new {
            tracing::warn!(
                alarm = alarm.kind.tag(),
                "nothing arrives until this is solved"
            );
            if !is_seen {
                self.show(notices::alarm(&alarm));
            }
        }
    }

    /// Whether the person has the page in front of them, where a notification would only repeat it.
    fn is_looking_at(&self, page: Page, cx: &App) -> bool {
        self.stage() == Stage::Main
            && self.page == page
            && self.window.is_some()
            && cx.active_window() == self.window
    }

    /// The same for something in the library, which the page may not show although it's open.
    fn is_looking_at_things(&self, direction: Direction, things: &[Id], cx: &App) -> bool {
        self.is_looking_at(page_of(direction), cx)
            && match self.in_sight {
                InSight::Newest => true,
                InSight::Thing(shown) => things == [shown],
                InSight::Other => false,
            }
    }

    pub(crate) fn show(&mut self, mut toast: Toast) {
        if !self.preferences.notifications || self.is_demo {
            return;
        }
        #[cfg(test)]
        self.shown.push(toast.clone());
        if !self.is_real() {
            return;
        }
        toast.silent = self.profile.is_dev;
        if let Err(e) = self.profile.sender.show(&toast) {
            tracing::warn!(err = %e, "Windows didn't show a notification");
        }
    }

    pub(crate) fn withdraw(&self, (group, tag): (&str, &str)) {
        if self.is_real() {
            self.profile.sender.withdraw(group, tag);
        }
    }

    fn click(&mut self, click: Click, cx: &mut Context<Self>) {
        // These only open the window, which also says it when the engine can't start.
        match click {
            Click::Received => return self.open(Some(Page::Received), cx),
            Click::Sent => return self.open(Some(Page::Sent), cx),
            Click::Send => return self.open(Some(Page::Send), cx),
            Click::Devices => return self.open(Some(Page::Devices), cx),
            Click::Settings => return self.open(Some(Page::Settings), cx),
            _ if self.broken.is_some() => return self.open(None, cx),
            _ => {}
        }
        if self.snapshot.is_none() {
            self.clicks.push(click);
            return;
        }
        match click {
            Click::Received | Click::Sent | Click::Send | Click::Devices | Click::Settings => {}
            Click::Show(direction, id) => self.show_thing(id, direction, cx),
            Click::QuickSend => self.open_quick_send(cx),
            Click::OpenReceiveFolder => self.open_receive_folder(cx),
            // The person may have removed it since. Then the list is the best there is.
            Click::Copy(id, part) => self.with_whole(id, cx, move |this, whole, cx| match whole {
                Some(transfer) => this.copy(&transfer, part, cx),
                None => this.open(Some(Page::Received), cx),
            }),
            Click::OpenLink(id) => self.with_whole(id, cx, move |this, whole, cx| {
                match whole.and_then(|transfer| notices::link(&transfer)) {
                    Some(link) => {
                        this.mark_read(vec![id]);
                        cx.open_url(&link);
                    }
                    None => this.open(Some(Page::Received), cx),
                }
            }),
            Click::OpenFolder(id) => self.with_whole(id, cx, |this, whole, cx| match whole {
                Some(transfer) => this.open_folder_of(&transfer, cx),
                None => this.open_receive_folder(cx),
            }),
        }
    }

    // What the person decides

    /// Asks where received files should go.
    pub fn choose_receive_folder(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut folders))) = chosen.await else {
                return;
            };
            let Some(folder) = folders.pop() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match folder_problem(&folder, &this.profile.own_folders()) {
                    Some(problem) => this.tell(Tone::Bad, problem, cx),
                    None => this.run_and_tell(Command::SetReceiveFolder { folder }, cx),
                }
            });
        })
        .detach();
    }

    /// Closes the question, does what it was about, and tells what came of it, however long it
    /// takes and whatever is open by then. `meanwhile` is told if it isn't done at once.
    pub fn go_ahead<F>(
        &mut self,
        meanwhile: &'static str,
        start: impl FnOnce(&Self, &App) -> F,
        cx: &mut Context<Self>,
    ) where
        F: Future<Output = Result<(Tone, String), Problem>> + 'static,
    {
        const A_MOMENT: Duration = Duration::from_millis(400);
        self.message = None;
        let work = start(self, cx).boxed_local();
        let moment = cx.background_executor().timer(A_MOMENT);
        cx.spawn(async move |this, cx| {
            let done = match future::select(work, moment).await {
                Either::Left((done, _)) => done,
                Either::Right((_, work)) => {
                    let _ = this.update(cx, |this, cx| this.tell(Tone::Calm, meanwhile, cx));
                    work.await
                }
            };
            let (tone, words) =
                done.unwrap_or_else(|problem| (Tone::Bad, present::problem_words(&problem)));
            let _ = this.update(cx, |this, cx| this.tell(tone, words, cx));
        })
        .detach();
        self.ask(None, cx);
    }

    pub fn tell(&mut self, tone: Tone, words: impl Into<String>, cx: &mut Context<Self>) {
        self.message = Some((tone, words.into()));
        cx.notify();
    }

    /// Asks something, or closes the question that's open. Only a question's own answer may lead
    /// from it to another.
    pub fn ask(&mut self, asking: Option<Asking>, cx: &mut Context<Self>) {
        self.asking = asking;
        if self.asking.is_none() && !self.more_questions.is_empty() {
            // A second click would land on the next question's buttons.
            let pause = cx.background_executor().timer(DOUBLE_CLICK);
            cx.spawn(async move |this, cx| {
                pause.await;
                let _ = this.update(cx, Self::ask_next);
            })
            .detach();
        }
        cx.notify();
    }

    /// Asks something once no other question is open.
    pub fn ask_in_turn(&mut self, asking: Asking, cx: &mut Context<Self>) {
        let is_open = self.asking.as_ref() == Some(&asking);
        if self.asking.is_none() && self.more_questions.is_empty() {
            self.ask(Some(asking), cx);
        } else if !is_open && !self.more_questions.contains(&asking) {
            self.more_questions.push_back(asking);
            cx.notify();
        }
    }

    /// What a person asked for that waits behind the open question.
    pub fn asks_next(&self) -> Option<&'static str> {
        let waits = |asking| self.more_questions.contains(&asking);
        if waits(Asking::Quit) {
            Some("After this, Plop asks about quitting.")
        } else if waits(Asking::Install) {
            Some("After this, Plop asks about the update.")
        } else {
            None
        }
    }

    fn ask_next(&mut self, cx: &mut Context<Self>) {
        while self.asking.is_none()
            && let Some(next) = self.more_questions.pop_front()
        {
            match next {
                // Whatever was on its way may have arrived by now.
                Asking::Quit if !self.is_transferring() => return self.quit(cx),
                Asking::Install if !self.is_transferring() => self.install_update(cx),
                Asking::MergeTag { tag, into }
                    if self.tag(&tag).is_none() || self.tag(&into).is_none() => {}
                next => self.ask(Some(next), cx),
            }
        }
    }

    /// Asks about removing a device, once the engine said what else it would take along.
    pub fn ask_to_remove(&mut self, device: Id, cx: &mut Context<Self>) {
        self.message = None;
        let plan = self.run(Command::PlanRevoke { device });
        cx.spawn(async move |this, cx| {
            let plan = plan.await;
            let _ = this.update(cx, |this, cx| match plan {
                Ok(Reply::WouldLose(lost)) => {
                    if let Some(Asking::Remove(open)) = &mut this.asking
                        && open.device == device
                    {
                        open.renew(lost);
                        return cx.notify();
                    }
                    let devices = this.snapshot.iter().flat_map(|s| &s.devices);
                    let mut kind = devices.filter(|d| d.id == device).map(|d| d.kind.as_str());
                    let kind = kind.next_back().unwrap_or_default();
                    let removal = Removal::new(device, kind, lost);
                    this.ask_in_turn(Asking::Remove(removal), cx);
                }
                Ok(_) => {}
                Err(problem) => this.tell(Tone::Bad, present::problem_words(&problem), cx),
            });
        })
        .detach();
    }

    pub fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Preferences)) {
        change(&mut self.preferences);
        if !self.is_demo
            && let Err(e) = self.preferences.save(&self.profile.settings)
        {
            tracing::warn!(err = %e, "the settings couldn't be saved");
            self.message = Some((Tone::Bad, format!("Your settings couldn't be saved ({e}).")));
        }
        self.refresh_tray();
        cx.notify();
    }

    pub fn set_startup(&mut self, on: bool, cx: &mut Context<Self>) {
        let entry = &self.profile.startup;
        let done = if on {
            entry.turn_on(crate::BACKGROUND)
        } else {
            entry.turn_off()
        };
        if let Err(e) = done {
            tracing::warn!(err = %e, "the startup entry couldn't be changed");
            self.message = Some((
                Tone::Bad,
                format!("Windows didn't let Plop change that ({e})."),
            ));
        }
        self.look_at_startup(cx);
    }

    /// Reads the real state, which Windows' own settings can change at any time.
    pub fn look_at_startup(&mut self, cx: &mut Context<Self>) {
        if !self.is_demo {
            self.startup = self.profile.startup.state();
        }
        cx.notify();
    }

    // The window

    /// Opens the window, or brings it to the front.
    pub fn open(&mut self, page: Option<Page>, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.opened += 1;
        }
        if let Some(page) = page {
            self.go_to(page, cx);
        }
        if let Some(window) = self.window {
            return bring_to_front(window, cx);
        }
        if std::mem::replace(&mut self.opening, true) {
            return;
        }
        let attach = self.attach.clone();
        cx.spawn(async move |this, cx| {
            let plop = this.upgrade()?;
            let opened = open_window(&plop, &attach, cx, window_options, Shell::new).await;
            this.update(cx, |this, cx| {
                this.opening = false;
                match opened {
                    Ok((window, _)) => this.window = Some(window),
                    Err(e) => this.window_failed(&e),
                }
                cx.notify();
            })
            .ok()
        })
        .detach();
    }

    pub(crate) fn window_failed(&self, why: &impl std::fmt::Display) {
        tracing::error!(err = %format!("{why:#}"), "the window couldn't open");
        let words = format!(
            "Plop's window couldn't open ({why:#}). Plop keeps receiving. Restart Windows if this happens again."
        );
        // The message waits for the person, and Plop goes on meanwhile.
        if self.is_real() {
            std::thread::spawn(move || plop_os::process::tell_plainly("Plop", &words));
        }
    }

    pub(crate) fn has_window(&self) -> bool {
        self.window.is_some() || self.opening
    }

    pub fn go_to(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.page != page {
            // A code nobody looks at any more shouldn't let anybody in.
            if self.snapshot.as_ref().is_some_and(|s| s.invite.is_some()) {
                self.run_and_tell(Command::CancelInvite, cx);
            }
            self.page = page;
            self.in_sight = InSight::Other;
            self.message = None;
            self.stop_recording(cx);
            if page == Page::Send {
                self.look_at_files(Place::Page, cx);
            }
        }
        cx.notify();
    }

    /// Whether the window may close. It's asked when the person closes it.
    pub fn may_close(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let (bounds, maximized) = match window.window_bounds() {
            WindowBounds::Windowed(bounds) => (bounds, false),
            WindowBounds::Maximized(bounds) | WindowBounds::Fullscreen(bounds) => (bounds, true),
        };
        let placement = Placement {
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
            maximized,
        };
        self.save_drafts(cx);
        let quits = self.preferences.on_close == OnClose::Quit;
        self.change(cx, |p| p.window = Some(placement));
        if quits {
            self.ask_to_quit(cx);
            return false;
        }
        true
    }

    /// Without a window, Plop lets go of the graphics card, which saves about 70 MB.
    fn window_closed(&mut self, open: &[AnyWindowHandle], cx: &mut Context<Self>) {
        let is_closed = |window: &AnyWindowHandle| !open.contains(window);
        if self.window.as_ref().is_some_and(is_closed) {
            self.window = None;
            self.asking = None;
            self.more_questions.clear();
            self.message = None;
            self.stop_recording(cx);
        }
        if self.quick.as_ref().is_some_and(is_closed) {
            self.quick = None;
            self.save_drafts(cx);
        }
        if !open.is_empty() {
            return;
        }
        let attach = self.attach.clone();
        cx.spawn(async move |_, cx| {
            let _alone = attach.lock().await;
            let released = cx.update(|cx| {
                (cx.windows().is_empty() && cx.graphical_environment().is_some())
                    .then(|| cx.request_windowing(WindowingRequest::Headless))
            });
            if let Some(released) = released
                && let Err(e) = released.await
            {
                tracing::warn!(err = %format!("{e:#}"), "the graphics card is still in use");
            }
        })
        .detach();
    }

    // The tray

    pub fn show_tray(&mut self, on: impl Fn(&str) + Send + Sync + 'static) {
        let look = tray::look(&self.standing(), &self.update);
        match Tray::new(look, tray::OPEN, on) {
            Ok(tray) => self.tray = Some(tray),
            Err(e) => tracing::error!(err = e, "the tray icon couldn't be shown"),
        }
    }

    fn standing(&self) -> Standing {
        match (&self.broken, &self.snapshot) {
            (Some(_), _) => Standing::Attention("couldn't start".into()),
            (None, Some(snapshot)) => match present::standing(snapshot, self.preferences.set_up) {
                Standing::Connected | Standing::Offline if self.alarms.has_long_lock() => {
                    Standing::Attention("something can't arrive".into())
                }
                standing => standing,
            },
            (None, None) => Standing::GettingReady,
        }
    }

    pub fn refresh_tray(&mut self) {
        let look = tray::look(&self.standing(), &self.update);
        if let Some(tray) = &mut self.tray
            && let Err(e) = tray.show(look)
        {
            tracing::warn!(err = e, "the tray icon couldn't be changed");
        }
    }

    fn answer(&mut self, ask: Ask, cx: &mut Context<Self>) {
        match ask {
            Ask::Click(click) => self.click(click, cx),
            Ask::Shortcut => self.toggle_quick_send(cx),
            Ask::Tray(command) => match command.as_str() {
                tray::QUICK_SEND => self.open_quick_send(cx),
                tray::RECEIVED_FILES => self.open_receive_folder(cx),
                tray::SETTINGS => self.open(Some(Page::Settings), cx),
                tray::INSTALL => self.ask_to_install(cx),
                tray::QUIT => self.ask_to_quit(cx),
                _ => self.open(None, cx),
            },
            Ask::Line(line, reply) => {
                let _ = reply.send(self.answer_line(&line, cx));
            }
        }
    }

    fn answer_line(&mut self, line: &str, cx: &mut Context<Self>) -> String {
        match line {
            "open" => self.open(None, cx),
            // For measuring and trying things out.
            _ if !self.profile.is_dev => return "unknown".into(),
            "quick" => self.toggle_quick_send(cx),
            "close" => {
                self.close_quick_send(cx);
                if let Some(window) = self.window {
                    cx.defer(move |cx| {
                        let _ = window.update(cx, |_, window, _| window.remove_window());
                    });
                }
            }
            "quit" => self.quit(cx),
            "crash" => panic!("asked to crash"),
            #[cfg(debug_assertions)]
            _ => {
                if !crate::demo::answer(line, self, cx) {
                    return "unknown".into();
                }
            }
            #[cfg(not(debug_assertions))]
            _ => return "unknown".into(),
        }
        "ok".into()
    }

    // Ending

    /// Quits, but asks first if that would interrupt a transfer.
    pub fn ask_to_quit(&mut self, cx: &mut Context<Self>) {
        if self.is_transferring() {
            self.ask_in_turn(Asking::Quit, cx);
            self.open(None, cx);
        } else {
            self.quit(cx);
        }
    }

    /// Installs an update, but asks first if that would interrupt a transfer.
    pub fn ask_to_install(&mut self, cx: &mut Context<Self>) {
        if self.is_transferring() {
            self.ask_in_turn(Asking::Install, cx);
            self.open(None, cx);
        } else {
            self.install_update(cx);
        }
    }

    pub fn quit(&mut self, cx: &mut Context<Self>) {
        self.let_go();
        cx.defer(|cx| cx.quit());
    }

    /// Stops the engine and takes the icon away, so nothing is left behind however this ends.
    fn let_go(&mut self) {
        if !self.is_demo {
            self.outbox.save(&self.profile.data);
        }
        self.engine = None;
        self.wants_engine = false;
        self.tray = None;
        self.hotkey = None;
    }

    // Looking after itself

    /// Every minute, does what went wrong before and what waited for a quiet moment.
    pub fn look_after_itself(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_AROUND).await;
                if this.update(cx, |this, cx| this.look_around(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn look_around(&mut self, cx: &mut Context<Self>) {
        let window_open = [self.window, self.quick].iter().any(Option::is_some)
            || self.opening
            || self.opening_quick;
        if self.broken.is_some() {
            self.start_engine(cx);
        }
        // Some problems count only once they last.
        self.look_for_alarms(cx);
        // While File Explorer is down, the icon can't change.
        self.refresh_tray();
        // Another program may have let go of the shortcut.
        self.follow_shortcut(cx);
        if self.update_checks.is_due(&self.update, Instant::now()) {
            self.check_for_update(cx);
        }
        // An update of the database shouldn't have to begin again.
        if self.is_starting {
            return;
        }
        let transferring = self.is_transferring();
        if matches!(self.update, Update::Ready(_))
            && updates::is_good_moment(transferring, window_open, plop_os::process::idle_time())
        {
            self.install_update(cx);
            return;
        }
        let memory = plop_os::process::private_bytes().unwrap_or_default();
        if health::is_bloated(
            memory,
            !transferring && !window_open,
            self.started.elapsed(),
        ) {
            tracing::warn!(bytes = memory, "starting again to give memory back");
            self.let_go();
            if crate::start_again() {
                self.quit(cx);
            } else {
                self.go_on(cx);
            }
        }
    }

    pub fn check_for_update(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update, Update::Checking) || self.is_demo {
            return;
        }
        self.update = Update::Checking;
        cx.notify();
        let is_dev = self.profile.is_dev;
        let checking = cx
            .background_executor()
            .spawn(async move { updates::check(is_dev) });
        cx.spawn(async move |this, cx| {
            let found = checking.await;
            let _ = this.update(cx, |this, cx| {
                this.update_checks.checked(&found, Instant::now());
                this.update = found;
                this.refresh_tray();
                cx.notify();
            });
        })
        .detach();
    }

    pub fn install_update(&mut self, cx: &mut Context<Self>) {
        let Update::Ready(ready) = self.update.clone() else {
            return;
        };
        let arguments: &[&str] = if self.window.is_some() {
            &[]
        } else {
            &["--background"]
        };
        if !self.is_demo {
            self.let_go();
        }
        // This ends the process, unless it fails.
        let problem = ready.install(arguments);
        tracing::error!(err = problem, "an update couldn't be installed");
        self.update = Update::Failed(text::plain(problem.trim_start_matches("Updates: ")));
        self.update_checks.checked(&self.update, Instant::now());
        if !self.is_demo {
            self.go_on(cx);
        }
        cx.notify();
    }

    /// Takes up again what `let_go` ended, when Plop doesn't end after all.
    fn go_on(&mut self, cx: &mut Context<Self>) {
        self.start_engine(cx);
        crate::show_tray(self);
        self.follow_shortcut(cx);
    }
}

/// Shows a window in front of the others and gives it the keyboard.
pub fn bring_to_front(window: AnyWindowHandle, cx: &mut Context<Plop>) {
    if let Ok(number) = window.update(cx, |_, window, _| window_number(window)) {
        cx.defer(move |_| plop_os::window::bring_to_front(number));
    }
}

/// Opens a window around a view, and answers its handle, also as a number.
pub async fn open_window<V: Render>(
    plop: &Entity<Plop>,
    attach: &Mutex<()>,
    cx: &mut AsyncApp,
    options: impl FnOnce(&Plop, &App) -> WindowOptions,
    view: impl FnOnce(Entity<Plop>, &mut Window, &mut Context<V>) -> V,
) -> gpui::Result<(AnyWindowHandle, isize)> {
    let _alone = attach.lock().await;
    let attached = cx.update(|cx| match cx.graphical_environment() {
        Some(_) => gpui::Task::ready(Ok(())),
        None => cx.request_windowing(WindowingRequest::Windowed(GraphicalEnvironment::detect())),
    });
    attached.await?;
    let (window, number) = cx.update(|cx| {
        theme::refresh(cx);
        let options = options(plop.read(cx), cx);
        let window = cx.open_window(options, |window, cx| {
            let view = cx.new(|cx| view(plop.clone(), window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        })?;
        let number = window.update(cx, |_, window, _| window_number(window))?;
        gpui::Result::<_>::Ok((window, number))
    })?;
    if !cx.update(|cx| plop.read(cx).quiet) {
        plop_os::window::bring_to_front(number);
    }
    Ok((window.into(), number))
}

fn window_options(plop: &Plop, cx: &App) -> WindowOptions {
    let saved = plop.preferences.window.and_then(|p| {
        let bounds = Bounds::new(point(px(p.x), px(p.y)), size(px(p.width), px(p.height)));
        let on_screen = cx.displays().iter().any(|d| d.bounds().intersects(&bounds));
        on_screen.then_some(if p.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        })
    });
    let bounds = saved.unwrap_or_else(|| {
        WindowBounds::Windowed(Bounds::centered(None, size(px(900.), px(660.)), cx))
    });
    WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(size(px(640.), px(480.))),
        titlebar: Some(TitlebarOptions {
            title: Some(plop.profile.name.into()),
            ..Default::default()
        }),
        focus: !plop.quiet,
        app_id: Some(plop.profile.sender.id.clone()),
        ..Default::default()
    }
}

/// The window's handle as a number, which is all plop-os needs.
pub fn window_number(window: &Window) -> isize {
    // Windows doesn't know the windows of tests.
    if cfg!(test) { 0 } else { handle(window) }
}

pub fn handle(window: &Window) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => 0,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};

    use futures::channel::mpsc::{UnboundedSender, unbounded};
    use futures::channel::oneshot;
    use gpui::TestAppContext;

    use super::*;
    use crate::present::tests::{arrived, id, ready};

    struct Silent;

    impl Engine for Silent {
        fn run(&self, _: Command) -> Answer {
            async { Ok(Reply::Done) }.boxed()
        }
    }

    /// A Plop that shows nothing on the real screen, and the ways into it.
    fn started(
        cx: &mut TestAppContext,
    ) -> (Entity<Plop>, UnboundedSender<Ask>, UnboundedSender<Event>) {
        let mut profile = Profile::find().unwrap();
        profile.settings = std::env::temp_dir().join("plop-test-no-settings");
        profile.data = std::env::temp_dir().join("plop-test-no-data");
        let (asks, asked) = unbounded();
        let (tell, events) = unbounded();
        let plop = cx.update(|cx| Plop::start(Rc::new(profile), asked, cx));
        plop.update(cx, |plop, cx| {
            plop.is_demo = true;
            plop.use_engine(Rc::new(Silent), events, cx);
        });
        (plop, asks, tell)
    }

    pub fn everything(transfers: Vec<Transfer>) -> Event {
        let mut snapshot = ready();
        snapshot.transfers = transfers;
        // A folder can't be made inside a file.
        snapshot.settings.receive_folder = std::env::current_exe().unwrap().join("Plop");
        Event::Everything(Box::new(snapshot))
    }

    #[gpui::test]
    fn a_code_that_ran_out_is_replaced_for_an_hour(cx: &mut TestAppContext) {
        struct Counting(Rc<Cell<u8>>);
        impl Engine for Counting {
            fn run(&self, command: Command) -> Answer {
                if matches!(command, Command::Invite) {
                    self.0.set(self.0.get() + 1);
                }
                async { Ok(Reply::Done) }.boxed()
            }
        }
        let (plop, _asks, _) = started(cx);
        let (tell, events) = unbounded();
        let made = Rc::new(Cell::new(0));
        let invite = |expires_at| {
            Event::Invite(Some(plop_core::Invite {
                link: plop_core::Private("https://plop.example.com/phone#1".to_owned()),
                code: plop_core::Private("ABCD-EFGH".to_owned()),
                expires_at,
            }))
        };
        plop.update(cx, |plop, cx| {
            plop.use_engine(Rc::new(Counting(made.clone())), events, cx);
        });
        tell.unbounded_send(everything(vec![])).unwrap();
        plop.update(cx, |plop, cx| plop.run_and_tell(Command::Invite, cx));
        // Closed or used before it ran out.
        tell.unbounded_send(invite(i64::MAX)).unwrap();
        tell.unbounded_send(Event::Invite(None)).unwrap();
        cx.run_until_parked();
        assert_eq!(made.get(), 1);
        for _ in 0..8 {
            tell.unbounded_send(invite(0)).unwrap();
            tell.unbounded_send(Event::Invite(None)).unwrap();
            cx.run_until_parked();
        }
        assert_eq!(made.get(), 1 + MORE_INVITES);
    }

    #[gpui::test]
    fn a_click_that_starts_plop_waits_for_the_engine_and_works_once(cx: &mut TestAppContext) {
        let (plop, asks, tell) = started(cx);
        let mut message = arrived(1, Some("Milk and eggs"), &[]);
        let mut link = arrived(2, Some("https://a.example/1"), &[]);
        let mut files = arrived(3, None, &["a.jpg", "b.jpg"]);
        files.folder = Some(r"C:\no such folder\1".into());
        for click in [
            Click::Copy(message.id, Part::Text),
            Click::OpenLink(link.id),
            Click::OpenFolder(files.id),
        ] {
            asks.unbounded_send(Ask::Click(click)).unwrap();
        }
        cx.run_until_parked();
        assert_eq!(cx.read_from_clipboard(), None);
        assert_eq!(cx.opened_url(), None);
        let told = |cx: &mut TestAppContext| {
            plop.update(cx, |plop, _| plop.message.take().map(|(_, words)| words))
        };
        assert_eq!(told(cx), None);

        let all = vec![message.clone(), link.clone(), files.clone()];
        tell.unbounded_send(everything(all)).unwrap();
        cx.run_until_parked();
        let copied = |cx: &mut TestAppContext| cx.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(copied(cx).as_deref(), Some("Milk and eggs"));
        assert_eq!(cx.opened_url().as_deref(), Some("https://a.example/1"));
        assert_eq!(
            told(cx).as_deref(),
            Some(r"C:\no such folder\1 isn't there any more.")
        );

        // More news from the engine doesn't do it again.
        message.text = Some("Bread".into());
        link.text = Some("https://a.example/2".into());
        let all = vec![message, link, files];
        tell.unbounded_send(everything(all)).unwrap();
        cx.run_until_parked();
        assert_eq!(copied(cx).as_deref(), Some("Milk and eggs"));
        assert_eq!(cx.opened_url().as_deref(), Some("https://a.example/1"));
        assert_eq!(told(cx), None);
    }

    #[gpui::test]
    fn a_photo_that_was_deleted_is_told_in_the_list(cx: &mut TestAppContext) {
        let (plop, asks, tell) = started(cx);
        let mut photo = arrived(1, None, &["a.jpg"]);
        photo.files[0].path = Some(r"C:\no such folder\a.jpg".into());
        tell.unbounded_send(everything(vec![photo])).unwrap();
        plop.update(cx, |plop, _| plop.page = Page::Settings);
        let click = Click::Copy(id(1), Part::Photos);
        asks.unbounded_send(Ask::Click(click)).unwrap();
        cx.run_until_parked();
        plop.update(cx, |plop, _| {
            assert_eq!(plop.page, Page::Received);
            let (_, words) = plop.message.take().unwrap();
            assert!(words.starts_with("The photo couldn't be copied"), "{words}");
            assert_eq!(plop.copied, None);
        });
    }

    #[gpui::test]
    fn a_click_for_something_that_is_gone_leads_to_the_list(cx: &mut TestAppContext) {
        let (plop, asks, tell) = started(cx);
        tell.unbounded_send(everything(vec![])).unwrap();
        cx.run_until_parked();
        for click in [
            Click::Copy(id(1), Part::Text),
            Click::Copy(id(1), Part::Photos),
            Click::OpenLink(id(1)),
        ] {
            plop.update(cx, |plop, _| plop.page = Page::Settings);
            asks.unbounded_send(Ask::Click(click)).unwrap();
            cx.run_until_parked();
            plop.update(cx, |plop, _| assert_eq!(plop.page, Page::Received));
        }
        assert_eq!(cx.read_from_clipboard(), None);
        assert_eq!(cx.opened_url(), None);

        // Without the transfer, the folder with everything received is next best, if it's there.
        asks.unbounded_send(Ask::Click(Click::OpenFolder(id(1))))
            .unwrap();
        cx.run_until_parked();
        plop.update(cx, |plop, _| {
            let (tone, words) = plop.message.clone().unwrap();
            assert_eq!(tone, Tone::Bad);
            assert!(words.ends_with(r"\Plop isn't there any more."), "{words}");
        });
    }

    #[gpui::test]
    fn a_click_opens_the_window_even_when_the_engine_cannot_start(cx: &mut TestAppContext) {
        let (plop, asks, _tell) = started(cx);
        plop.update(cx, |plop, _| plop.broken = Some("Why.".into()));
        asks.unbounded_send(Ask::Click(Click::Settings)).unwrap();
        let copy = Click::Copy(id(1), Part::Text);
        asks.unbounded_send(Ask::Click(copy)).unwrap();
        cx.run_until_parked();
        plop.update(cx, |plop, _| {
            assert_eq!(plop.page, Page::Settings);
            // Nothing waits that would surprise the person much later.
            assert!(plop.clicks.is_empty());
        });
    }

    /// Starts an engine that does nothing, and counts it.
    fn start_silent(plop: &mut Plop, starts: &Arc<AtomicU8>, cx: &mut Context<Plop>) {
        let starts = starts.clone();
        let start = move || {
            starts.fetch_add(1, Ordering::Relaxed);
            let (tell, events) = unbounded();
            tell.unbounded_send(everything(vec![])).unwrap();
            Ok((Box::new(Silent) as Box<dyn Engine + Send>, events))
        };
        plop.start_engine_with(start, cx);
    }

    fn starting(cx: &mut TestAppContext) -> (Entity<Plop>, Arc<AtomicU8>) {
        let (plop, ..) = started(cx);
        let starts = Arc::default();
        plop.update(cx, |plop, cx| {
            plop.preferences.set_up = true;
            plop.engine = None;
            start_silent(plop, &starts, cx);
        });
        (plop, starts)
    }

    #[gpui::test]
    fn the_engine_starts_away_from_the_window(cx: &mut TestAppContext) {
        let (plop, starts) = starting(cx);
        let answer = plop.update(cx, |plop, cx| {
            assert_eq!(
                starts.load(Ordering::Relaxed),
                0,
                "it would hold up the window"
            );
            assert_eq!(plop.stage(), Stage::Starting);
            assert_eq!(plop.standing(), Standing::GettingReady);
            // Whoever is in a hurry doesn't start a second one beside it.
            start_silent(plop, &starts, cx);
            plop.run(Command::Connect)
        });
        let refused = answer.now_or_never().unwrap().unwrap_err();
        assert!(refused.message.contains("getting ready"), "{refused:?}");
        cx.run_until_parked();
        assert_eq!(starts.load(Ordering::Relaxed), 1);
        plop.update(cx, |plop, _| {
            assert_eq!(plop.stage(), Stage::Main);
            assert!(plop.engine.is_some() && !plop.is_starting);
        });
    }

    #[gpui::test]
    fn a_click_is_not_kept_when_the_start_fails(cx: &mut TestAppContext) {
        for clicks in [0, 1] {
            let (plop, asks, _) = started(cx);
            plop.update(cx, |plop, cx| {
                plop.engine = None;
                plop.start_engine_with(|| Err(engine::closing()), cx);
            });
            for _ in 0..clicks {
                let link = Click::OpenLink(id(1));
                asks.unbounded_send(Ask::Click(link)).unwrap();
            }
            cx.run_until_parked();
            plop.update(cx, |plop, _| {
                assert!(plop.broken.is_some() && plop.clicks.is_empty());
                assert_eq!(plop.opened, clicks, "the window says why");
            });
        }
    }

    #[gpui::test]
    fn received_files_lead_to_the_window_until_plop_is_ready(cx: &mut TestAppContext) {
        let (plop, ..) = started(cx);
        plop.update(cx, |plop, cx| {
            plop.open_receive_folder(cx);
            assert_eq!(plop.opened, 1);
        });
    }

    #[gpui::test]
    fn an_engine_nobody_waits_for_any_more_ends(cx: &mut TestAppContext) {
        let (plop, _) = starting(cx);
        plop.update(cx, |plop, _| plop.let_go());
        cx.run_until_parked();
        plop.update(cx, |plop, _| {
            assert!(plop.engine.is_none() && !plop.is_starting);
        });

        // Unless Plop goes on after all.
        let (plop, starts) = starting(cx);
        plop.update(cx, |plop, cx| {
            plop.let_go();
            start_silent(plop, &starts, cx);
        });
        cx.run_until_parked();
        plop.update(cx, |plop, _| assert!(plop.engine.is_some()));
        assert_eq!(starts.load(Ordering::Relaxed), 1);
    }

    /// An engine that takes everything it's given to send, or refuses it.
    #[derive(Clone, Default)]
    pub struct Taking {
        pub sent: Rc<RefCell<Vec<Command>>>,
        pub refuses: Rc<Cell<bool>>,
        /// Answers only once `let_through` is called.
        pub is_slow: Rc<Cell<bool>>,
        waiting: Rc<RefCell<Vec<oneshot::Sender<()>>>>,
    }

    impl Taking {
        pub fn let_through(&self) {
            for waiting in self.waiting.take() {
                waiting.send(()).unwrap();
            }
        }
    }

    impl Engine for Taking {
        fn run(&self, command: Command) -> Answer {
            self.sent.borrow_mut().push(command);
            let answer = if self.refuses.get() {
                Err(engine::closing())
            } else {
                Ok(Reply::Sending(id(50)))
            };
            let (go_on, waiting) = oneshot::channel();
            match self.is_slow.get() {
                true => self.waiting.borrow_mut().push(go_on),
                false => go_on.send(()).unwrap(),
            }
            async move {
                let _ = waiting.await;
                answer
            }
            .boxed()
        }
    }

    /// A Plop that keeps its files in a folder of its own, unlike a demo, which keeps none.
    pub struct Trial {
        pub plop: Entity<Plop>,
        pub engine: Taking,
        pub tell: UnboundedSender<Event>,
        pub folder: PathBuf,
        _asks: UnboundedSender<Ask>,
    }

    impl Trial {
        pub fn new(name: &str, cx: &mut TestAppContext) -> Self {
            let folder = format!("plop-test-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            let mut profile = Profile::find().unwrap();
            profile.settings = folder.join("settings");
            profile.data = folder.join("data");
            std::fs::create_dir_all(&profile.data).unwrap();
            let (asks, asked) = unbounded();
            let (tell, events) = unbounded();
            let engine = Taking::default();
            let plop = cx.update(|cx| Plop::start(Rc::new(profile), asked, cx));
            plop.update(cx, |plop, cx| {
                plop.preferences.set_up = true;
                plop.use_engine(Rc::new(engine.clone()), events, cx);
            });
            tell.unbounded_send(everything(vec![])).unwrap();
            cx.run_until_parked();
            Self {
                plop,
                engine,
                tell,
                folder,
                _asks: asks,
            }
        }

        /// Pretends that both windows are open.
        pub fn show_windows(&self, cx: &mut TestAppContext) {
            let main = cx.add_window(|_, _| gpui::Empty);
            let quick = cx.add_window(|_, _| gpui::Empty);
            self.plop.update(cx, |plop, _| {
                plop.window = Some(main.into());
                plop.quick = Some(quick.into());
            });
        }
    }

    impl Drop for Trial {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    fn progress(transfer: &Transfer) -> Event {
        Event::Progress(Box::new(plop_core::Progress {
            transfer: transfer.id,
            stage: Some(plop_core::Stage::Moving),
            done_bytes: 7,
            files: vec![7],
            bytes_per_second: Some(5),
            seconds_left: Some(1),
            saved_bytes: 0,
            retries: 0,
            route: None,
        }))
    }

    #[gpui::test]
    fn numbers_that_move_draw_only_the_page_that_shows_them(cx: &mut TestAppContext) {
        let trial = Trial::new("progress", cx);
        let mut moving = arrived(1, None, &["a.mp4"]);
        moving.state = plop_core::TransferState::Receiving;
        trial
            .tell
            .unbounded_send(everything(vec![moving.clone()]))
            .unwrap();
        cx.run_until_parked();
        let drawn = Rc::new(Cell::new(0));
        let _watching = cx.update(|cx| {
            let drawn = drawn.clone();
            cx.observe(&trial.plop, move |_, _| drawn.set(drawn.get() + 1))
        });
        let tell = |cx: &mut TestAppContext| {
            drawn.set(0);
            trial.tell.unbounded_send(progress(&moving)).unwrap();
            cx.run_until_parked();
            drawn.get()
        };
        assert_eq!(tell(cx), 0, "there's no window");
        let done = |plop: &Plop| plop.snapshot.as_ref().unwrap().transfers[0].done_bytes;
        assert_eq!(trial.plop.read_with(cx, |plop, _| done(plop)), 7);
        trial.show_windows(cx);
        cx.run_until_parked();
        assert_eq!(tell(cx), 1);
        trial
            .plop
            .update(cx, |plop, cx| plop.go_to(Page::Settings, cx));
        cx.run_until_parked();
        assert_eq!(tell(cx), 0, "Settings shows none of it");
    }

    #[gpui::test]
    fn sending_to_another_device_tells_where_it_goes(cx: &mut TestAppContext) {
        struct Answers(Result<Reply, ProblemKind>);
        impl Engine for Answers {
            fn run(&self, command: Command) -> Answer {
                assert!(matches!(command, Command::Redirect { .. }));
                let message = "Sending: it was received already.".to_owned();
                let answer = self.0.clone();
                let answer = answer.map_err(|kind| Problem { kind, message });
                async move { answer }.boxed()
            }
        }
        let trial = Trial::new("redirect", cx);
        let mut waiting = arrived(1, Some("hi"), &[]);
        waiting.direction = Direction::Outgoing;
        waiting.state = plop_core::TransferState::Sent;
        waiting.peer = id(2);
        let Event::Everything(mut snapshot) = everything(vec![waiting]) else {
            unreachable!();
        };
        snapshot.devices.push(present::tests::device(3, "Tablet"));
        trial
            .tell
            .unbounded_send(Event::Everything(snapshot))
            .unwrap();
        cx.run_until_parked();
        for (answer, words) in [
            (Ok(Reply::Sending(id(9))), "It goes to Tablet now."),
            (
                Ok(Reply::Done),
                "It goes to Tablet once this PC is connected again.",
            ),
            (
                Err(ProblemKind::Delivered),
                "iPhone received it already, so it didn't go to Tablet.",
            ),
        ] {
            trial.plop.update(cx, |plop, cx| {
                plop.engine = Some(Rc::new(Answers(answer)));
                plop.ask_to_redirect(id(1), cx);
                // The only other one is chosen already.
                let (transfer, to) = (id(1), Some(id(3)));
                assert_eq!(plop.asking, Some(Asking::Redirect { transfer, to }));
                plop.redirect(id(1), id(3), cx);
                assert_eq!(plop.asking, None);
            });
            cx.run_until_parked();
            let told = trial.plop.read_with(cx, |plop, _| plop.message.clone());
            assert_eq!(told.unwrap().1, words);
        }
        trial.plop.update(cx, |plop, cx| {
            let snapshot = plop.snapshot.as_mut().unwrap();
            snapshot.sending.needs_online = true;
            snapshot.connection = Connection::Offline;
            plop.engine = Some(Rc::new(Answers(Err(ProblemKind::Refused))));
            plop.redirect(id(1), id(3), cx);
        });
        cx.run_until_parked();
        let told = trial.plop.read_with(cx, |plop, _| plop.message.clone());
        let words = told.unwrap().1;
        assert!(words.starts_with("It still goes to iPhone."), "{words}");
        // It stays paused, wherever it goes.
        trial.plop.update(cx, |plop, cx| {
            let transfers = &mut plop.snapshot.as_mut().unwrap().transfers;
            transfers[0].state = plop_core::TransferState::Sending;
            transfers[0].stage = Some(plop_core::Stage::Paused);
            plop.engine = Some(Rc::new(Answers(Ok(Reply::Sending(id(9))))));
            plop.redirect(id(1), id(3), cx);
        });
        cx.run_until_parked();
        let told = trial.plop.read_with(cx, |plop, _| plop.message.clone());
        assert_eq!(told.unwrap().1, "It goes to Tablet once you resume it.");
    }

    #[gpui::test]
    fn a_double_click_sends_again_once(cx: &mut TestAppContext) {
        let trial = Trial::new("double-click", cx);
        trial.engine.is_slow.set(true);
        let click = |cx: &mut TestAppContext| {
            trial.plop.update(cx, |plop, cx| plop.send_again(id(1), cx));
            cx.run_until_parked();
            trial.engine.sent.borrow().len()
        };
        assert_eq!((click(cx), click(cx)), (1, 1));
        // However long the answer takes.
        cx.executor().advance_clock(DOUBLE_CLICK * 2);
        assert_eq!(click(cx), 1);
        trial.engine.let_through();
        cx.run_until_parked();
        assert_eq!(click(cx), 2);
        // And answered at once, the second click still belongs to the first.
        trial.engine.let_through();
        cx.executor().advance_clock(DOUBLE_CLICK);
        cx.run_until_parked();
        trial.engine.is_slow.set(false);
        assert_eq!((click(cx), click(cx)), (3, 3));
        cx.executor().advance_clock(DOUBLE_CLICK);
        cx.run_until_parked();
        assert_eq!(click(cx), 4);
    }

    #[gpui::test]
    fn a_notification_is_held_back_only_if_the_thing_shows(cx: &mut TestAppContext) {
        let trial = Trial::new("in-sight", cx);
        trial.show_windows(cx);
        let transfers = vec![arrived(1, Some("hi"), &[]), arrived(2, Some("ho"), &[])];
        trial.tell.unbounded_send(everything(transfers)).unwrap();
        cx.run_until_parked();
        let main = trial.plop.update(cx, |plop, _| plop.window.unwrap());
        main.update(cx, |_, window, _| window.activate_window())
            .unwrap();
        for (in_sight, shown) in [
            (InSight::Newest, 0),
            (InSight::Thing(id(1)), 0),
            (InSight::Thing(id(2)), 1),
            (InSight::Other, 1),
        ] {
            cx.executor().advance_clock(Duration::from_secs(60));
            trial.plop.update(cx, |plop, _| {
                plop.in_sight = in_sight;
                plop.shown.clear();
                // Each arrival by itself.
                plop.arrivals = Arrivals::default();
            });
            let arrived = Notice::Received { transfer: id(1) };
            trial.tell.unbounded_send(Event::Notice(arrived)).unwrap();
            cx.run_until_parked();
            cx.executor().advance_clock(GATHER);
            cx.run_until_parked();
            let told = trial.plop.update(cx, |plop, _| plop.shown.len());
            assert_eq!(told, shown, "{in_sight:?}");
        }
    }

    #[gpui::test]
    fn an_open_question_stays_until_it_is_answered(cx: &mut TestAppContext) {
        let trial = Trial::new("questions", cx);
        let tag = |number: u8| Tag {
            id: id(number),
            name: format!("tag {number}"),
            color: None,
            pinned: false,
            count: 0,
        };
        let merge = |tag, into| Asking::MergeTag {
            tag: id(tag),
            into: id(into),
        };
        trial.plop.update(cx, |plop, cx| {
            plop.tags = vec![tag(1), tag(2)];
            plop.ask(Some(Asking::DeleteTag(id(1))), cx);
        });
        for (tag, existing) in [(1, 9), (1, 2), (1, 2)] {
            let notice = Notice::TagNotRenamed {
                tag: id(tag),
                name: "trip".into(),
                existing: id(existing),
            };
            trial.tell.unbounded_send(Event::Notice(notice)).unwrap();
        }
        cx.run_until_parked();
        let asking = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            trial.plop.update(cx, |plop, _| plop.asking.clone())
        };
        assert_eq!(asking(cx), Some(Asking::DeleteTag(id(1))));
        trial.plop.update(cx, |plop, cx| plop.ask(None, cx));
        // The second click of a double-click hits nothing.
        assert_eq!(asking(cx), None);
        cx.executor().advance_clock(DOUBLE_CLICK);
        // Tag 9 isn't there any more.
        assert_eq!(asking(cx), Some(merge(1, 2)));
        trial.plop.update(cx, |plop, cx| plop.ask(None, cx));
        cx.executor().advance_clock(DOUBLE_CLICK);
        assert_eq!(asking(cx), None);
    }

    #[gpui::test]
    fn quitting_and_updating_wait_for_each_other(cx: &mut TestAppContext) {
        let trial = Trial::new("quit-and-install", cx);
        trial.show_windows(cx);
        let mut moving = arrived(1, Some("hi"), &["a.jpg"]);
        moving.state = plop_core::TransferState::Receiving;
        let moving = everything(vec![moving]);
        trial.tell.unbounded_send(moving).unwrap();
        cx.run_until_parked();
        trial.plop.update(cx, |plop, cx| {
            plop.ask(Some(Asking::NewTag), cx);
            assert_eq!(plop.asks_next(), None);
            plop.ask_to_install(cx);
            assert!(plop.asks_next().unwrap().contains("update"));
            plop.ask_to_quit(cx);
            assert!(plop.asks_next().unwrap().contains("quitting"));
            assert_eq!(plop.asking, Some(Asking::NewTag));
        });
        for next in [Some(Asking::Install), Some(Asking::Quit), None] {
            trial.plop.update(cx, |plop, cx| plop.ask(None, cx));
            cx.executor().advance_clock(DOUBLE_CLICK);
            cx.run_until_parked();
            trial
                .plop
                .update(cx, |plop, _| assert_eq!(plop.asking, next));
        }
    }

    #[gpui::test]
    fn a_draft_stays_until_the_engine_took_it(cx: &mut TestAppContext) {
        let (plop, _asks, _) = started(cx);
        let (tell, events) = unbounded();
        let engine = Taking::default();
        let (sent, refuses) = (&engine.sent, &engine.refuses);
        refuses.set(true);
        plop.update(cx, |plop, cx| {
            plop.use_engine(Rc::new(engine.clone()), events, cx);
        });
        tell.unbounded_send(everything(vec![])).unwrap();
        cx.run_until_parked();
        let send = |cx: &mut TestAppContext| {
            plop.update(cx, |plop, cx| {
                plop.go_to(Page::Send, cx);
                plop.send_draft(Place::Page, cx);
                // Pressed twice, it's still sent once.
                plop.send_draft(Place::Page, cx);
            });
            cx.run_until_parked();
            plop.update(cx, |plop, _| {
                let composing = plop.outbox.at(Place::Page);
                assert!(!composing.is_sending);
                (composing.problem.clone(), composing.draft.text.clone())
            })
        };
        let (problem, _) = send(cx);
        assert!(problem.unwrap().starts_with("Write something"));
        assert!(sent.borrow().is_empty());

        plop.update(cx, |plop, cx| {
            plop.draft(Place::Page, cx, |draft| draft.text = "hi".into());
            plop.draft(Place::Quick, cx, |draft| draft.text = "other".into());
        });
        let (problem, text) = send(cx);
        assert_eq!((problem.is_some(), text.as_str()), (true, "hi"));
        refuses.set(false);
        assert_eq!(send(cx), (None, String::new()));
        let wanted = Command::Send {
            to: id(2),
            text: Some("hi".into()),
            tags: vec![],
            files: vec![],
        };
        assert_eq!(*sent.borrow(), [wanted.clone(), wanted]);
        plop.update(cx, |plop, _| {
            assert_eq!(plop.page, Page::Sent);
            assert_eq!(plop.outbox.at(Place::Quick).draft.text, "other");
        });
    }

    #[gpui::test]
    fn signing_in_again_suggests_the_server_used_before(cx: &mut TestAppContext) {
        let (plop, _asks, tell) = started(cx);
        let before = plop.update(cx, |plop, _| plop.server());
        tell.unbounded_send(everything(vec![])).unwrap();
        cx.run_until_parked();
        let after = plop.update(cx, |plop, _| plop.server());
        assert_ne!(before, after);
        assert_eq!(after, "https://plop.example/");
    }
}
