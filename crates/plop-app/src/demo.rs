//! Every state of Plop without a server, for looking at the screens: `plop --demo received`.
//! Other scenes are shown by sending `scene <name>` to the running demo.

mod library;
pub mod pictures;

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{BackgroundExecutor, Context};
use library::Library;
use plop_core::{
    Account, Choices, Command, Comparison, Connection, Cursor, Day, Device, Direction, Event, Id,
    Invite, ItemDetails, LibraryChange, Limits, LostDevice, MissingFile, Notice, Page, Private,
    Problem, ProblemKind, Query, Recipient, Reply, Sending, Settings, SignedIn, SignedOut,
    Snapshot, Stage, Tag, Transfer, TransferFile, TransferRoute, TransferState, Trouble,
};
use plop_os::hotkey::Refused;
use plop_os::startup::Startup;

use crate::app::{Asking, Page as Open, Plop};
use crate::drafts::{Attached, Draft, Drafts, Found};
use crate::engine::{Answer, Engine, Events, Found as Answers};
use crate::outbox::Outbox;
use crate::preferences::{SHORTCUTS, View};
use crate::quick::Shortcut;
use crate::removal::{Choice, Removal};
use crate::removing::Question;
use crate::updates::{Ready, Update};

const THIS: u8 = 1;
const PHONE: u8 = 2;
const LAPTOP: u8 = 3;
const TABLET: u8 = 4;
const NEW: u8 = 5;

/// Numbers for the transfers that are started while the demo runs.
static SENT: AtomicU8 = AtomicU8::new(100);

pub fn start(scene: Option<&str>, plop: &mut Plop, cx: &mut Context<Plop>) {
    let (demo, events) = Demo::new(cx.background_executor());
    plop.is_demo = true;
    if let Err(e) = pictures::make() {
        tracing::warn!(err = %e, "the demo has no pictures");
    }
    plop.use_engine(Rc::new(demo), events, cx);
    if !show_window(scene.unwrap_or("welcome"), plop, cx) {
        show_window("welcome", plop, cx);
    }
}

/// Shows a scene in the window it belongs to.
fn show_window(scene: &str, plop: &mut Plop, cx: &mut Context<Plop>) -> bool {
    let known = show(scene, plop, cx);
    if known && is_quick(scene) {
        plop.open_quick_send(cx);
    } else if known {
        plop.open(None, cx);
    }
    known
}

/// Whether a scene is about Quick Send's window.
pub fn is_quick(scene: &str) -> bool {
    scene.starts_with("quick")
}

/// Answers a line from another process. False if it isn't a scene.
pub fn answer(line: &str, plop: &mut Plop, cx: &mut Context<Plop>) -> bool {
    plop.is_demo
        && line
            .strip_prefix("scene ")
            .is_some_and(|scene| show_window(scene, plop, cx))
}

pub fn show(scene: &str, plop: &mut Plop, cx: &mut Context<Plop>) -> bool {
    let mut page = Open::Received;
    let mut asking = None;
    let mut removing: Option<(Vec<u8>, Question)> = None;
    let mut set_up = true;
    let mut update = Update::UpToDate;
    let mut startup = Startup::On;
    let mut broken = None;
    let mut shortcut = Shortcut::Works(SHORTCUTS[0].into());
    let mut s = ready();
    let mut draft = Draft::default();
    let mut wanted = None;
    let mut shows_transfer = false;
    let (scene, view) = match scene.strip_suffix("-list") {
        Some(scene) => (scene, View::List),
        None => match scene.strip_suffix("-gallery") {
            Some(scene) => (scene, View::Gallery),
            None => (scene, View::Tiles),
        },
    };
    match scene {
        "welcome" => {
            set_up = false;
            s = signed_out(None);
        }
        "expired" => s = signed_out(Some(SignedOut::Expired)),
        "removed" => s = signed_out(Some(SignedOut::Removed)),
        "waiting" | "comparing" | "confirmed" => {
            set_up = false;
            s = waiting();
            if scene != "waiting" {
                s.comparison = Some(comparison(PHONE, "iPhone", scene == "confirmed"));
            }
        }
        "phone" | "phone-expired" => {
            set_up = false;
            s.devices.truncate(1);
            s.invite = (scene == "phone").then(invite);
        }
        "done" => set_up = false,
        "empty" => s.transfers.clear(),
        "received" => {}
        "many" => s.transfers = many(5000),
        "receiving" => s.transfers.insert(0, receiving(0.64)),
        "trouble" => {
            let mut stuck = receiving(0.3);
            stuck.trouble = Some(Trouble::DiskFull {
                needed: 2_400_000_000,
                free: 310_000_000,
            });
            s.transfers.insert(0, stuck);
        }
        "database" => {
            let why = "Database: disk I/O error. If this keeps happening, restart Plop and check the free disk space.";
            s.database_problem = Some(why.into());
        }
        "offline" => {
            s.connection = Connection::Retrying {
                why: String::new(),
                next_try: now() + 30,
            };
        }
        "too-old" => s.connection = Connection::TooOld,
        "replaced" => s.connection = Connection::Replaced,
        "devices" => page = Open::Devices,
        "invite" => {
            page = Open::Devices;
            s.invite = Some(invite());
        }
        "joining" => {
            page = Open::Devices;
            s.devices.push(joining());
        }
        "compare" => {
            page = Open::Devices;
            s.devices.push(joining());
            s.comparison = Some(comparison(NEW, "Work laptop", false));
        }
        "remove" => {
            page = Open::Devices;
            let mut removal = Removal::new(id(PHONE), "web", lost(&s, &id(PHONE)));
            removal.choose(&id(LAPTOP), Choice::Keep);
            asking = Some(Asking::Remove(removal));
        }
        "remove-phone" | "remove-old-server" => {
            page = Open::Devices;
            asking = Some(Asking::Remove(Removal::new(id(TABLET), "web", vec![])));
            if scene == "remove-old-server" {
                s.sending.can_keep_received = false;
            }
        }
        "remove-both" => {
            page = Open::Devices;
            let mut removal = Removal::new(id(PHONE), "web", lost(&s, &id(PHONE)));
            removal.choose(&id(LAPTOP), Choice::Keep);
            removal.choose(&id(TABLET), Choice::Remove);
            removal.keep_received = true;
            asking = Some(Asking::Remove(removal));
        }
        "remove-pc" => {
            page = Open::Devices;
            asking = Some(Asking::Remove(Removal::new(id(LAPTOP), "desktop", vec![])));
        }
        "rename" => {
            page = Open::Devices;
            asking = Some(Asking::Rename(id(PHONE)));
        }
        "long-names" => {
            page = Open::Devices;
            let long = "A name that somebody typed without thinking of small windows ".repeat(3);
            for device in &mut s.devices {
                device.name = long.clone();
            }
            asking = Some(Asking::Remove(Removal::new(
                id(PHONE),
                "web",
                lost(&s, &id(PHONE)),
            )));
        }
        "long-text" => {
            let huge = "Somebody pasted a whole log file here.\n".repeat(87_000);
            s.transfers.insert(0, transfer(21, 30, Some(&huge), &[]));
        }
        "settings" => page = Open::Settings,
        "settings-old-server" => {
            page = Open::Settings;
            s.sending = Sending::default();
        }
        "defaults" => {
            page = Open::Settings;
            s.devices[0].default_destination = Some(id(LAPTOP));
            s.sending.needs_online = true;
        }
        "shortcut" => {
            page = Open::Settings;
            shortcut = Shortcut::Refused(Refused::Taken);
        }
        "shortcut-f-key" => {
            page = Open::Settings;
            shortcut = Shortcut::Works("F9".into());
        }
        "limits" => {
            page = Open::Settings;
            s.settings.limits = Limits {
                up: Some(5 << 20),
                down: None,
            };
            s.settings.direct = false;
        }
        "send" | "quick" => page = Open::Send,
        "send-full" | "quick-full" => {
            page = Open::Send;
            draft = written();
        }
        "send-many" | "quick-many" => {
            page = Open::Send;
            let photo = |n: u64| attached(&format!("IMG_{n:04}.HEIC"), 2_100_000 + n * 977);
            draft.files = (1..=1000).map(photo).collect();
            draft.tags = (1..=20).map(|n| format!("Trip day {n}")).collect();
        }
        "send-choose" | "quick-choose" => {
            page = Open::Send;
            s.sending.default_destination = None;
            draft.text = "Which one gets this?".into();
        }
        "send-asleep" | "quick-asleep" => {
            page = Open::Send;
            draft.to = Some(id(TABLET));
        }
        "send-offline" => {
            page = Open::Send;
            s.connection = Connection::Offline;
            draft = written();
        }
        "send-not-kept" | "quick-not-kept" => {
            page = Open::Send;
            s.sending.needs_online = true;
            draft = written();
            draft.to = Some(id(LAPTOP));
        }
        "send-large" => {
            page = Open::Send;
            s.devices[1].max_file_bytes = Some(2 << 30);
            draft = written();
            draft
                .files
                .push(attached("holiday, all of it.mov", 9_700_000_000));
        }
        "send-direct" | "quick-direct" => {
            page = Open::Send;
            draft = written();
            draft.files = vec![attached("holiday, all of it.mov", 9_700_000_000)];
        }
        "send-gone" | "quick-gone" => {
            page = Open::Send;
            draft = written();
            draft.files[1].found = Found::Gone;
        }
        "send-alone" | "quick-alone" => {
            page = Open::Send;
            s.devices.truncate(1);
        }
        "send-long" | "quick-long" => {
            page = Open::Send;
            let long = "A name that somebody typed without thinking of small windows ".repeat(3);
            for device in &mut s.devices {
                device.name = long.clone();
            }
            draft.text = format!("{long}\n").repeat(30);
            draft.files = (0..8)
                .map(|n| attached(&format!("{n} {long}.pdf"), 81_000))
                .collect();
            draft.tags = vec!["A tag as long as a tag can be, which is 50 letters".into()];
            draft.to = Some(id(LAPTOP));
        }
        "sent" => {
            page = Open::Sent;
            s.transfers = sent();
        }
        "on-the-way" => {
            page = Open::Sent;
            s.transfers = on_the_way();
        }
        "redirect" | "redirect-one" => {
            page = Open::Sent;
            s.transfers = sent();
            let mut to = None;
            if scene == "redirect-one" {
                s.devices.retain(|d| d.id != id(TABLET));
                to = Some(id(PHONE));
            }
            let transfer = id(32);
            asking = Some(Asking::Redirect { transfer, to });
        }
        "sent-over" => {
            page = Open::Sent;
            s.transfers = not_delivered();
        }
        "sent-long" => {
            page = Open::Sent;
            let long = "A name that somebody typed without thinking of small windows ".repeat(3);
            s.transfers = sent();
            for transfer in &mut s.transfers {
                transfer.peer_name = long.clone();
                for file in &mut transfer.files {
                    file.name = format!("{long}.pdf");
                }
            }
        }
        "sent-empty" => page = Open::Sent,
        "details-moving" => {
            s.transfers.insert(0, receiving(0.64));
            wanted = Some((Direction::Incoming, id(20)));
        }
        "details-sent" | "details-stuck" | "details-went" => {
            page = Open::Sent;
            s.transfers = sent();
            shows_transfer = scene == "details-went";
            let number = if scene == "details-stuck" { 33 } else { 34 };
            wanted = Some((Direction::Outgoing, id(number)));
        }
        "redirect-again" => {
            page = Open::Sent;
            redirected_offline(&mut s);
            let (transfer, to) = (id(62), Some(id(TABLET)));
            asking = Some(Asking::Redirect { transfer, to });
        }
        "details-redirected" => {
            page = Open::Sent;
            redirected_offline(&mut s);
            wanted = Some((Direction::Outgoing, id(62)));
        }
        "sent-direct" | "details-direct" | "details-direct-off" => {
            page = Open::Sent;
            s.transfers = on_the_way();
            let waiting = s.transfers.iter_mut().find(|t| t.id == id(64)).unwrap();
            waiting.trouble = Some(Trouble::NoDirect);
            waiting.total_bytes = 9_700_000_000;
            waiting.files[0].size = 9_700_000_000;
            s.settings.direct = scene != "details-direct-off";
            if scene != "sent-direct" {
                wanted = Some((Direction::Outgoing, id(64)));
            }
        }
        "details-paused" | "details-waiting" | "details-transfer" => {
            page = Open::Sent;
            s.transfers = on_the_way();
            shows_transfer = scene == "details-transfer";
            let number = match scene {
                "details-paused" => 61,
                "details-waiting" => 62,
                _ => 60,
            };
            wanted = Some((Direction::Outgoing, id(number)));
        }
        _ if scene.starts_with("details-") => {
            let number = match &scene["details-".len()..] {
                "photos" => 40,
                "photo" => 43,
                "video" => 41,
                "both" => 10,
                "message" => 13,
                "link" => 11,
                "papers" => 50,
                "missing" => 47,
                "program" => 49,
                "failed" => 14,
                _ => return false,
            };
            wanted = Some((Direction::Incoming, id(number)));
        }
        "tags" => page = Open::Tags,
        "tags-none" => {
            page = Open::Tags;
            s.transfers.clear();
        }
        "tag-new" => {
            page = Open::Tags;
            asking = Some(Asking::NewTag);
        }
        "tag-rename" => {
            page = Open::Tags;
            asking = Some(Asking::RenameTag(id(library::HOLIDAY)));
        }
        "tag-merge" => {
            page = Open::Tags;
            asking = Some(Asking::MergeTag {
                tag: id(library::RECIPES),
                into: id(library::HOLIDAY),
            });
        }
        "tag-delete" => {
            page = Open::Tags;
            asking = Some(Asking::DeleteTag(id(library::HOLIDAY)));
        }
        "forget" => removing = Some((vec![12], Asking::Forget)),
        "forget-many" => removing = Some((vec![12, 13, 40], Asking::Forget)),
        "forget-sent" => {
            page = Open::Sent;
            s.transfers = sent();
            removing = Some((vec![34], Asking::Forget));
        }
        "delete" => removing = Some((vec![41], Asking::Delete)),
        "delete-both" => removing = Some((vec![10], Asking::Delete)),
        "delete-message" => removing = Some((vec![13], Asking::Delete)),
        "delete-many" => removing = Some((vec![40, 41, 13], Asking::Delete)),
        "keeps" => {
            page = Open::Settings;
            asking = Some(Asking::Keeps(90));
        }
        "sign-out" => {
            page = Open::Settings;
            draft = written();
            asking = Some(Asking::SignOut);
        }
        "update" => {
            page = Open::Settings;
            startup = Startup::TurnedOffInWindows;
            update = Update::Ready(Ready::pretend("0.3.0"));
        }
        "password" => {
            page = Open::Settings;
            asking = Some(Asking::ChangePassword);
        }
        "quit" | "install" => {
            s.transfers.insert(0, sending(0.64));
            asking = Some(if scene == "quit" {
                Asking::Quit
            } else {
                Asking::Install
            });
        }
        "broken" => {
            broken = Some("Another program is using Plop's data. Close it, then try again.".into());
        }
        _ => return false,
    }
    plop.preferences.set_up = set_up;
    plop.preferences.view = view;
    plop.preferences.shows_transfer = shows_transfer;
    plop.update = update;
    plop.startup = startup;
    plop.broken = broken;
    plop.shortcut = shortcut;
    plop.outbox = Outbox::new(Drafts {
        account: Some(id(9)),
        page: draft.clone(),
        quick: draft,
    });
    plop.message = None;
    plop.go_to(page, cx);
    plop.wanted = wanted;
    plop.show_scene(s, cx);
    plop.ask(asking, cx);
    if let Some((items, asking)) = removing {
        let items = items.into_iter().map(id).collect();
        let direction = match page {
            Open::Sent => Direction::Outgoing,
            _ => Direction::Incoming,
        };
        plop.ask_about(items, direction, asking, cx);
    }
    true
}

/// The fake engine: it answers commands the way the real one would, only faster.
pub struct Demo {
    state: Arc<Mutex<(Snapshot, Library)>>,
    sender: UnboundedSender<Event>,
    executor: BackgroundExecutor,
}

impl Demo {
    pub fn new(executor: &BackgroundExecutor) -> (Self, Events) {
        let (sender, events) = unbounded();
        let state = Arc::new(Mutex::new((signed_out(None), Library::default())));
        let executor = executor.clone();
        let demo = Self {
            state,
            sender,
            executor,
        };
        (demo, events)
    }

    /// Answers a reader at once.
    fn read<T: Send + 'static>(&self, read: impl FnOnce(&Library) -> T) -> Answers<T> {
        let found = read(&self.state.lock().unwrap().1);
        async { Ok(found) }.boxed()
    }

    fn change(&self, after: u64, change: impl FnOnce(&mut Snapshot) + Send + 'static) {
        self.tell(after, None, change);
    }

    fn tell(
        &self,
        after: u64,
        notice: Option<Notice>,
        change: impl FnOnce(&mut Snapshot) + Send + 'static,
    ) {
        let state = self.state.clone();
        let sender = self.sender.clone();
        let wait = self.executor.timer(Duration::from_millis(after));
        let change = async move {
            wait.await;
            let mut state = state.lock().unwrap();
            let (snapshot, library) = &mut *state;
            change(snapshot);
            library.follow(snapshot);
            let _ = sender.unbounded_send(Event::Everything(Box::new(snapshot.clone())));
            if let Some(notice) = notice {
                let _ = sender.unbounded_send(Event::Notice(notice));
            }
        };
        self.executor.spawn(change).detach();
    }

    /// Changes something that's on its way, soon.
    fn change_transfer(&self, id: Id, change: impl Fn(&mut Transfer) + Send + 'static) {
        self.change(100, move |s| {
            s.transfers
                .iter_mut()
                .filter(|t| t.id == id)
                .for_each(change);
        });
    }

    /// Puts a new transfer in the place of one that's on its way.
    fn redirect(&self, old: Id, to: Id) -> Result<Reply, Problem> {
        let mut state = self.state.lock().unwrap();
        let (snapshot, library) = &mut *state;
        let known = snapshot.transfers.iter_mut().find(|t| t.id == old);
        let Some(known) = known.filter(|t| !t.state.is_finished()) else {
            return Err(Problem {
                kind: ProblemKind::Delivered,
                message: "It was received already.".into(),
            });
        };
        if snapshot.connection != Connection::Online {
            known.redirect_to = Some(to).filter(|to| *to != known.peer);
            let changed = Event::Transfer(Box::new(known.clone()));
            let _ = self.sender.unbounded_send(changed);
            return Ok(Reply::Done);
        }
        let mut new = known.clone();
        new.id = id(SENT.fetch_add(1, Ordering::Relaxed));
        (new.peer, new.redirect_to) = (to, None);
        new.peer_name = crate::present::device_name(snapshot, &to);
        let reply = Reply::Sending(new.id);
        let new = Box::new(new);
        let replaced = Event::Replaced { old, new };
        snapshot.apply(&replaced);
        library.follow(snapshot);
        let _ = self.sender.unbounded_send(replaced);
        Ok(reply)
    }

    /// Plays a transfer from its start to its delivery.
    fn send(&self, mut new: Transfer, to: Id, tags: Vec<String>, files: Vec<PathBuf>) {
        const STEPS: u64 = 20;
        let size = |path: &PathBuf| std::fs::metadata(path).map_or(1_000_000, |found| found.len());
        new.files = files
            .into_iter()
            .map(|path| TransferFile {
                name: crate::present::file_name(&path),
                size: size(&path),
                done_bytes: 0,
                path: Some(path),
            })
            .collect();
        new.total_bytes = new.files.iter().map(|f| f.size).sum();
        new.done_bytes = 0;
        new.tags = tags;
        new.peer = to;
        new.state = TransferState::Sending;
        new.stage = Some(Stage::Preparing);
        new.finished_at = None;
        let transfer = new.id;
        self.change(0, move |s| {
            let peer = s.devices.iter().find(|d| d.id == to);
            new.peer_name = peer.map(|d| d.name.clone()).unwrap_or_default();
            s.transfers.insert(0, new);
        });
        let change = |after, change: fn(&mut Transfer, u64), step| {
            self.change(after, move |s| {
                let mut transfers = s.transfers.iter_mut();
                if let Some(t) = transfers.find(|t| t.id == transfer && !t.state.is_finished()) {
                    change(t, step);
                }
            });
        };
        for step in 1..=STEPS {
            let progress = |t: &mut Transfer, step| {
                if t.stage == Some(Stage::Paused) {
                    return;
                }
                t.done_bytes = t.total_bytes / STEPS * step;
                for file in &mut t.files {
                    file.done_bytes = file.size / STEPS * step;
                }
                t.stage = Some(Stage::Moving);
                t.route = Some(TransferRoute::Direct);
                t.bytes_per_second = Some(t.total_bytes / 4);
                t.seconds_left = Some((STEPS - step) / 5);
            };
            change(1000 + 200 * step, progress, step);
        }
        let deliver = |t: &mut Transfer, _| {
            t.done_bytes = t.total_bytes;
            t.state = TransferState::Delivered;
            t.finished_at = Some(now());
            t.stage = None;
        };
        change(1200 + 200 * (STEPS + 1), deliver, 0);
    }

    fn sign_in(&self, password: &str, to: Snapshot) -> Result<Reply, Problem> {
        if password == "wrong" {
            return Err(Problem {
                kind: ProblemKind::Server("forbidden".into()),
                message: "Server: forbidden".into(),
            });
        }
        let first = matches!(to.account, Account::Ready(_));
        self.change(0, move |s| *s = to);
        if !first {
            self.change(3000, |s| {
                s.comparison = Some(comparison(PHONE, "iPhone", false));
            });
        }
        Ok(Reply::Done)
    }

    fn carry_out(&self, command: Command) -> Result<Reply, Problem> {
        let done = self.state.lock().unwrap().1.carry_out(&command);
        if let Some((reply, changed)) = done {
            if changed.library != LibraryChange::default() {
                let _ = self.sender.unbounded_send(Event::Library(changed.library));
            }
            if changed.tags {
                let _ = self.sender.unbounded_send(Event::Tags);
            }
            return reply;
        }
        match command {
            Command::SignIn { password, .. } => return self.sign_in(&password.0, waiting()),
            Command::Register { password, .. } | Command::ResetPassword { password, .. } => {
                let mut alone = ready();
                alone.transfers.clear();
                alone.devices.truncate(1);
                return self.sign_in(&password.0, alone);
            }
            Command::SignOut | Command::Leave => self.change(300, |s| *s = signed_out(None)),
            Command::Connect => {
                self.change(0, |s| s.connection = Connection::Connecting);
                self.change(900, |s| s.connection = Connection::Online);
            }
            Command::Invite => self.change(300, |s| s.invite = Some(invite())),
            Command::CancelInvite => self.change(0, |s| s.invite = None),
            Command::Compare { device } => {
                self.change(0, move |s| {
                    let mut started = comparison(NEW, "Work laptop", false);
                    started.device = device;
                    started.number = None;
                    s.comparison = Some(started);
                });
                self.change(900, |s| {
                    if let Some(comparison) = &mut s.comparison {
                        comparison.number = Some("493 201".into());
                    }
                });
            }
            Command::NumbersMatch => {
                self.change(0, |s| {
                    if let Some(comparison) = &mut s.comparison {
                        comparison.confirmed = true;
                    }
                });
                let paired = Notice::Paired {
                    device: id(NEW),
                    name: "Work laptop".into(),
                };
                self.tell(1500, Some(paired), |s| {
                    let Some(done) = s.comparison.take() else {
                        return;
                    };
                    if let Account::Waiting(_) = s.account {
                        *s = ready();
                    }
                    for device in s.devices.iter_mut().filter(|d| d.id == done.device) {
                        device.waiting = false;
                        device.trusted = true;
                        device.approved_by = vec![id(THIS)];
                    }
                });
            }
            Command::NumbersDiffer | Command::Reject { .. } => self.change(200, |s| {
                s.comparison = None;
                s.devices.retain(|d| !d.waiting);
            }),
            Command::PlanRevoke { device } => {
                let state = self.state.lock().unwrap();
                return Ok(Reply::WouldLose(lost(&state.0, &device)));
            }
            Command::Revoke { device, remove, .. } => self.change(300, move |s| {
                s.devices
                    .retain(|d| d.id != device && !remove.contains(&d.id));
            }),
            Command::Rename { device, name } => self.change(200, move |s| {
                if let Some(renamed) = s.devices.iter_mut().find(|d| d.id == device) {
                    renamed.name = name;
                }
            }),
            Command::Decline { transfer } => self.change(100, move |s| {
                for t in s.transfers.iter_mut().filter(|t| t.id == transfer) {
                    t.state = TransferState::Declined;
                }
            }),
            Command::Send {
                to,
                text,
                tags,
                files,
            } => {
                let number = SENT.fetch_add(1, Ordering::Relaxed);
                self.send(outgoing(number, 0, text.as_deref(), &[]), to, tags, files);
                return Ok(Reply::Sending(id(number)));
            }
            Command::SendAgain { transfer } => {
                let number = SENT.fetch_add(1, Ordering::Relaxed);
                let known = self.state.lock().unwrap().0.transfers.clone();
                if let Some(again) = known.into_iter().find(|t| t.id == transfer) {
                    let files = again.files.iter().filter_map(|f| f.path.clone()).collect();
                    let new = outgoing(number, 0, again.text.as_deref(), &[]);
                    self.send(new, again.peer, again.tags, files);
                }
            }
            Command::Cancel { transfer } => self.change(100, move |s| {
                for t in s.transfers.iter_mut().filter(|t| t.id == transfer) {
                    t.state = TransferState::Canceled;
                    t.finished_at = Some(now());
                }
            }),
            Command::SetDeviceDefault { device, to } => self.change(200, move |s| {
                for d in s.devices.iter_mut().filter(|d| d.id == device) {
                    d.default_destination = to;
                }
            }),
            Command::SetAccountDefault { to } => {
                self.change(200, move |s| s.sending.default_destination = to);
            }
            Command::Retry { transfer } => self.change(100, move |s| {
                for t in s.transfers.iter_mut().filter(|t| t.id == transfer) {
                    t.trouble = None;
                }
            }),
            Command::Pause { transfer } => {
                self.change_transfer(transfer, |t| t.stage = Some(Stage::Paused));
            }
            Command::Resume { transfer } => {
                self.change_transfer(transfer, |t| t.stage = Some(Stage::Moving));
            }
            Command::Redirect { transfer, to } => return self.redirect(transfer, to),
            Command::SetLimits { up, down } => {
                self.change(0, move |s| s.settings.limits = Limits { up, down });
            }
            Command::SetDirect { on } => self.change(0, move |s| s.settings.direct = on),
            Command::SetReceiveFolder { folder } => {
                self.change(0, |s| s.settings.receive_folder = folder);
            }
            Command::SetLibraryKeeps { days } => {
                self.change(0, move |s| s.settings.library_keeps = days);
            }
            _ => {}
        }
        Ok(Reply::Done)
    }
}

impl Engine for Demo {
    fn run(&self, command: Command) -> Answer {
        let answer = self.carry_out(command);
        async move { answer }.boxed()
    }

    fn page(&self, query: Query, after: Option<Cursor>, most: usize) -> Answers<Page> {
        self.read(|library| library.page(&query, after, most))
    }

    fn days(&self, query: Query) -> Answers<Vec<Day>> {
        self.read(|library| library.days(&query))
    }

    fn choices(&self) -> Answers<Choices> {
        self.read(Library::choices)
    }

    fn item(&self, id: Id) -> Answers<Option<ItemDetails>> {
        self.read(|library| library.item(id))
    }

    fn missing_files(&self, items: Vec<Id>) -> Answers<Vec<MissingFile>> {
        self.read(|library| library.missing_files(&items))
    }

    fn tags(&self) -> Answers<Vec<Tag>> {
        self.read(Library::tags)
    }

    fn quick_tags(&self) -> Answers<Vec<Tag>> {
        self.read(|library| library.suggest_tags(""))
    }

    fn suggest_tags(&self, typed: String) -> Answers<Vec<Tag>> {
        self.read(|library| library.suggest_tags(&typed))
    }

    fn show(&self, snapshot: Snapshot) {
        let library = Library::of(&snapshot);
        *self.state.lock().unwrap() = (snapshot, library);
    }
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// When something arrived. Tests count back from the end of today, so the same things are from
/// today whatever time it is.
fn arrived(ago: i64) -> i64 {
    let from = match cfg!(test) {
        true => jiff::ZonedDateTime::now()
            .end_of_day()
            .map(|end| end.timestamp().as_second()),
        false => Ok(now()),
    };
    from.expect("today has an end") - ago
}

fn id(number: u8) -> Id {
    let mut bytes = [number.wrapping_mul(57); 16];
    bytes[1] = number.wrapping_mul(23);
    bytes[3] = number;
    Id::from_slice(&bytes).expect("an ID has 16 bytes")
}

fn device(number: u8, name: &str, kind: &str, platform: &str) -> Device {
    Device {
        id: id(number),
        name: name.into(),
        kind: kind.into(),
        platform: platform.into(),
        this_device: number == THIS,
        trusted: true,
        waiting: false,
        online: number != LAPTOP && number != TABLET,
        push: number == TABLET,
        can_receive: true,
        max_file_bytes: None,
        direct: true,
        keys_refused: false,
        approved_by: match number {
            THIS => vec![],
            PHONE => vec![id(THIS)],
            _ => vec![id(PHONE)],
        },
        default_destination: None,
        last_seen_at: Some(now() - 26 * 3600),
    }
}

fn joining() -> Device {
    Device {
        trusted: false,
        waiting: true,
        approved_by: vec![],
        ..device(NEW, "Work laptop", "desktop", "windows")
    }
}

fn signed_in() -> SignedIn {
    SignedIn {
        server: "https://plop.example.com/".into(),
        username: "sam".into(),
        account: id(9),
        device: id(THIS),
        device_name: "Desk PC".into(),
    }
}

fn signed_out(why: Option<SignedOut>) -> Snapshot {
    Snapshot {
        account: Account::SignedOut { why },
        connection: Connection::Offline,
        devices: vec![],
        invite: None,
        comparison: None,
        transfers: vec![],
        sending: Sending::default(),
        settings: Settings {
            receive_folder: r"C:\Users\Sam\Documents\Plop".into(),
            library_keeps: None,
            limits: Default::default(),
            direct: true,
        },
        database_problem: None,
    }
}

fn waiting() -> Snapshot {
    Snapshot {
        account: Account::Waiting(signed_in()),
        connection: Connection::Online,
        ..signed_out(None)
    }
}

fn comparison(device: u8, name: &str, confirmed: bool) -> Comparison {
    Comparison {
        device: id(device),
        name: name.into(),
        number: Some("493 201".into()),
        confirmed,
    }
}

fn invite() -> Invite {
    let link = "https://plop.example.com/phone#1.AAAAAAAAAAAAAAAAAAAAAA.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA.AAAAAAAAAAAAAAAAAAAAAA";
    Invite {
        link: Private(link.into()),
        code: Private("K7QM-4XWT".into()),
        expires_at: now() + 600,
    }
}

fn lost(snapshot: &Snapshot, device: &Id) -> Vec<LostDevice> {
    let approved = |d: &&Device| d.approved_by == [*device];
    snapshot
        .devices
        .iter()
        .filter(approved)
        .map(|d| LostDevice {
            id: d.id,
            name: d.name.clone(),
            kind: d.kind.clone(),
            approved_by: d.approved_by.clone(),
        })
        .collect()
}

fn transfer(number: u8, ago: i64, text: Option<&str>, files: &[(&str, u64)]) -> Transfer {
    let total = files.iter().map(|(_, size)| size).sum();
    Transfer {
        id: id(number),
        direction: Direction::Incoming,
        peer: id(PHONE),
        peer_name: "iPhone".into(),
        state: TransferState::Delivered,
        reason: None,
        trouble: None,
        text: text.map(str::to_owned),
        tags: vec![],
        files: files
            .iter()
            .map(|(name, size)| TransferFile {
                name: (*name).into(),
                size: *size,
                done_bytes: *size,
                path: None,
            })
            .collect(),
        total_bytes: total,
        done_bytes: total,
        stage: None,
        bytes_per_second: None,
        seconds_left: None,
        saved_bytes: 0,
        retries: 0,
        route: None,
        redirect_to: None,
        also_received_by: vec![],
        folder: Some(r"C:\Users\Sam\Documents\Plop".into()),
        added_at: arrived(ago),
        finished_at: Some(arrived(ago)),
        expires_at: None,
    }
}

/// Gives a transfer's files the demo's pictures, one after the other.
fn showing(mut transfer: Transfer, pictures: &[&str]) -> Transfer {
    let folder = pictures::folder();
    for (file, picture) in transfer.files.iter_mut().zip(pictures) {
        file.path = Some(folder.join(picture));
    }
    transfer
}

/// So many photos, as a phone names them.
fn photos(number: u8, ago: i64, count: usize, pictures: &[&str]) -> Transfer {
    let names: Vec<String> = (0..count)
        .map(|n| format!("IMG_{}.HEIC", 2041 + n))
        .collect();
    let files: Vec<(&str, u64)> = names.iter().map(|name| (&name[..], 2_300_000)).collect();
    let pictures: Vec<&str> = pictures.iter().cycle().take(count).copied().collect();
    showing(transfer(number, ago, None, &files), &pictures)
}

/// A library of several years.
fn many(count: u32) -> Vec<Transfer> {
    let kinds = received().into_iter();
    let kinds: Vec<_> = kinds
        .filter(|t| t.state == TransferState::Delivered)
        .collect();
    let mut ago = 60;
    (0..count)
        .zip(kinds.iter().cycle())
        .map(|(number, kind)| {
            ago += i64::from(number * 7919 % 21_600);
            let mut bytes = [0; 16];
            bytes[..4].copy_from_slice(&number.to_be_bytes());
            Transfer {
                id: Id::from_slice(&bytes).expect("an ID has 16 bytes"),
                added_at: arrived(ago),
                finished_at: Some(arrived(ago)),
                ..kind.clone()
            }
        })
        .collect()
}

fn receiving(part: f64) -> Transfer {
    let arriving = transfer(20, 5, None, &[("beach-day.mov", 2_400_000_000)]);
    moving(arriving, part)
}

/// A transfer of which this much has moved, one file after the other.
fn moving(mut transfer: Transfer, part: f64) -> Transfer {
    const RATE: u64 = 24_800_000;
    transfer.state = match transfer.direction {
        Direction::Incoming => TransferState::Receiving,
        Direction::Outgoing => TransferState::Sending,
    };
    transfer.stage = Some(Stage::Moving);
    transfer.finished_at = None;
    transfer.done_bytes = (transfer.total_bytes as f64 * part) as u64;
    let mut left = transfer.done_bytes;
    for file in &mut transfer.files {
        file.done_bytes = left.min(file.size);
        left -= file.done_bytes;
    }
    transfer.bytes_per_second = Some(RATE);
    transfer.seconds_left = Some((transfer.total_bytes - transfer.done_bytes) / RATE);
    transfer.route = Some(TransferRoute::Direct);
    transfer
}

/// The same at a stage where nothing moves.
fn halted(transfer: Transfer, part: f64, stage: Stage) -> Transfer {
    Transfer {
        stage: Some(stage),
        bytes_per_second: None,
        seconds_left: None,
        ..moving(transfer, part)
    }
}

/// Every stage a send goes through.
fn on_the_way() -> Vec<Transfer> {
    let photos = [
        ("IMG_2041.HEIC", 2_100_000),
        ("IMG_2042.HEIC", 2_300_000),
        ("the whole harbor in the morning.mov", 910_000_000),
        ("IMG_2043.HEIC", 1_900_000),
    ];
    let trip = outgoing(60, 100, Some("All of Saturday"), &photos);
    let pictures = ["harbor.jpg", "city.jpg", "film.avi", "meadow.jpg"];
    let mut trip = moving(showing(trip, &pictures), 0.41);
    trip.saved_bytes = 23_000_000;
    trip.retries = 3;
    trip.route = Some(TransferRoute::Both {
        direct_bytes: 290_000_000,
        server_bytes: 61_000_000,
    });
    let film = |number, ago| {
        let film = outgoing(number, ago, None, &[("beach-day.mov", 2_400_000_000)]);
        showing(film, &["film.avi"])
    };
    let slides = |number, ago| {
        let slides = outgoing(number, ago, None, &[("Slides final.pptx", 734_000_000)]);
        showing(slides, &["Slides final.pptx"])
    };
    let mut waiting = halted(slides(62, 900), 1., Stage::WaitingForDevice);
    waiting.state = TransferState::Sent;
    waiting.peer = id(LAPTOP);
    waiting.peer_name = "Kitchen laptop".into();
    waiting.expires_at = Some(now() + 6 * 86_400);
    vec![
        trip,
        halted(film(61, 200), 0.64, Stage::Paused),
        halted(slides(63, 300), 0.12, Stage::Connecting),
        halted(slides(64, 400), 0., Stage::Waiting),
        halted(film(65, 500), 1., Stage::Finishing),
        halted(film(66, 600), 0., Stage::Preparing),
        waiting,
    ]
}

/// Something that goes to another device as soon as that's possible.
fn redirected_offline(s: &mut Snapshot) {
    s.connection = Connection::Offline;
    s.transfers = on_the_way();
    let waiting = s.transfers.iter_mut().find(|t| t.id == id(62)).unwrap();
    waiting.redirect_to = Some(id(TABLET));
    waiting.trouble = Some(Trouble::Offline);
}

fn attached(name: &str, size: u64) -> Attached {
    Attached {
        path: Path::new(r"C:\Users\Sam\Pictures").join(name),
        found: Found::File { size },
    }
}

fn written() -> Draft {
    Draft {
        to: None,
        text: "The pancakes from Sunday.\nThe recipe is in the PDF, but use less sugar.".into(),
        tags: vec!["recipes".into(), "sunday".into()],
        files: vec![
            attached("pancakes.jpg", 3_250_000),
            attached("blueberries on top.jpg", 2_870_000),
            attached("recipe.pdf", 246_000),
        ],
    }
}

fn outgoing(number: u8, ago: i64, text: Option<&str>, files: &[(&str, u64)]) -> Transfer {
    let mut transfer = transfer(number, ago, text, files);
    transfer.direction = Direction::Outgoing;
    transfer.folder = None;
    for file in &mut transfer.files {
        file.path = Some(Path::new(r"C:\Users\Sam\Pictures").join(&file.name));
    }
    transfer
}

fn sending(part: f64) -> Transfer {
    let film = outgoing(30, 40, None, &[("beach-day.mov", 2_400_000_000)]);
    moving(showing(film, &["film.avi"]), part)
}

fn sent() -> Vec<Transfer> {
    let preparing = outgoing(
        31,
        4,
        Some("All of Saturday"),
        &[
            ("IMG_2041.HEIC", 2_100_000),
            ("IMG_2042.HEIC", 2_300_000),
            ("IMG_2043.HEIC", 1_900_000),
        ],
    );
    let preparing = showing(preparing, &["harbor.jpg", "city.jpg", "meadow.jpg"]);
    let preparing = halted(preparing, 0., Stage::Preparing);
    let mut waiting = outgoing(32, 1500, Some("Bring the big pan on Friday"), &[]);
    waiting.state = TransferState::Sent;
    waiting.stage = Some(Stage::WaitingForDevice);
    waiting.finished_at = None;
    waiting.peer = id(LAPTOP);
    waiting.peer_name = "Kitchen laptop".into();
    waiting.expires_at = Some(now() + 6 * 86_400);
    let stuck = outgoing(33, 3000, None, &[("budget.xlsx", 88_000)]);
    let mut stuck = halted(stuck, 0., Stage::Waiting);
    stuck.trouble = Some(Trouble::FileMissing {
        path: r"E:\Papers\budget.xlsx".into(),
    });
    let mut delivered = outgoing(
        34,
        7200,
        Some("The recipe from Sunday"),
        &[("pancakes.jpg", 3_250_000), ("recipe.pdf", 246_000)],
    );
    delivered.tags = vec!["recipes".into(), "sunday".into()];
    delivered.route = Some(TransferRoute::Direct);
    delivered.saved_bytes = 31_000;
    delivered.also_received_by = vec![Recipient {
        id: id(LAPTOP),
        name: "Kitchen laptop".into(),
    }];
    let delivered = showing(delivered, &["pancakes.jpg"]);
    let photo = outgoing(36, 95_000, None, &[("ridge.jpg", 2_700_000)]);
    // Listed by age, so the page has to bring what's under way to the top.
    vec![
        preparing,
        sending(0.64),
        delivered,
        outgoing(35, 90_000, Some("https://example.com/blueberries"), &[]),
        showing(photo, &["ridge.jpg"]),
        waiting,
        stuck,
    ]
}

fn not_delivered() -> Vec<Transfer> {
    let ended = |number, state, reason: Option<&str>| {
        let hours = i64::from(number) - 30;
        let mut over = outgoing(number, hours * 3600, None, &[("tax-2025.zip", 48_000_000)]);
        over.state = state;
        over.reason = reason.map(str::to_owned);
        over
    };
    let mut removed = ended(35, TransferState::Failed, Some("destination_revoked"));
    removed.peer = id(77);
    removed.peer_name = "Old phone".into();
    let mut unreached = ended(36, TransferState::Failed, Some("no_direct"));
    unreached.total_bytes = 9_700_000_000;
    unreached.files[0].size = 9_700_000_000;
    vec![
        unreached,
        ended(31, TransferState::Failed, Some("file_changed")),
        ended(32, TransferState::Expired, None),
        ended(33, TransferState::Canceled, None),
        ended(34, TransferState::Declined, None),
        removed,
    ]
}

fn received() -> Vec<Transfer> {
    const DAY: i64 = 24 * 3600;
    let from_laptop = |mut transfer: Transfer| {
        transfer.peer = id(LAPTOP);
        transfer.peer_name = "Kitchen laptop".into();
        transfer
    };
    let mut failed = transfer(14, 2 * DAY + 1200, None, &[("tax-2025.zip", 48_000_000)]);
    failed.state = TransferState::Failed;
    failed.reason = Some("digest_mismatch".into());
    let shopping = "Shopping for the weekend:\n- flour\n- eggs\n- milk\n- blueberries\n- maple syrup\n- butter\n- lemons\n- coffee";
    let papers = [
        ("Slides final.pptx", 34_000_000),
        ("Notes.docx", 61_000),
        ("Numbers.xlsx", 90_000),
    ];
    vec![
        photos(
            40,
            90,
            16,
            &["ridge.jpg", "beach.jpg", "sunset.jpg", "meadow.jpg"],
        ),
        showing(
            transfer(
                10,
                1300,
                Some("The pancakes from Sunday, and how they turned out"),
                &[("pancakes.jpg", 3_250_000), ("recipe.pdf", 246_000)],
            ),
            &["pancakes.jpg", "recipe.pdf"],
        ),
        transfer(
            11,
            1500,
            Some("https://example.com/blueberry-pancakes"),
            &[],
        ),
        transfer(12, 1900, Some("Wi-Fi for guests: blue-harbor-42"), &[]),
        showing(
            transfer(41, 2400, None, &[("beach-day.mov", 184_000_000)]),
            &["film.avi"],
        ),
        showing(
            from_laptop(transfer(42, 2500, None, &[("budget 2027.xlsx", 88_000)])),
            &["Numbers.xlsx"],
        ),
        from_laptop(transfer(13, DAY, Some(shopping), &[])),
        showing(
            transfer(43, DAY + 200, None, &[("IMG_1987.HEIC", 2_900_000)]),
            &["sunset.jpg"],
        ),
        photos(44, DAY + 900, 2, &["night.jpg", "flowers.jpg"]),
        showing(
            from_laptop(transfer(
                45,
                DAY + 1000,
                None,
                &[("Lease signed.pdf", 2_100_000)],
            )),
            &["recipe.pdf"],
        ),
        photos(
            46,
            2 * DAY,
            3,
            &["morning.jpg", "umbrella.jpg", "valley.jpg"],
        ),
        failed,
        showing(
            transfer(47, 3 * DAY, None, &[("IMG_1850.HEIC", 3_100_000)]),
            &["deleted since.jpg"],
        ),
        showing(
            transfer(48, 3 * DAY + 300, None, &[("Voice memo.m4a", 6_300_000)]),
            &["Voice memo.m4a"],
        ),
        from_laptop(transfer(
            49,
            3 * DAY + 600,
            None,
            &[("holiday-photo.jpg.exe", 740_000)],
        )),
        showing(
            from_laptop(transfer(50, 3 * DAY + 900, None, &papers)),
            &["Slides final.pptx", "Notes.docx", "Numbers.xlsx"],
        ),
        showing(
            transfer(51, 400 * DAY, None, &[("IMG_0007.HEIC", 1_900_000)]),
            &["panorama.jpg"],
        ),
    ]
}

fn ready() -> Snapshot {
    Snapshot {
        account: Account::Ready(signed_in()),
        connection: Connection::Online,
        devices: vec![
            device(THIS, "Desk PC", "desktop", "windows"),
            device(PHONE, "iPhone", "web", "ios"),
            device(LAPTOP, "Kitchen laptop", "desktop", "windows"),
            device(TABLET, "Tablet", "web", "android"),
        ],
        transfers: received(),
        sending: Sending {
            has_defaults: true,
            can_keep_received: true,
            most_bytes: Some(1000 << 20),
            most_directly: Some(10 << 30),
            default_destination: Some(id(PHONE)),
            ..Sending::default()
        },
        ..signed_out(None)
    }
}
