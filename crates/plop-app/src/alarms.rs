//! What keeps things from arriving until a person does something. Each is told once, not again
//! while it lasts.

use plop_core::{
    Account, Connection, Direction, SignedOut, Snapshot, Transfer, TransferState, Trouble,
};

use crate::notices::Click;
use crate::present::{needs_person, trouble_words};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The engine couldn't start.
    Broken,
    SignedOut,
    TooOld,
    /// Another copy of Plop took over this PC's place.
    Replaced,
    DiskFull,
    FolderMissing,
    /// A transfer waits for the person for another reason.
    Stuck,
}

impl Kind {
    /// Names its notification.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Broken => "broken",
            Self::SignedOut => "signed-out",
            Self::TooOld => "too-old",
            Self::Replaced => "replaced",
            Self::DiskFull => "disk-full",
            Self::FolderMissing => "folder-missing",
            Self::Stuck => "stuck",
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

/// What's wrong now. `set_up` is false until the first-run steps are done.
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
            Some(SignedOut::Removed) => "This PC was removed from your account",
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
    for transfer in snapshot.transfers.iter().filter(|t| is_arriving(t)) {
        let Some(trouble) = transfer.trouble.as_ref().filter(|t| needs_person(t)) else {
            continue;
        };
        let (kind, click) = match trouble {
            Trouble::DiskFull { .. } => (Kind::DiskFull, Click::Received),
            Trouble::FolderMissing { .. } => (Kind::FolderMissing, Click::Settings),
            _ => (Kind::Stuck, Click::Received),
        };
        if alarms.iter().all(|known| known.kind != kind) {
            let body = trouble_words(trouble);
            alarms.push(alarm(kind, "Something can't arrive", &body, click));
        }
    }
    alarms
}

fn is_arriving(transfer: &Transfer) -> bool {
    transfer.direction == Direction::Incoming && !transfer.state.is_finished()
}

/// Whether a problem is solved, and not only out of sight while Plop tries again.
fn is_over(kind: Kind, snapshot: Option<&Snapshot>, broken: bool) -> bool {
    if kind == Kind::Broken {
        return !broken;
    }
    let Some(snapshot) = snapshot else {
        return false;
    };
    match kind {
        Kind::Broken => !broken,
        Kind::SignedOut => !matches!(snapshot.account, Account::SignedOut { .. }),
        Kind::TooOld | Kind::Replaced => snapshot.connection == Connection::Online,
        Kind::DiskFull | Kind::FolderMissing | Kind::Stuck => {
            !snapshot.transfers.iter().any(is_arriving)
        }
    }
}

/// The problems the person was told about.
#[derive(Default)]
pub struct Alarms {
    told: Vec<Kind>,
}

impl Alarms {
    /// Brings it up to date. Answers what's new, and what is over.
    pub fn follow(
        &mut self,
        snapshot: Option<&Snapshot>,
        broken: Option<&str>,
        set_up: bool,
    ) -> (Vec<Alarm>, Vec<Kind>) {
        let over: Vec<Kind> = self
            .told
            .extract_if(.., |kind| is_over(*kind, snapshot, broken.is_some()))
            .collect();
        let mut new = current(snapshot, broken, set_up);
        new.retain(|alarm| !self.told.contains(&alarm.kind));
        self.told.extend(new.iter().map(|alarm| alarm.kind));
        (new, over)
    }
}

/// Whether a transfer that ended on its own is worth telling: not when someone chose to end it.
pub fn is_lost(transfer: &Transfer) -> bool {
    transfer.direction == Direction::Incoming
        && matches!(
            transfer.state,
            TransferState::Failed | TransferState::Expired
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::present::tests::{arrived, ready};

    fn news(alarms: &mut Alarms, snapshot: &Snapshot) -> Vec<Kind> {
        let (new, _) = alarms.follow(Some(snapshot), None, true);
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
        assert_eq!(alarms.follow(Some(&s), None, true).1, [Kind::TooOld]);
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
        assert_eq!(alarms.follow(Some(&s), None, true).1.len(), 2);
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
            Some("This PC was removed from your account")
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
        assert_eq!(kinds(alarms.follow(None, Some("Why."), false)), (1, 0));
        assert_eq!(
            kinds(alarms.follow(None, Some("Another reason."), false)),
            (0, 0)
        );
        assert_eq!(kinds(alarms.follow(None, None, false)), (0, 1));
    }
}
