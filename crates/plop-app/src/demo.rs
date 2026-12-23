//! Every state of Plop without a server, for looking at the screens: `plop --demo received`.
//! Other scenes are shown by sending `scene <name>` to the running demo.

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures::FutureExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::Context;
use plop_core::{
    Account, Command, Comparison, Connection, Device, Direction, Event, Id, Invite, LostDevice,
    Notice, Private, Problem, ProblemKind, Reply, Sending, Settings, SignedIn, SignedOut, Snapshot,
    Transfer, TransferFile, TransferState, Trouble,
};
use plop_os::startup::Startup;

use crate::app::{Asking, Page, Plop};
use crate::engine::{Answer, Engine};
use crate::removal::{Choice, Removal};
use crate::updates::{Ready, Update};

const THIS: u8 = 1;
const PHONE: u8 = 2;
const LAPTOP: u8 = 3;
const TABLET: u8 = 4;
const NEW: u8 = 5;

pub fn start(scene: Option<&str>, plop: &mut Plop, cx: &mut Context<Plop>) {
    let (sender, events) = unbounded();
    let demo = Demo {
        snapshot: Arc::new(Mutex::new(signed_out(None))),
        sender,
    };
    plop.is_demo = true;
    plop.use_engine(Rc::new(demo), events, cx);
    if !show(scene.unwrap_or("welcome"), plop, cx) {
        show("welcome", plop, cx);
    }
}

/// Answers a line from another process. False if it isn't a scene.
pub fn answer(line: &str, plop: &mut Plop, cx: &mut Context<Plop>) -> bool {
    plop.is_demo
        && line
            .strip_prefix("scene ")
            .is_some_and(|scene| show(scene, plop, cx))
}

pub fn show(scene: &str, plop: &mut Plop, cx: &mut Context<Plop>) -> bool {
    let mut page = Page::Received;
    let mut asking = None;
    let mut set_up = true;
    let mut update = Update::UpToDate;
    let mut startup = Startup::On;
    let mut broken = None;
    let mut s = ready();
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
        "devices" => page = Page::Devices,
        "invite" => {
            page = Page::Devices;
            s.invite = Some(invite());
        }
        "joining" => {
            page = Page::Devices;
            s.devices.push(joining());
        }
        "compare" => {
            page = Page::Devices;
            s.devices.push(joining());
            s.comparison = Some(comparison(NEW, "Work laptop", false));
        }
        "remove" => {
            page = Page::Devices;
            let mut removal = Removal::new(id(PHONE), lost(&s, &id(PHONE)));
            removal.choose(&id(LAPTOP), Choice::Keep);
            asking = Some(Asking::Remove(removal));
        }
        "rename" => {
            page = Page::Devices;
            asking = Some(Asking::Rename(id(PHONE)));
        }
        "long-names" => {
            page = Page::Devices;
            let long = "A name that somebody typed without thinking of small windows ".repeat(3);
            for device in &mut s.devices {
                device.name = long.clone();
            }
            asking = Some(Asking::Remove(Removal::new(
                id(PHONE),
                lost(&s, &id(PHONE)),
            )));
        }
        "long-text" => {
            let huge = "Somebody pasted a whole log file here.\n".repeat(87_000);
            s.transfers.insert(0, transfer(21, 30, Some(&huge), &[]));
        }
        "settings" => page = Page::Settings,
        "update" => {
            page = Page::Settings;
            startup = Startup::TurnedOffInWindows;
            update = Update::Ready(Ready::pretend("0.2.0"));
        }
        "password" => {
            page = Page::Settings;
            asking = Some(Asking::ChangePassword);
        }
        "quit" | "install" => {
            s.transfers.insert(0, receiving(0.64));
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
    plop.update = update;
    plop.startup = startup;
    plop.broken = broken;
    plop.message = None;
    plop.go_to(page, cx);
    plop.show_scene(s, cx);
    plop.ask(asking, cx);
    true
}

/// The fake engine: it answers commands the way the real one would, only faster.
pub struct Demo {
    snapshot: Arc<Mutex<Snapshot>>,
    sender: UnboundedSender<Event>,
}

impl Demo {
    fn change(&self, after: u64, change: impl FnOnce(&mut Snapshot) + Send + 'static) {
        self.tell(after, None, change);
    }

    fn tell(
        &self,
        after: u64,
        notice: Option<Notice>,
        change: impl FnOnce(&mut Snapshot) + Send + 'static,
    ) {
        let snapshot = self.snapshot.clone();
        let sender = self.sender.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(after));
            let mut snapshot = snapshot.lock().unwrap();
            change(&mut snapshot);
            let _ = sender.unbounded_send(Event::Everything(Box::new(snapshot.clone())));
            if let Some(notice) = notice {
                let _ = sender.unbounded_send(Event::Notice(notice));
            }
        });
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
                let snapshot = self.snapshot.lock().unwrap();
                return Ok(Reply::WouldLose(lost(&snapshot, &device)));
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
            Command::Retry { transfer } => self.change(100, move |s| {
                for t in s.transfers.iter_mut().filter(|t| t.id == transfer) {
                    t.trouble = None;
                }
            }),
            Command::SetReceiveFolder { folder } => {
                self.change(0, |s| s.settings.receive_folder = folder);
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

    fn show(&self, snapshot: Snapshot) {
        self.change(0, |s| *s = snapshot);
    }
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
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
                path: None,
            })
            .collect(),
        total_bytes: total,
        done_bytes: total,
        folder: Some(r"C:\Users\Sam\Documents\Plop".into()),
        added_at: now() - ago,
        finished_at: Some(now() - ago),
        expires_at: None,
    }
}

fn receiving(part: f64) -> Transfer {
    let mut arriving = transfer(20, 5, None, &[("beach-day.mov", 2_400_000_000)]);
    arriving.state = TransferState::Receiving;
    arriving.finished_at = None;
    arriving.done_bytes = (arriving.total_bytes as f64 * part) as u64;
    arriving
}

fn ready() -> Snapshot {
    let mut failed = transfer(14, 30 * 3600, None, &[("tax-2025.zip", 48_000_000)]);
    failed.state = TransferState::Failed;
    failed.reason = Some("digest_mismatch".into());
    let mut from_laptop = transfer(
        13,
        27 * 3600,
        Some(
            "Shopping for the weekend:\n- flour\n- eggs\n- milk\n- blueberries\n- maple syrup\n- butter\n- lemons\n- coffee",
        ),
        &[],
    );
    from_laptop.peer_name = "Kitchen laptop".into();
    Snapshot {
        account: Account::Ready(signed_in()),
        connection: Connection::Online,
        devices: vec![
            device(THIS, "Desk PC", "desktop", "windows"),
            device(PHONE, "iPhone", "web", "ios"),
            device(LAPTOP, "Kitchen laptop", "desktop", "windows"),
            device(TABLET, "Tablet", "web", "android"),
        ],
        transfers: vec![
            transfer(
                10,
                90,
                Some("The pancakes from Sunday, and how they turned out"),
                &[("pancakes.jpg", 3_250_000), ("recipe.pdf", 246_000)],
            ),
            transfer(
                11,
                1500,
                Some("https://example.com/blueberry-pancakes"),
                &[],
            ),
            transfer(12, 5400, Some("Wi-Fi for guests: blue-harbor-42"), &[]),
            from_laptop,
            failed,
        ],
        ..signed_out(None)
    }
}
