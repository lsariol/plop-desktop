//! What an interface sees: commands in, events and a snapshot out.
//!
//! **Events.** The first event is [`Event::Everything`] with the whole [`Snapshot`]. After it,
//! passing every event to [`Snapshot::apply`] keeps a copy equal to the engine's own. Each event
//! holds the full new value of the part it names, never a difference, so applying one twice does
//! no harm. An interface that falls too far behind gets `Everything` again, which replaces all it
//! has. Several windows can each follow their own stream, and one that opens later misses nothing
//! but notices.
//!
//! **Notices** change nothing in a snapshot. Each is told once, to whoever is listening then: use
//! them for notifications, never to keep track of state.
//!
//! **Commands** answer when they're done, or with a [`Problem`] whose message can be shown as it
//! is. What they change also arrives as events, so an interface can ignore [`Reply::Done`]. The
//! ones about the account and devices ask the server first and fail when it can't be reached. The
//! ones about transfers are recorded on this PC and carried out as soon as they can be.
//!
//! Everything is safe to repeat except `Send`, `SendAgain` and `Compare`, which each start
//! something new, and `Register`, whose invite may be used up.
//!
//! **Idle.** With nothing being transferred there are no events and no timers, only the server's
//! heartbeat. A transfer nobody has signed for yet is asked about now and then. Times are in seconds since 1970, UTC.

use std::fmt;
use std::path::PathBuf;

use plop_protocol::Id;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

/// Finished transfers kept in a snapshot. The database keeps them all.
pub const RECENT_TRANSFERS: usize = 50;

/// Something the person asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    /// Makes an account with an invite, and this PC its first device.
    Register {
        server: String,
        invite: Private,
        username: String,
        password: Private,
        device_name: String,
    },
    SignIn {
        server: String,
        username: String,
        password: Private,
        device_name: String,
    },
    /// Sets a new password with the one-time code an operator gives after resetting an account
    /// that lost every device, and makes this PC its first device.
    ResetPassword {
        server: String,
        username: String,
        code: Private,
        password: Private,
        device_name: String,
    },
    /// Changes the account's password. Being a trusted device is enough: the old one isn't asked.
    ChangePassword {
        password: Private,
    },
    /// Joins an account with the link from another device's QR code.
    JoinLink {
        link: Private,
        device_name: String,
    },
    /// Joins with the short code shown beside the QR code. The devices then compare a number.
    JoinCode {
        server: String,
        code: Private,
        device_name: String,
    },
    /// Ends the sign-in, also offline. This device's keys and history stay, so signing in again
    /// needs no approval, unless it was still waiting for one.
    SignOut,
    /// Asks which devices would lose touch with each other if this one left.
    PlanLeave,
    /// Removes this device from the account and erases its keys. The history and files stay.
    Leave,
    /// Connects now: after another copy of Plop took over, or instead of waiting for a retry.
    Connect,

    /// Shows a QR code and short code for adding a device, in `Snapshot::invite`. A new one
    /// replaces the one before.
    Invite,
    CancelInvite,
    /// Starts comparing a number with a device that waits for approval. It appears in
    /// `Snapshot::comparison`, there too when the other device started it.
    Compare {
        device: Id,
    },
    /// The person saw the same number on both devices.
    NumbersMatch,
    /// They differ, or the person wants to stop: the other device is turned away.
    NumbersDiffer,
    /// Turns a waiting device away.
    Reject {
        device: Id,
    },
    /// Asks which devices would no longer be trusted if this one were removed.
    PlanRevoke {
        device: Id,
    },
    /// Removes a device. Every device `PlanRevoke` lists must be in `keep` or `remove`.
    Revoke {
        device: Id,
        keep: Vec<Id>,
        remove: Vec<Id>,
    },
    /// Gives any of the account's devices another name, on all of them.
    Rename {
        device: Id,
        name: String,
    },
    /// Replaces this device's encryption key.
    ReplaceKey,

    /// Sends a message, files or both to one device. The files are read where they are, so they
    /// must stay there unchanged until the transfer is `Sent`.
    Send {
        to: Id,
        text: Option<String>,
        tags: Vec<String>,
        files: Vec<PathBuf>,
    },
    /// Sends the same content again, as a new transfer.
    SendAgain {
        transfer: Id,
    },
    /// Stops a transfer this device is sending, unless it was delivered already.
    Cancel {
        transfer: Id,
    },
    /// Refuses a transfer this device is receiving.
    Decline {
        transfer: Id,
    },
    /// Tries a transfer again now instead of waiting.
    Retry {
        transfer: Id,
    },

    /// Chooses where new files go. Those received before stay where they are.
    SetReceiveFolder {
        folder: PathBuf,
    },
}

/// Why a command failed, for the interface to show or act on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct Problem {
    pub kind: ProblemKind,
    /// A sentence for people.
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// The server refused, with the protocol's own error code, such as `invalid_code`.
    Server(String),
    Offline,
    SignedOut,
    /// The database belongs to a newer version of Plop.
    TooOld,
    /// The request itself can't be done, as the message says.
    Refused,
    /// Something on this PC failed: the disk, the database or Credential Manager.
    Local,
}

/// What a command answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Done,
    /// The transfer is recorded and will be sent, even if Plop restarts.
    Sending(Id),
    WouldLose(Vec<LostDevice>),
}

/// A device that would no longer be trusted, and who approved it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LostDevice {
    pub id: Id,
    pub name: String,
    pub approved_by: Vec<Id>,
}

/// Text that must not end up in a log: a password, a code or a pairing link.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Private(pub String);

impl fmt::Debug for Private {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(private)")
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl From<&str> for Private {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

/// Everything an interface shows. Applying every event to it keeps it current.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub account: Account,
    pub connection: Connection,
    /// This device, those of the account, and those waiting to join.
    pub devices: Vec<Device>,
    /// The code this device is showing.
    pub invite: Option<Invite>,
    pub comparison: Option<Comparison>,
    /// Unfinished transfers and the most recent others, newest first.
    pub transfers: Vec<Transfer>,
    pub settings: Settings,
    /// Why the database fails, until it can be written again. Nothing arrives meanwhile.
    pub database_problem: Option<String>,
}

/// A change. All but the last three replace the snapshot's field of the same name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// Replaces the whole snapshot. The first event, and the next one after falling too far
    /// behind.
    Everything(Box<Snapshot>),
    Account(Account),
    Connection(Connection),
    /// All devices, not only those that changed.
    Devices(Vec<Device>),
    Invite(Option<Invite>),
    Comparison(Option<Comparison>),
    Settings(Settings),
    DatabaseProblem(Option<String>),
    /// A new or changed transfer: replaces the one with its ID, or goes on top.
    Transfer(Box<Transfer>),
    /// How far a transfer is, a few times a second while it moves.
    Progress {
        transfer: Id,
        done_bytes: u64,
    },
    /// Something to tell the person. It changes nothing in the snapshot.
    Notice(Notice),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notice {
    /// Everything in a transfer is saved in its folder.
    Received {
        transfer: Id,
    },
    /// The destination signed for a transfer.
    Delivered {
        transfer: Id,
    },
    /// A transfer ended without being delivered.
    Failed {
        transfer: Id,
    },
    /// A new device wants to join.
    DeviceWaiting {
        device: Id,
        name: String,
    },
    /// The device this one was introduced to is now trusted.
    Paired {
        device: Id,
        name: String,
    },
    /// Another device added one, which this one now trusts too.
    DeviceAdded {
        device: Id,
        name: String,
        by: Id,
    },
    /// A device is no longer trusted because of another device's word.
    DeviceLost {
        device: Id,
        name: String,
        /// Whoever removed it; none when the device that approved it was removed.
        by: Option<Id>,
    },
    ComparisonEnded {
        device: Id,
        why: ComparisonEnd,
    },
    /// Someone changed the account's password on another device.
    PasswordChanged {
        /// None when it was set with the operator's reset code.
        by: Option<Id>,
        name: Option<String>,
        /// Seconds since 1970.
        at: i64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonEnd {
    /// Someone said the numbers differ, or turned the device away.
    Rejected,
    /// The other side broke the protocol. Someone may be in between.
    Tampered,
    /// Another device started a comparison with the same one.
    Replaced,
    /// Three attempts were made. The new device must sign in again.
    TooManyAttempts,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Account {
    SignedOut {
        why: Option<SignedOut>,
    },
    /// Registered, but not trusted by the account's other devices yet.
    Waiting(SignedIn),
    Ready(SignedIn),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedIn {
    pub server: String,
    pub username: String,
    pub account: Id,
    pub device: Id,
    pub device_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignedOut {
    /// The server ended the sign-in. Signing in again needs no approval.
    Expired,
    /// Another device removed this one or turned it away, or the account was reset. It returns as a
    /// new device.
    Removed,
    /// Credential Manager no longer has this device's keys.
    KeysLost,
    /// The numbers were compared three times. It returns as a new device.
    TooManyAttempts,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Connection {
    Offline,
    Connecting,
    Online,
    /// Trying again at `next_try`, in seconds since 1970.
    Retrying {
        why: String,
        next_try: i64,
    },
    /// The server needs a newer Plop.
    TooOld,
    /// Another copy of Plop with this device's keys connected. `Command::Connect` takes over again.
    Replaced,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: Id,
    /// The server chooses what name is shown, so screens about trust also show `id.short()`.
    pub name: String,
    pub kind: String,
    pub platform: String,
    pub this_device: bool,
    pub trusted: bool,
    /// Waits for one of the account's devices to approve it.
    pub waiting: bool,
    pub online: bool,
    pub can_receive: bool,
    /// The server gave keys for it that contradict earlier ones, so nothing is sent to it.
    pub keys_refused: bool,
    pub approved_by: Vec<Id>,
    /// Seconds since 1970.
    pub last_seen_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    /// What the QR code holds. Whoever scans it first joins the account.
    pub link: Private,
    /// The short code, as `ABCD-EFGH`.
    pub code: Private,
    /// Seconds since 1970.
    pub expires_at: i64,
}

/// Two devices showing the same number.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comparison {
    pub device: Id,
    pub name: String,
    /// Six digits, such as `493 201`, once both sides are ready.
    pub number: Option<String>,
    /// The person said they match here, and the other device hasn't answered yet.
    pub confirmed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub receive_folder: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transfer {
    pub id: Id,
    pub direction: Direction,
    /// The device at the other end.
    pub peer: Id,
    pub peer_name: String,
    pub state: TransferState,
    /// Why it failed: the protocol's reason, such as `digest_mismatch` or `content_lost`.
    pub reason: Option<String>,
    /// What it's waiting for, only while it's unfinished. Plop tries again by itself.
    pub trouble: Option<Trouble>,
    pub text: Option<String>,
    pub tags: Vec<String>,
    pub files: Vec<TransferFile>,
    pub total_bytes: u64,
    pub done_bytes: u64,
    /// Where a received transfer was saved.
    pub folder: Option<PathBuf>,
    /// Seconds since 1970, like `finished_at`.
    pub added_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferFile {
    /// What it's called on this PC. A received one may have another name than the sender gave it.
    pub name: String,
    pub size: u64,
    /// The file on this PC: the original when sending, the saved one after receiving.
    pub path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Incoming,
    Outgoing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    /// Incoming, until everything is checked.
    Receiving,
    /// Checked, and being moved into place.
    Saving,
    Sending,
    /// Completely on the server, waiting for the destination.
    Sent,
    /// Saved here, or signed for by the destination.
    Delivered,
    Declined,
    Canceled,
    Expired,
    Failed,
}

impl TransferState {
    pub fn is_finished(self) -> bool {
        !matches!(
            self,
            Self::Receiving | Self::Saving | Self::Sending | Self::Sent
        )
    }
}

/// Something in the way of a transfer that may pass. `Command::Retry` looks again at once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trouble {
    Offline,
    /// The server is busy or limits how fast this device may go.
    ServerBusy,
    /// The account's storage on the server is full.
    QuotaFull,
    DiskFull {
        /// Zero when only writing showed it.
        needed: u64,
        free: u64,
    },
    /// The folder's drive isn't there, or the folder can't be made.
    FolderMissing {
        folder: PathBuf,
    },
    /// Windows doesn't let Plop write in the folder.
    FolderForbidden {
        folder: PathBuf,
    },
    /// Another program has it open.
    FileLocked {
        path: PathBuf,
    },
    /// A file being sent isn't where it was.
    FileMissing {
        path: PathBuf,
    },
    /// This device doesn't trust the sender, so nothing was opened.
    UntrustedSender,
    /// The server says it was delivered, but the destination's signature is missing or wrong.
    UnverifiedReceipt,
    Other {
        message: String,
    },
}

impl Snapshot {
    /// Brings the snapshot up to date with an event.
    pub fn apply(&mut self, event: &Event) {
        match event {
            Event::Everything(snapshot) => *self = (**snapshot).clone(),
            Event::Account(account) => self.account = account.clone(),
            Event::Connection(connection) => self.connection = connection.clone(),
            Event::Devices(devices) => self.devices = devices.clone(),
            Event::Invite(invite) => self.invite = invite.clone(),
            Event::Comparison(comparison) => self.comparison = comparison.clone(),
            Event::Settings(settings) => self.settings = settings.clone(),
            Event::DatabaseProblem(problem) => self.database_problem = problem.clone(),
            Event::Transfer(transfer) => self.apply_transfer(transfer),
            Event::Progress {
                transfer,
                done_bytes,
            } => {
                if let Some(known) = self.transfers.iter_mut().find(|t| t.id == *transfer) {
                    known.done_bytes = *done_bytes;
                }
            }
            Event::Notice(_) => {}
        }
    }

    fn apply_transfer(&mut self, transfer: &Transfer) {
        match self.transfers.iter_mut().find(|t| t.id == transfer.id) {
            Some(known) => *known = transfer.clone(),
            None => self.transfers.insert(0, transfer.clone()),
        }
        let mut finished = 0;
        self.transfers.retain(|t| {
            finished += usize::from(t.state.is_finished());
            !t.state.is_finished() || finished <= RECENT_TRANSFERS
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transfer(state: TransferState) -> Transfer {
        Transfer {
            id: Id::random(),
            direction: Direction::Incoming,
            peer: Id::random(),
            peer_name: "Phone".into(),
            state,
            reason: None,
            trouble: Some(Trouble::DiskFull { needed: 2, free: 1 }),
            text: None,
            tags: vec![],
            files: vec![],
            total_bytes: 10,
            done_bytes: 0,
            folder: None,
            added_at: 1,
            finished_at: None,
        }
    }

    fn snapshot() -> Snapshot {
        Snapshot {
            account: Account::SignedOut { why: None },
            connection: Connection::Offline,
            devices: vec![],
            invite: None,
            comparison: None,
            transfers: vec![],
            settings: Settings {
                receive_folder: "C:\\Plop".into(),
            },
            database_problem: None,
        }
    }

    #[test]
    fn a_snapshot_keeps_unfinished_and_recent_transfers() {
        let mut snapshot = snapshot();
        let unfinished = transfer(TransferState::Receiving);
        snapshot.apply(&Event::Transfer(Box::new(unfinished.clone())));
        for _ in 0..RECENT_TRANSFERS + 5 {
            let finished = transfer(TransferState::Delivered);
            snapshot.apply(&Event::Transfer(Box::new(finished)));
        }
        assert_eq!(snapshot.transfers.len(), RECENT_TRANSFERS + 1);
        assert_eq!(snapshot.transfers.last(), Some(&unfinished));

        snapshot.apply(&Event::Progress {
            transfer: unfinished.id,
            done_bytes: 7,
        });
        assert_eq!(snapshot.transfers.last().unwrap().done_bytes, 7);
    }

    #[test]
    fn everything_crosses_to_another_process_and_secrets_never_print() {
        let mut full = snapshot();
        full.transfers.push(transfer(TransferState::Sent));
        full.invite = Some(Invite {
            link: "https://plop.example/phone#secret".into(),
            code: "ABCD-EFGH".into(),
            expires_at: 1,
        });
        let event = Event::Everything(Box::new(full));
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(serde_json::from_str::<Event>(&json).unwrap(), event);

        let command = Command::JoinCode {
            server: "https://plop.example".into(),
            code: "ABCD-EFGH".into(),
            device_name: "Desk".into(),
        };
        let json = serde_json::to_string(&command).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), command);
        assert!(!format!("{event:?}{command:?}").contains("ABCD"));
    }
}
