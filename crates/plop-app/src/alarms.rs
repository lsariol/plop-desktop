//! What keeps things from arriving, or from being sent, until a person does something. Each is told once, not again
//! while it lasts.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use plop_core::{
    Account, Connection, Direction, Id, SignedOut, Snapshot, Transfer, TransferState, Trouble,
};

use crate::notices::Click;
use crate::present::{self, database_words, file_name, trouble_words};

/// Virus scanners use a new file for seconds. After this, someone has to know.
const LONG_LOCK: Duration = Duration::from_secs(3 * 60);
/// Plop tries again at least every other minute, so a problem not seen for this long is solved.
const SOLVED_AFTER: Duration = Duration::from_secs(3 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The engine couldn't start.
    Broken,
    SignedOut,
    TooOld,
    /// Another copy of Plop took over this PC's place.
    Replaced,
    /// What arrives can't be recorded.
    Database,
    DiskFull,
    FolderMissing,
    FolderForbidden,
    /// Another program has kept a file open for long.
    FileLocked,
    /// A transfer waits for the person for another reason.
    Stuck,
    /// Something this PC sends waits for the person.
    CannotSend,
}

impl Kind {
    /// Names its notification.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Broken => "broken",
            Self::SignedOut => "signed-out",
            Self::TooOld => "too-old",
            Self::Replaced => "replaced",
            Self::Database => "database",
            Self::DiskFull => "disk-full",
            Self::FolderMissing => "folder-missing",
            Self::FolderForbidden => "folder-forbidden",
            Self::FileLocked => "file-locked",
            Self::Stuck => "stuck",
            Self::CannotSend => "cannot-send",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alarm {
    pub kind: Kind,
    pub title: &'static str,
    pub body: String,
    /// Where the person can do something about it.
    pub click: Click,
}

/// What's wrong with Plop as a whole. `set_up` is false until the first-run steps are done.
pub fn current(snapshot: Option<&Snapshot>, broken: Option<&str>, set_up: bool) -> Vec<Alarm> {
    let alarm = |kind, title, body: &str, click| Alarm {
        kind,
        title,
        body: body.to_owned(),
        click,
    };
    if let Some(why) = broken {
        let body = format!("{why} Nothing arrives until then, and Plop keeps trying.");
        return vec![alarm(
            Kind::Broken,
            "Plop couldn't start",
            &body,
            Click::Received,
        )];
    }
    let Some(snapshot) = snapshot.filter(|_| set_up) else {
        return vec![];
    };
    if let Account::SignedOut { why } = snapshot.account {
        let title = match why {
            Some(SignedOut::Removed) => "This PC isn't in your account",
            Some(SignedOut::Expired | SignedOut::KeysLost) => "You were signed out",
            // The person did it, or is in the middle of it.
            Some(SignedOut::TooManyAttempts) | None => return vec![],
        };
        return vec![alarm(
            Kind::SignedOut,
            title,
            "Nothing arrives on this PC until you sign in again.",
            Click::Received,
        )];
    }
    let mut alarms = Vec::new();
    match snapshot.connection {
        Connection::TooOld => alarms.push(alarm(
            Kind::TooOld,
            "Plop needs an update",
            "Nothing arrives on this PC until it's installed.",
            Click::Settings,
        )),
        Connection::Replaced => alarms.push(alarm(
            Kind::Replaced,
            "Plop is open in another copy",
            "Nothing arrives here until you use this one again.",
            Click::Received,
        )),
        _ => {}
    }
    if let Some(why) = &snapshot.database_problem {
        alarms.push(alarm(
            Kind::Database,
            "Plop has a problem with its database",
            &database_words(why),
            Click::Received,
        ));
    }
    alarms
}

/// The kind of problem a transfer has. None if it solves itself.
fn obstacle(direction: Direction, trouble: &Trouble) -> Option<Kind> {
    let kind = match trouble {
        Trouble::DiskFull { .. } => Some(Kind::DiskFull),
        Trouble::FolderMissing { .. } => Some(Kind::FolderMissing),
        Trouble::FolderForbidden { .. } => Some(Kind::FolderForbidden),
        Trouble::FileLocked { .. } => Some(Kind::FileLocked),
        Trouble::FileMissing { .. }
        | Trouble::FileForbidden { .. }
        | Trouble::UntrustedSender
        | Trouble::Other { .. } => Some(Kind::Stuck),
        Trouble::Offline
        | Trouble::ServerBusy
        | Trouble::QuotaFull
        | Trouble::NoDirect
        | Trouble::UnverifiedReceipt => None,
    };
    match direction {
        Direction::Incoming => kind,
        Direction::Outgoing => kind.map(|_| Kind::CannotSend),
    }
}

/// What last kept a transfer from going on. While Plop tries again, the transfer itself shows
/// nothing of it.
struct Obstacle {
    kind: Kind,
    trouble: Trouble,
    since: Instant,
    seen: Instant,
    done_bytes: u64,
}

impl Obstacle {
    /// Another program uses a file, or a virus scanner holds it, which usually is over soon.
    fn may_pass(&self) -> bool {
        matches!(
            self.trouble,
            Trouble::FileLocked { .. } | Trouble::FileForbidden { .. }
        )
    }

    fn alarm(&self) -> Alarm {
        if self.kind == Kind::CannotSend {
            let body = match &self.trouble {
                Trouble::FileLocked { path } => format!(
                    "Plop hasn't been able to read {} for minutes. Close the program that uses it.",
                    file_name(path)
                ),
                Trouble::FileMissing { path } => format!(
                    "{} isn't there any more. Put it back, or cancel sending it.",
                    file_name(path)
                ),
                trouble => trouble_words(trouble),
            };
            return Alarm {
                kind: self.kind,
                title: "Something can't be sent",
                body,
                click: Click::Sent,
            };
        }
        let body = match &self.trouble {
            Trouble::FileLocked { path } => format!(
                "Plop hasn't been able to write {} for minutes. Close the program that uses it, or choose another folder in Settings.",
                file_name(path)
            ),
            trouble => trouble_words(trouble),
        };
        let click = match self.kind {
            Kind::FolderMissing | Kind::FolderForbidden | Kind::FileLocked => Click::Settings,
            _ => Click::Received,
        };
        Alarm {
            kind: self.kind,
            title: "Something can't arrive",
            body,
            click,
        }
    }
}

/// The problems the person was told about.
#[derive(Default)]
pub struct Alarms {
    told: Vec<Kind>,
    obstacles: HashMap<Id, Obstacle>,
}

impl Alarms {
    /// Brings it up to date. Answers what's new, and what is over.
    pub fn follow(
        &mut self,
        snapshot: Option<&Snapshot>,
        broken: Option<&str>,
        set_up: bool,
        now: Instant,
    ) -> (Vec<Alarm>, Vec<Kind>) {
        let mut found = current(snapshot, broken, set_up);
        if let Some(snapshot) = snapshot {
            self.watch(snapshot, now);
            if set_up && broken.is_none() && !is_signed_out(snapshot) {
                let transfers = snapshot.transfers.iter();
                let obstacles = transfers.filter_map(|t| self.obstacles.get(&t.id));
                found.extend(
                    obstacles
                        .filter(|o| !o.may_pass() || now - o.since >= LONG_LOCK)
                        .map(Obstacle::alarm),
                );
            }
        }
        let (over, told) = std::mem::take(&mut self.told)
            .into_iter()
            .partition(|kind| self.is_over(*kind, snapshot, broken.is_some()));
        self.told = told;
        let mut new = Vec::new();
        for alarm in found {
            if !self.told.contains(&alarm.kind) {
                self.told.push(alarm.kind);
                new.push(alarm);
            }
        }
        (new, over)
    }

    pub fn has_long_lock(&self) -> bool {
        self.told.contains(&Kind::FileLocked)
    }

    fn watch(&mut self, snapshot: &Snapshot, now: Instant) {
        let unfinished = || snapshot.transfers.iter().filter(|t| !t.state.is_finished());
        self.obstacles
            .retain(|id, _| unfinished().any(|t| t.id == *id));
        for transfer in unfinished() {
            let known = self.obstacles.get_mut(&transfer.id);
            let Some(trouble) = present::trouble(transfer) else {
                let is_solved = |o: &mut Obstacle| {
                    transfer.done_bytes > o.done_bytes || now - o.seen >= SOLVED_AFTER
                };
                if known.is_some_and(is_solved) {
                    self.obstacles.remove(&transfer.id);
                }
                continue;
            };
            let Some(kind) = obstacle(transfer.direction, trouble) else {
                // Without the server, Plop doesn't get far enough to see it again.
                if let Some(known) = known {
                    known.seen = now;
                }
                continue;
            };
            let obstacle = Obstacle {
                kind,
                trouble: trouble.clone(),
                since: known.filter(|o| o.kind == kind).map_or(now, |o| o.since),
                seen: now,
                done_bytes: transfer.done_bytes,
            };
            self.obstacles.insert(transfer.id, obstacle);
        }
    }

    /// Whether a problem is solved, and not only out of sight while Plop tries again.
    fn is_over(&self, kind: Kind, snapshot: Option<&Snapshot>, broken: bool) -> bool {
        if kind == Kind::Broken {
            return !broken;
        }
        let Some(snapshot) = snapshot else {
            return false;
        };
        match kind {
            Kind::SignedOut => !is_signed_out(snapshot),
            Kind::TooOld | Kind::Replaced => snapshot.connection == Connection::Online,
            Kind::Database => snapshot.database_problem.is_none(),
            _ => self.obstacles.values().all(|o| o.kind != kind),
        }
    }
}

fn is_signed_out(snapshot: &Snapshot) -> bool {
    matches!(snapshot.account, Account::SignedOut { .. })
}

/// Whether a transfer that ended on its own is worth telling: not when someone chose to end it.
pub fn is_lost(transfer: &Transfer) -> bool {
    matches!(
        transfer.state,
        TransferState::Failed | TransferState::Expired
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::present::tests::{arrived, ready};

    fn news(alarms: &mut Alarms, snapshot: &Snapshot) -> Vec<Kind> {
        let (new, _) = alarms.follow(Some(snapshot), None, true, Instant::now());
        new.iter().map(|alarm| alarm.kind).collect()
    }

    #[test]
    fn a_problem_is_told_once_until_it_is_solved() {
        let mut alarms = Alarms::default();
        let mut s = ready();
        assert!(news(&mut alarms, &s).is_empty());
        s.connection = Connection::TooOld;
        assert_eq!(news(&mut alarms, &s), [Kind::TooOld]);
        // Trying again looks better for a moment.
        s.connection = Connection::Connecting;
        assert!(news(&mut alarms, &s).is_empty());
        s.connection = Connection::TooOld;
        assert!(news(&mut alarms, &s).is_empty());
        s.connection = Connection::Online;
        assert_eq!(
            alarms.follow(Some(&s), None, true, Instant::now()).1,
            [Kind::TooOld]
        );
        s.connection = Connection::TooOld;
        assert_eq!(news(&mut alarms, &s), [Kind::TooOld]);
    }

    #[test]
    fn a_full_disk_is_one_problem_however_many_transfers_wait() {
        let mut alarms = Alarms::default();
        let mut s = ready();
        let mut stuck = arrived(1, None, &["a"]);
        stuck.state = TransferState::Receiving;
        stuck.trouble = Some(Trouble::DiskFull { needed: 9, free: 1 });
        let mut second = arrived(2, None, &["b"]);
        second.state = TransferState::Receiving;
        second.trouble = stuck.trouble.clone();
        s.transfers = vec![stuck.clone(), second];
        assert_eq!(news(&mut alarms, &s), [Kind::DiskFull]);
        // The engine tries again now and then.
        s.transfers[0].trouble = None;
        s.transfers[1].trouble = None;
        assert!(news(&mut alarms, &s).is_empty());
        s.transfers[1].trouble = stuck.trouble.clone();
        assert!(news(&mut alarms, &s).is_empty());
        // Another problem is told, and one that solves itself isn't.
        s.transfers[0].trouble = Some(Trouble::FolderMissing {
            folder: r"E:\Plop".into(),
        });
        assert_eq!(news(&mut alarms, &s), [Kind::FolderMissing]);
        s.transfers[0].trouble = Some(Trouble::ServerBusy);
        assert!(news(&mut alarms, &s).is_empty());
        s.transfers.clear();
        assert_eq!(
            alarms.follow(Some(&s), None, true, Instant::now()).1.len(),
            2
        );
    }

    /// One transfer that's arriving, and what a problem of it leads to `minutes` after the start.
    struct Arriving {
        alarms: Alarms,
        snapshot: Snapshot,
        start: Instant,
    }

    impl Arriving {
        fn new() -> Self {
            let mut transfer = arrived(1, None, &["film.mp4"]);
            transfer.state = TransferState::Receiving;
            transfer.done_bytes = 10;
            let mut snapshot = ready();
            snapshot.transfers = vec![transfer];
            Self {
                alarms: Alarms::default(),
                snapshot,
                start: Instant::now(),
            }
        }

        fn after(&mut self, minutes: u64, trouble: Option<Trouble>) -> (Vec<Kind>, Vec<Kind>) {
            self.snapshot.transfers[0].trouble = trouble;
            let now = self.start + Duration::from_secs(60 * minutes);
            let (new, over) = self.alarms.follow(Some(&self.snapshot), None, true, now);
            (new.iter().map(|alarm| alarm.kind).collect(), over)
        }
    }

    #[test]
    fn a_problem_is_solved_even_while_others_still_arrive() {
        let full = || Some(Trouble::DiskFull { needed: 9, free: 1 });
        let missing = || {
            let folder = r"E:\Plop".into();
            Some(Trouble::FolderMissing { folder })
        };
        let mut one = Arriving::new();
        assert_eq!(one.after(0, full()), (vec![Kind::DiskFull], vec![]));
        assert_eq!(one.after(1, None), (vec![], vec![]), "it's tried again");
        assert_eq!(one.after(1, full()), (vec![], vec![]));
        // More of it arrived.
        one.snapshot.transfers[0].done_bytes += 1;
        assert_eq!(one.after(2, None), (vec![], vec![Kind::DiskFull]));
        // The next time it's news again.
        assert_eq!(one.after(3, full()), (vec![Kind::DiskFull], vec![]));
        let changed = (vec![Kind::FolderMissing], vec![Kind::DiskFull]);
        assert_eq!(one.after(4, missing()), changed);
        // Without a connection nobody knows.
        assert_eq!(one.after(20, Some(Trouble::Offline)), (vec![], vec![]));
        assert_eq!(one.after(21, None), (vec![], vec![]));
        // Nothing more to fetch yet, but the problem stays away.
        assert_eq!(one.after(23, None), (vec![], vec![Kind::FolderMissing]));
    }

    #[test]
    fn a_file_in_use_is_told_only_when_it_lasts() {
        let path = r"C:\Plop\film.mp4";
        let locked = || Some(Trouble::FileLocked { path: path.into() });
        let mut one = Arriving::new();
        assert_eq!(one.after(0, locked()), (vec![], vec![]));
        assert_eq!(one.after(1, None), (vec![], vec![]));
        assert_eq!(one.after(2, locked()), (vec![], vec![]));
        assert!(!one.alarms.has_long_lock());
        assert_eq!(one.after(3, locked()), (vec![Kind::FileLocked], vec![]));
        assert!(one.alarms.has_long_lock());
        assert_eq!(one.after(9, locked()), (vec![], vec![]));
        one.snapshot.transfers.clear();
        let now = one.start + Duration::from_secs(600);
        let over = one.alarms.follow(Some(&one.snapshot), None, true, now).1;
        assert_eq!(over, [Kind::FileLocked]);
    }

    #[test]
    fn something_that_cannot_be_sent_is_told_once() {
        let mut one = Arriving::new();
        one.snapshot.transfers[0].direction = Direction::Outgoing;
        one.snapshot.transfers[0].state = TransferState::Sending;
        let path = r"E:\film.mp4";
        let missing = || Some(Trouble::FileMissing { path: path.into() });
        let locked = || Some(Trouble::FileLocked { path: path.into() });
        // These solve themselves.
        for trouble in [
            Trouble::Offline,
            Trouble::ServerBusy,
            Trouble::QuotaFull,
            Trouble::NoDirect,
        ] {
            assert_eq!(one.after(0, Some(trouble)), (vec![], vec![]));
        }
        assert_eq!(one.after(1, locked()), (vec![], vec![]));
        assert_eq!(one.after(2, missing()), (vec![Kind::CannotSend], vec![]));
        assert_eq!(one.after(3, missing()), (vec![], vec![]));
        one.snapshot.transfers[0].state = TransferState::Canceled;
        assert_eq!(one.after(4, None), (vec![], vec![Kind::CannotSend]));
    }

    #[test]
    fn a_database_problem_is_told_until_it_works() {
        let mut alarms = Alarms::default();
        let mut s = ready();
        s.database_problem = Some("Database: disk I/O error.".into());
        assert_eq!(news(&mut alarms, &s), [Kind::Database]);
        assert!(news(&mut alarms, &s).is_empty());
        s.database_problem = None;
        let over = alarms.follow(Some(&s), None, true, Instant::now()).1;
        assert_eq!(over, [Kind::Database]);
    }

    #[test]
    fn signing_out_is_told_only_when_the_person_did_not_do_it() {
        let told = |why, set_up| {
            let mut s = ready();
            s.account = Account::SignedOut { why };
            let kinds = current(Some(&s), None, set_up);
            kinds.first().map(|alarm| alarm.title)
        };
        assert_eq!(
            told(Some(SignedOut::Removed), true),
            Some("This PC isn't in your account")
        );
        assert_eq!(
            told(Some(SignedOut::Expired), true),
            Some("You were signed out")
        );
        assert_eq!(told(None, true), None);
        assert_eq!(told(Some(SignedOut::Expired), false), None);
    }

    #[test]
    fn an_engine_that_cannot_start_is_told_even_at_the_first_start() {
        let mut alarms = Alarms::default();
        let kinds = |found: (Vec<Alarm>, Vec<Kind>)| (found.0.len(), found.1.len());
        assert_eq!(
            kinds(alarms.follow(None, Some("Why."), false, Instant::now())),
            (1, 0)
        );
        assert_eq!(
            kinds(alarms.follow(None, Some("Another reason."), false, Instant::now())),
            (0, 0)
        );
        assert_eq!(
            kinds(alarms.follow(None, None, false, Instant::now())),
            (0, 1)
        );
    }
}
