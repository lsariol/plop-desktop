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
//! heartbeat. A transfer nobody has signed for yet is asked about now and then, and the library is
//! looked at every few hours if it has a limit. Times are in seconds since 1970, UTC.
//!
//! **The library** isn't in the snapshot: an interface reads it page by page with the engine's own
//! functions, and again when [`Event::Library`] or [`Event::Tags`] says so.

mod library;

use std::fmt;
use std::path::PathBuf;

use plop_protocol::limits::DEFAULT_CHUNK_SIZE;
use plop_protocol::{Id, SEAL_OVERHEAD};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::queue::Class;

pub use library::*;

/// Finished transfers of each direction kept in a snapshot. The database keeps them all.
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
        /// Whether the phones and browsers among them keep what they received. Otherwise they
        /// erase it when Plop next opens there. PCs always keep their files.
        keep_received: bool,
    },
    /// Gives any of the account's devices another name, on all of them.
    Rename {
        device: Id,
        name: String,
    },
    /// Replaces this device's encryption key.
    ReplaceKey,
    /// Chooses where a device's new sends go, on all of them. None means the account's default.
    SetDeviceDefault {
        device: Id,
        to: Option<Id>,
    },
    /// Chooses where new sends go from every device without a default of its own.
    SetAccountDefault {
        to: Option<Id>,
    },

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
    /// Holds a transfer that's being sent or received, until `Resume`, also over a restart. Nothing
    /// else waits for it.
    Pause {
        transfer: Id,
    },
    /// Goes on with a paused transfer. A send that ran out of time on the server meanwhile begins
    /// again as a new transfer, as [`Event::Replaced`] says.
    Resume {
        transfer: Id,
    },
    /// Sends what nobody received yet to another device instead. The old transfer is canceled
    /// first, so it never goes to both. Answers with the new transfer, which takes the old one's
    /// place as [`Event::Replaced`] says, or fails with [`ProblemKind::Delivered`]. While the server
    /// can't be reached it answers [`Reply::Done`]: it happens once it can.
    Redirect {
        transfer: Id,
        to: Id,
    },
    /// Limits how fast all transfers together may go, in bytes a second. None is as fast as it can.
    SetLimits {
        up: Option<u64>,
        down: Option<u64>,
    },
    /// Whether transfers may go straight from one device to the other.
    SetDirect {
        on: bool,
    },

    /// Chooses where new files go. Those received before stay where they are.
    SetReceiveFolder {
        folder: PathBuf,
    },

    /// Puts tags on items and takes others off them.
    SetTags {
        items: Vec<Id>,
        add: Vec<Id>,
        remove: Vec<Id>,
    },
    SetFavorite {
        items: Vec<Id>,
        on: bool,
    },
    /// Says that someone looked at items, or marks them to be looked at. A send is always read.
    SetRead {
        items: Vec<Id>,
        on: bool,
    },
    /// Removes items from the library, and leaves their files where they are. Answers with those
    /// still under way, which stay.
    Forget {
        items: Vec<Id>,
    },
    /// Moves the files Plop saved to the Recycle Bin, then forgets the items. The files of a send
    /// are the person's own and stay. Answers with what couldn't be moved, whose items stay.
    DeleteFiles {
        items: Vec<Id>,
    },
    /// Says where a file is that was moved or renamed.
    Locate {
        item: Id,
        position: u32,
        path: PathBuf,
    },
    /// Makes a tag. Answers with the one that has the name already, if there is one.
    CreateTag {
        name: String,
        color: Option<TagColor>,
    },
    /// Changes a tag on every device. A name that another tag has is refused with
    /// `ProblemKind::TagExists`, to be offered as merging instead.
    ChangeTag {
        tag: Id,
        change: TagChange,
    },
    /// Puts `into` on everything that has `tag`, which is then gone. It can't be undone.
    MergeTags {
        tag: Id,
        into: Id,
    },
    /// Takes a tag off everything, on every device. It can't be undone.
    DeleteTag {
        tag: Id,
    },
    /// Writes every record of the library to a file as JSON. The files themselves aren't in it.
    ExportLibrary {
        path: PathBuf,
    },
    /// Forgets items older than so many days, now and from then on. Favorites and all files stay.
    /// None keeps everything.
    SetLibraryKeeps {
        days: Option<u32>,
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
    /// What was to go to another device was received already.
    Delivered,
    /// Another tag has that name: this one. Offer to merge them.
    TagExists(Id),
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
    /// What `Forget` and `DeleteFiles` didn't touch. Empty when everything went.
    LeftAlone(Vec<LeftAlone>),
    /// The tag that was made, or had the name already.
    Tag(Id),
    Exported {
        items: u64,
    },
}

/// A device that would no longer be trusted, and who approved it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LostDevice {
    pub id: Id,
    pub name: String,
    /// `desktop`, `web` or `extension`, as in [`Device::kind`].
    pub kind: String,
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
    pub sending: Sending,
    pub settings: Settings,
    /// Why the database fails, until it can be written again. Nothing arrives meanwhile.
    pub database_problem: Option<String>,
}

/// A change. All but the last five replace the snapshot's field of the same name.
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
    Sending(Sending),
    Settings(Settings),
    DatabaseProblem(Option<String>),
    /// A new or changed transfer: replaces the one with its ID, or goes on top.
    Transfer(Box<Transfer>),
    /// A send that ran out of time before it was uploaded began again as a new transfer, which
    /// takes its place.
    Replaced {
        old: Id,
        new: Box<Transfer>,
    },
    /// How far a transfer is, at most twice a second and only while it moves.
    Progress(Box<Progress>),
    /// Items of the library changed. Those that are gone leave the snapshot's transfers too.
    Library(LibraryChange),
    /// The tags changed, or how many items have them.
    Tags,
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
    /// Another device gave the name to its own tag first, so this one has its old name again.
    /// Offer to merge `tag` into `existing`.
    TagNotRenamed {
        tag: Id,
        name: String,
        existing: Id,
    },
    /// The account has no room for a new tag. It stays on this PC until there is.
    TagsFull {
        name: String,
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
    /// It can be woken while it's offline, like a phone with notifications.
    pub push: bool,
    pub can_receive: bool,
    /// The largest file it can take, in bytes.
    pub max_file_bytes: Option<u64>,
    /// It takes direct connections.
    pub direct: bool,
    /// The server gave keys for it that contradict earlier ones, so nothing is sent to it.
    pub keys_refused: bool,
    pub approved_by: Vec<Id>,
    /// Where its new sends go. None means the account's default.
    pub default_destination: Option<Id>,
    /// Seconds since 1970.
    pub last_seen_at: Option<i64>,
}

impl Device {
    /// Whether this PC may send it anything.
    pub fn is_destination(&self) -> bool {
        self.trusted && self.can_receive && !self.this_device && !self.keys_refused
    }
}

/// What the server allows this account and can do for it, as last heard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sending {
    /// Nothing is kept for a device that's offline, so sending to one is refused.
    pub needs_online: bool,
    /// The largest transfer that can go through the server, in bytes.
    pub most_bytes: Option<u64>,
    /// The largest one that can go straight from one device to the other. None if the server doesn't
    /// connect them.
    #[serde(default)]
    pub most_directly: Option<u64>,
    /// How long something may wait, in seconds. None is until it's delivered.
    #[serde(default)]
    pub waits_for: Option<u64>,
    /// Whether the server knows default destinations. Older ones don't.
    pub has_defaults: bool,
    /// Where the devices without a default of their own send to.
    pub default_destination: Option<Id>,
    /// Whether a removed phone or browser can be told to keep what it received.
    pub can_keep_received: bool,
}

/// How much something allows, in whole megabytes, as `1000 MB`, or in gigabytes from ten on.
pub fn allowance(bytes: u64) -> String {
    match bytes >> 20 {
        megabytes if megabytes < 10 << 10 => format!("{megabytes} MB"),
        megabytes => format!("{} GB", megabytes >> 10),
    }
}

/// How files can get to a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Passage {
    /// Through the server, and directly if that's possible.
    Any,
    /// The server can't keep that much, so they only go directly.
    OnlyDirect,
    /// They're too large for one transfer, which takes so many bytes.
    TooLarge(u64),
}

impl Sending {
    /// How files of these sizes can go in one transfer. `directly` says whether the two devices allow
    /// a connection.
    pub fn passage(&self, sizes: impl IntoIterator<Item = u64>, directly: bool) -> Passage {
        let sizes: Vec<u64> = sizes.into_iter().collect();
        let bytes = sealed_size(sizes.iter().copied());
        let total = sizes.iter().copied().fold(0, u64::saturating_add);
        let is_small = Class::of(total) == Class::Small;
        let most = self.most_bytes.unwrap_or(u64::MAX);
        let most_directly = self.most_directly.filter(|_| directly).unwrap_or(0);
        match () {
            () if bytes <= most => Passage::Any,
            () if is_small => Passage::TooLarge(most),
            () if bytes > most_directly => Passage::TooLarge(most.max(most_directly)),
            () => Passage::OnlyDirect,
        }
    }
}

/// The most the sealed chunks of files can come to. Each grows by its codec byte and what sealing
/// adds.
pub(crate) fn sealed_size(sizes: impl IntoIterator<Item = u64>) -> u64 {
    let chunks = |size: u64| size.div_ceil(DEFAULT_CHUNK_SIZE);
    let sealed = |size: u64| size.saturating_add(chunks(size) * (1 + SEAL_OVERHEAD as u64));
    sizes.into_iter().map(sealed).fold(0, u64::saturating_add)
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
    /// How many days the library keeps an item. None means forever.
    pub library_keeps: Option<u32>,
    pub limits: Limits,
    /// Whether transfers may go straight from one device to the other.
    pub direct: bool,
}

/// With a lower limit nothing goes directly: one piece could take longer than the other device waits
/// for a sign of life.
pub const LOWEST_DIRECT_LIMIT: u64 = 1_000_000;

impl Settings {
    /// Whether this device sends anything directly.
    pub fn sends_directly(&self) -> bool {
        self.direct && self.limits.up.is_none_or(|up| up >= LOWEST_DIRECT_LIMIT)
    }
}

/// How fast all transfers together may go, in bytes a second. None is as fast as it can.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub up: Option<u64>,
    pub down: Option<u64>,
}

/// The slowest limit there is. A slower one couldn't move a piece in the time the server gives it.
pub const LOWEST_LIMIT: u64 = 32 << 10;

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
    /// What's happening to it now. None once it's over.
    pub stage: Option<Stage>,
    /// What goes over the network, compressed and smoothed. None while that says nothing.
    pub bytes_per_second: Option<u64>,
    /// None while nobody can tell.
    pub seconds_left: Option<u64>,
    /// How much less went over the network because it was compressed.
    pub saved_bytes: u64,
    /// How often a piece had to be moved again because the network failed it.
    pub retries: u32,
    /// None before anything moved. A message alone never does.
    pub route: Option<TransferRoute>,
    /// The device it goes to instead of `peer`: in a moment, or once this PC is connected again.
    pub redirect_to: Option<Id>,
    /// Devices that received it as well, although it was taken back from them to go to `peer`
    /// instead. They were offline then, and said so only later.
    pub also_received_by: Vec<Recipient>,
    /// Where a received transfer was saved.
    pub folder: Option<PathBuf>,
    /// Seconds since 1970, like `finished_at`.
    pub added_at: i64,
    pub finished_at: Option<i64>,
    /// Until when the server keeps a `Sent` one. None when it's kept until it's delivered.
    pub expires_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipient {
    pub id: Id,
    /// What it's called now, or was when it was last known.
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferFile {
    /// What it's called on this PC. A received one may have another name than the sender gave it.
    pub name: String,
    pub size: u64,
    pub done_bytes: u64,
    /// The file on this PC: the original when sending, the saved one after receiving.
    pub path: Option<PathBuf>,
}

/// What's happening to a transfer that isn't over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Recorded, and its files are being looked at or made.
    Preparing,
    /// For what `Transfer::trouble` says, or without one, for its turn.
    Waiting,
    /// Reaching the server or the other device.
    Connecting,
    Moving,
    /// Everything moved. It's being checked, confirmed or put in its place.
    Finishing,
    /// For the other device: to receive it, or to send the rest.
    WaitingForDevice,
    Paused,
}

/// Which way a transfer's bytes took.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferRoute {
    /// Straight from one device to the other.
    Direct,
    Server,
    Both {
        direct_bytes: u64,
        server_bytes: u64,
    },
}

/// The parts of a [`Transfer`] that change while it moves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub transfer: Id,
    pub stage: Option<Stage>,
    pub done_bytes: u64,
    /// `TransferFile::done_bytes` of each file, in order.
    pub files: Vec<u64>,
    pub bytes_per_second: Option<u64>,
    pub seconds_left: Option<u64>,
    pub saved_bytes: u64,
    pub retries: u32,
    pub route: Option<TransferRoute>,
}

impl Transfer {
    pub(crate) fn progress(&self) -> Progress {
        Progress {
            transfer: self.id,
            stage: self.stage,
            done_bytes: self.done_bytes,
            files: self.files.iter().map(|file| file.done_bytes).collect(),
            bytes_per_second: self.bytes_per_second,
            seconds_left: self.seconds_left,
            saved_bytes: self.saved_bytes,
            retries: self.retries,
            route: self.route,
        }
    }

    pub(crate) fn apply(&mut self, progress: &Progress) {
        self.stage = progress.stage;
        self.done_bytes = progress.done_bytes;
        for (file, done) in self.files.iter_mut().zip(&progress.files) {
            file.done_bytes = *done;
        }
        self.bytes_per_second = progress.bytes_per_second;
        self.seconds_left = progress.seconds_left;
        self.saved_bytes = progress.saved_bytes;
        self.retries = progress.retries;
        self.route = progress.route;
    }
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
    /// It can only go directly, and there's no connection to the other device now.
    NoDirect,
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
    /// Windows doesn't let Plop read a file being sent.
    FileForbidden {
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
    /// How files of these sizes can go to a device in one transfer, or to any if it isn't chosen yet.
    pub fn passage(&self, sizes: impl IntoIterator<Item = u64>, to: Option<&Device>) -> Passage {
        let directly = self.settings.sends_directly() && to.is_none_or(|device| device.direct);
        self.sending.passage(sizes, directly)
    }

    /// Brings the snapshot up to date with an event.
    pub fn apply(&mut self, event: &Event) {
        match event {
            Event::Everything(snapshot) => *self = (**snapshot).clone(),
            Event::Account(account) => self.account = account.clone(),
            Event::Connection(connection) => self.connection = connection.clone(),
            Event::Devices(devices) => self.devices = devices.clone(),
            Event::Invite(invite) => self.invite = invite.clone(),
            Event::Comparison(comparison) => self.comparison = comparison.clone(),
            Event::Sending(sending) => self.sending = sending.clone(),
            Event::Settings(settings) => self.settings = settings.clone(),
            Event::DatabaseProblem(problem) => self.database_problem = problem.clone(),
            Event::Transfer(transfer) => self.apply_transfer(transfer),
            Event::Replaced { old, new } => {
                match self.transfers.iter_mut().find(|t| t.id == *old) {
                    Some(known) => *known = (**new).clone(),
                    None => self.apply_transfer(new),
                }
            }
            Event::Progress(progress) => {
                let mut transfers = self.transfers.iter_mut();
                if let Some(known) = transfers.find(|t| t.id == progress.transfer) {
                    known.apply(progress);
                }
            }
            Event::Library(change) => self.transfers.retain(|t| !change.gone.contains(&t.id)),
            Event::Tags | Event::Notice(_) => {}
        }
    }

    fn apply_transfer(&mut self, transfer: &Transfer) {
        match self.transfers.iter_mut().find(|t| t.id == transfer.id) {
            Some(known) => *known = transfer.clone(),
            None => self.transfers.insert(0, transfer.clone()),
        }
        let mut finished = 0;
        self.transfers.retain(|t| {
            if !t.state.is_finished() || t.direction != transfer.direction {
                return true;
            }
            finished += 1;
            finished <= RECENT_TRANSFERS
        });
    }

    /// Where a new send goes unless the person chooses: this device's default, then the
    /// account's, then the only other device. None when the person has to choose. One that's
    /// offline stays the destination.
    pub fn default_destination(&self) -> Option<Id> {
        let usable = |id: &Id| {
            let found = self.devices.iter().find(|d| d.id == *id);
            found.is_some_and(Device::is_destination)
        };
        let this = self.devices.iter().find(|d| d.this_device);
        let own = this.and_then(|d| d.default_destination);
        let mut others = self.devices.iter().filter(|d| d.is_destination());
        let only = others.next().map(|d| d.id);
        own.filter(usable)
            .or(self.sending.default_destination.filter(usable))
            .or(only.filter(|_| others.next().is_none()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_server_cant_keep_may_go_directly() {
        const MB: u64 = 1 << 20;
        let server = Sending {
            most_bytes: Some(4 * MB),
            most_directly: Some(100 * MB),
            ..Sending::default()
        };
        // The sizes are without what sealing adds.
        for (sizes, directly, passage) in [
            (&[MB, 2 * MB][..], false, Passage::Any),
            (&[4 * MB], false, Passage::TooLarge(4 * MB)),
            // Nothing this small ever goes directly.
            (&[8 * MB], true, Passage::TooLarge(4 * MB)),
            (&[8 * MB, 1], true, Passage::OnlyDirect),
            (&[8 * MB, 1], false, Passage::TooLarge(4 * MB)),
            (&[100 * MB], true, Passage::TooLarge(100 * MB)),
        ] {
            let found = server.passage(sizes.iter().copied(), directly);
            assert_eq!(found, passage, "{sizes:?}");
        }
        let older = Sending {
            most_directly: None,
            ..server
        };
        assert_eq!(older.passage([20 * MB], true), Passage::TooLarge(4 * MB));
    }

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
            stage: None,
            bytes_per_second: None,
            seconds_left: None,
            saved_bytes: 0,
            retries: 0,
            route: None,
            redirect_to: None,
            also_received_by: vec![],
            folder: None,
            added_at: 1,
            finished_at: None,
            expires_at: None,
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
            sending: Sending::default(),
            settings: Settings {
                receive_folder: "C:\\Plop".into(),
                library_keeps: None,
                limits: Limits::default(),
                direct: true,
            },
            database_problem: None,
        }
    }

    #[test]
    fn a_snapshot_keeps_unfinished_and_recent_transfers() {
        let mut snapshot = snapshot();
        let mut unfinished = transfer(TransferState::Receiving);
        unfinished.files = vec![TransferFile {
            name: "a.txt".into(),
            size: 10,
            done_bytes: 0,
            path: None,
        }];
        snapshot.apply(&Event::Transfer(Box::new(unfinished.clone())));
        for _ in 0..RECENT_TRANSFERS + 5 {
            let finished = transfer(TransferState::Delivered);
            snapshot.apply(&Event::Transfer(Box::new(finished)));
        }
        assert_eq!(snapshot.transfers.len(), RECENT_TRANSFERS + 1);
        assert_eq!(snapshot.transfers.last(), Some(&unfinished));

        snapshot.apply(&Event::Progress(Box::new(Progress {
            transfer: unfinished.id,
            stage: Some(Stage::Moving),
            done_bytes: 7,
            files: vec![7],
            bytes_per_second: Some(5),
            seconds_left: Some(1),
            saved_bytes: 2,
            retries: 1,
            route: Some(TransferRoute::Server),
        })));
        let moving = snapshot.transfers.last().unwrap();
        assert_eq!((moving.done_bytes, moving.files[0].done_bytes), (7, 7));
        assert_eq!(moving.stage, Some(Stage::Moving));

        let new = transfer(TransferState::Sending);
        snapshot.apply(&Event::Replaced {
            old: unfinished.id,
            new: Box::new(new.clone()),
        });
        assert_eq!(snapshot.transfers.len(), RECENT_TRANSFERS + 1);
        assert_eq!(snapshot.transfers.last(), Some(&new), "in the same place");

        let sent = Transfer {
            direction: Direction::Outgoing,
            ..transfer(TransferState::Delivered)
        };
        snapshot.apply(&Event::Transfer(Box::new(sent)));
        let count = snapshot.transfers.len();
        assert_eq!(count, RECENT_TRANSFERS + 2, "each direction has its own");
    }

    fn device(this_device: bool) -> Device {
        Device {
            id: Id::random(),
            name: "Phone".into(),
            kind: "web".into(),
            platform: "ios".into(),
            this_device,
            trusted: true,
            waiting: false,
            online: true,
            push: false,
            can_receive: true,
            max_file_bytes: None,
            direct: false,
            keys_refused: false,
            approved_by: vec![],
            default_destination: None,
            last_seen_at: None,
        }
    }

    #[test]
    fn a_new_send_goes_to_the_first_default_that_can_take_it() {
        let mut snapshot = snapshot();
        snapshot.devices = vec![device(true)];
        assert_eq!(snapshot.default_destination(), None, "nobody else");

        let (own, accounts) = (device(false), device(false));
        let (own_id, accounts_id) = (own.id, accounts.id);
        snapshot.devices.push(own);
        assert_eq!(snapshot.default_destination(), Some(own_id), "the only one");
        snapshot.devices.push(accounts);
        assert_eq!(snapshot.default_destination(), None, "the person chooses");

        snapshot.sending.default_destination = Some(accounts_id);
        assert_eq!(snapshot.default_destination(), Some(accounts_id));
        snapshot.devices[0].default_destination = Some(own_id);
        assert_eq!(
            snapshot.default_destination(),
            Some(own_id),
            "its own first"
        );

        snapshot.devices[1].online = false;
        assert_eq!(snapshot.default_destination(), Some(own_id), "also offline");

        let spoil: [fn(&mut Device); 3] = [
            |d| d.trusted = false,
            |d| d.can_receive = false,
            |d| d.keys_refused = true,
        ];
        for spoil in spoil {
            let mut spoiled = snapshot.clone();
            spoil(&mut spoiled.devices[1]);
            assert_eq!(spoiled.default_destination(), Some(accounts_id));
            spoil(&mut spoiled.devices[2]);
            assert_eq!(spoiled.default_destination(), None);
        }

        let me = snapshot.devices[0].id;
        snapshot.devices[0].default_destination = None;
        snapshot.sending.default_destination = Some(me);
        assert_eq!(snapshot.default_destination(), None, "never itself");
        snapshot.devices.remove(1);
        assert_eq!(snapshot.default_destination(), Some(accounts_id));
        snapshot.sending.default_destination = Some(Id::random());
        assert_eq!(snapshot.default_destination(), Some(accounts_id), "gone");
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
