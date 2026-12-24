//! What to show for the engine's state: which words, and what can be done about it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use plop_core::{
    Account, ComparisonEnd, Connection, Device, Direction, Id, Problem, ProblemKind, SignedOut,
    Snapshot, Transfer, TransferFile, TransferState, Trouble,
};

use jiff::tz::TimeZone;

use crate::text::{count, list, plain, shorten, show, size, until};

/// Files listed on a card before "and 4 more".
const FILES_SHOWN: usize = 4;
/// Lines and characters of a message before "Show all".
const FOLDED: (usize, usize) = (6, 420);
/// And after it. Laying out a longer one would hold up everything else.
const UNFOLDED: (usize, usize) = (200, 10_000);

/// Characters of a name where a whole one could be in the way.
pub const SHORT_NAME: usize = 32;

/// Which part of Plop the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The engine couldn't start.
    Broken,
    Starting,
    SignedOut,
    /// Another device has to approve this one.
    Waiting,
    /// The last of the first-run steps.
    Done,
    Main,
}

pub fn stage(snapshot: Option<&Snapshot>, broken: bool, set_up: bool) -> Stage {
    match snapshot.map(|s| &s.account) {
        _ if broken => Stage::Broken,
        None => Stage::Starting,
        Some(Account::SignedOut { .. }) => Stage::SignedOut,
        Some(Account::Waiting(_)) => Stage::Waiting,
        Some(Account::Ready(_)) if set_up => Stage::Main,
        Some(Account::Ready(_)) => Stage::Done,
    }
}

/// How something is going. Never shown by color alone: words or a symbol say the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Calm,
    Good,
    /// Something has to change first, but nothing is lost.
    Warning,
    Bad,
}

/// What of a transfer is copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Text,
    Photos,
}

/// Something a person can do with a transfer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Offer {
    OpenLink(String),
    Copy(Part),
    OpenFolder,
    TryAgain,
    Decline,
    Cancel,
    SendAgain,
}

/// A transfer as the lists show it.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub id: Id,
    /// The file, how many there are, or that it's a message.
    pub name: String,
    /// `From iPhone` or `To iPhone`.
    pub peer: String,
    pub tags: Vec<String>,
    pub at: i64,
    /// As much of the message as there's room for.
    pub text: Option<String>,
    /// Whether a long message is folded. None for a short one.
    pub folded: Option<bool>,
    /// The message is too long to show whole, even unfolded.
    pub is_cut: bool,
    /// Name and size.
    pub files: Vec<(String, String)>,
    pub more_files: usize,
    pub bytes: u64,
    /// How it's going, in a word or two.
    pub state: (Tone, String),
    /// What the state means, if there's more to know.
    pub why: Option<String>,
    /// From 0 to 1 while it moves.
    pub progress: Option<f32>,
    pub offers: Vec<Offer>,
}

/// What arrived, newest first.
pub fn received(snapshot: &Snapshot, unfolded: &HashSet<Id>) -> Vec<Card> {
    let incoming = |t: &&Transfer| t.direction == Direction::Incoming;
    snapshot
        .transfers
        .iter()
        .filter(incoming)
        .map(|t| card(t, unfolded.contains(&t.id)))
        .collect()
}

/// The pictures the person pasted, which Plop keeps only until they're delivered.
#[derive(Clone, Copy)]
pub struct Pasted<'a> {
    pub folder: &'a Path,
    pub kept: &'a HashSet<PathBuf>,
}

/// What this PC sent: first what's still on its way, then the rest, each newest first.
pub fn sent(
    snapshot: &Snapshot,
    unfolded: &HashSet<Id>,
    pasted: Pasted<'_>,
    now: i64,
    zone: &TimeZone,
) -> Vec<Card> {
    let outgoing = snapshot
        .transfers
        .iter()
        .filter(|t| t.direction == Direction::Outgoing);
    let (under_way, over): (Vec<_>, Vec<_>) = outgoing.partition(|t| !t.state.is_finished());
    under_way
        .into_iter()
        .chain(over)
        .map(|t| {
            let mut card = card(t, unfolded.contains(&t.id));
            let can_repeat = can_send_again(t, snapshot, pasted);
            card.offers = sent_offers(t, can_repeat, pasted.folder);
            if matches!(t.state, TransferState::Expired | TransferState::Failed) {
                card.why = Some(unsent_words(t, can_repeat));
            }
            if t.state == TransferState::Sent && t.trouble.is_none() {
                card.why = Some(waiting_words(t, now, zone));
            }
            card
        })
        .collect()
}

/// Whether the other device and everything that was sent are still there, as far as Plop knows.
fn can_send_again(transfer: &Transfer, snapshot: &Snapshot, pasted: Pasted<'_>) -> bool {
    let is_there = |path: &PathBuf| !path.starts_with(pasted.folder) || pasted.kept.contains(path);
    let mut files = transfer.files.iter().map(|f| f.path.as_ref());
    let mut devices = snapshot.devices.iter();
    transfer.state.is_finished()
        && devices.any(|d| d.id == transfer.peer && d.is_destination())
        && files.all(|path| path.is_some_and(is_there))
}

fn sent_offers(transfer: &Transfer, can_repeat: bool, pasted: &Path) -> Vec<Offer> {
    let mut offers = Vec::new();
    let mut paths = transfer.files.iter().filter_map(|f| f.path.as_deref());
    if !transfer.state.is_finished() {
        if transfer.trouble.as_ref().is_some_and(needs_person) {
            offers.push(Offer::TryAgain);
        }
        offers.push(Offer::Cancel);
    } else {
        if can_repeat {
            offers.push(Offer::SendAgain);
        }
        let text = transfer.text.as_deref().unwrap_or_default();
        if !text.trim().is_empty() {
            offers.push(Offer::Copy(Part::Text));
        }
    }
    if paths.any(|path| !path.starts_with(pasted)) {
        offers.push(Offer::OpenFolder);
    }
    offers
}

/// The other device's name, short enough for a sentence.
fn peer_name(transfer: &Transfer) -> String {
    shorten(&plain(&transfer.peer_name), SHORT_NAME)
}

/// What a transfer that left this PC still waits for.
fn waiting_words(transfer: &Transfer, now: i64, zone: &TimeZone) -> String {
    let name = peer_name(transfer);
    match transfer.expires_at.and_then(|at| until(at, now, zone)) {
        Some(until) => format!("{name} hasn't picked it up yet. The server keeps it {until}."),
        None => format!("{name} hasn't picked it up yet."),
    }
}

fn card(transfer: &Transfer, unfolded: bool) -> Card {
    let text = transfer
        .text
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let short = text.map(|text| show(text, FOLDED.0, FOLDED.1));
    let folded = short.as_ref().filter(|s| s.is_cut).map(|_| !unfolded);
    let shown = match folded {
        Some(false) => text.map(|text| show(text, UNFOLDED.0, UNFOLDED.1)),
        _ => short,
    };
    let found = shown.as_ref().map_or(&[][..], |s| &s.links);
    let name = match &transfer.files[..] {
        [] if found.len() == 1 && text == Some(found[0].as_str()) => "Link".to_owned(),
        [] => "Message".to_owned(),
        [file] => plain(&file.name),
        files => files_words(&files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>()),
    };
    let arriving = !transfer.state.is_finished();
    let mut offers = Vec::new();
    if arriving {
        if transfer.trouble.is_some() {
            offers.push(Offer::TryAgain);
        }
        offers.push(Offer::Decline);
    } else if transfer.state == TransferState::Delivered {
        if !transfer.files.is_empty() && transfer.folder.is_some() {
            offers.push(Offer::OpenFolder);
        }
        if let [link] = found {
            offers.push(Offer::OpenLink(link.clone()));
        }
        if are_photos(&transfer.files) {
            offers.push(Offer::Copy(Part::Photos));
        }
        if text.is_some() {
            offers.push(Offer::Copy(Part::Text));
        }
    }
    Card {
        id: transfer.id,
        name,
        peer: match transfer.direction {
            Direction::Incoming => format!("From {}", peer_name(transfer)),
            Direction::Outgoing => format!("To {}", peer_name(transfer)),
        },
        tags: transfer.tags.iter().map(|tag| plain(tag)).collect(),
        at: transfer.finished_at.unwrap_or(transfer.added_at),
        is_cut: folded == Some(false) && shown.as_ref().is_some_and(|s| s.is_cut),
        text: shown.map(|s| s.text),
        folded,
        files: transfer
            .files
            .iter()
            .take(FILES_SHOWN)
            .map(|file| (plain(&file.name), size(file.size)))
            .collect(),
        more_files: transfer.files.len().saturating_sub(FILES_SHOWN),
        bytes: transfer.total_bytes,
        state: state(transfer),
        why: why(transfer),
        progress: (arriving && transfer.state != TransferState::Sent).then(|| fraction(transfer)),
        offers,
    }
}

fn fraction(transfer: &Transfer) -> f32 {
    if transfer.total_bytes == 0 {
        return 0.0;
    }
    (transfer.done_bytes as f64 / transfer.total_bytes as f64).clamp(0.0, 1.0) as f32
}

fn state(transfer: &Transfer) -> (Tone, String) {
    if !transfer.state.is_finished()
        && let Some(trouble) = &transfer.trouble
    {
        let words = match trouble {
            Trouble::DiskFull { .. } => "Low storage",
            Trouble::FolderMissing { .. } => "Folder missing",
            Trouble::FolderForbidden { .. } => "No access",
            Trouble::FileMissing { .. } => "File missing",
            Trouble::FileForbidden { .. } => "No access",
            Trouble::UntrustedSender => "Not opened",
            Trouble::Other { .. } => "Stuck",
            _ => return (Tone::Calm, "Waiting".to_owned()),
        };
        return (Tone::Warning, words.to_owned());
    }
    let (tone, words) = match transfer.state {
        TransferState::Delivered => (Tone::Good, "Delivered"),
        TransferState::Receiving if transfer.total_bytes > 0 => {
            return (Tone::Calm, percent(transfer));
        }
        TransferState::Receiving => (Tone::Calm, "Receiving"),
        TransferState::Saving => (Tone::Calm, "Saving"),
        TransferState::Sending if transfer.total_bytes == 0 => (Tone::Calm, "Sending"),
        TransferState::Sending if transfer.done_bytes == 0 => (Tone::Calm, "Preparing"),
        TransferState::Sending => return (Tone::Calm, percent(transfer)),
        TransferState::Sent => (Tone::Calm, "Waiting"),
        TransferState::Declined => (Tone::Calm, "Turned down"),
        TransferState::Canceled => (Tone::Calm, "Canceled"),
        TransferState::Expired => (Tone::Calm, "Expired"),
        TransferState::Failed if transfer.direction == Direction::Outgoing => {
            (Tone::Bad, "Didn't send")
        }
        TransferState::Failed => (Tone::Bad, "Didn't arrive"),
    };
    (tone, words.to_owned())
}

/// Never 100% before it's done.
fn percent(transfer: &Transfer) -> String {
    format!("{:.0}%", (fraction(transfer) * 100.0).floor())
}

fn why(transfer: &Transfer) -> Option<String> {
    if transfer.direction == Direction::Outgoing {
        return sent_why(transfer);
    }
    match transfer.state {
        TransferState::Canceled => Some("The sender canceled this.".to_owned()),
        TransferState::Expired => Some("This waited too long. Send it again.".to_owned()),
        TransferState::Failed => Some(failure_words(transfer.reason.as_deref())),
        state if state.is_finished() => None,
        _ => transfer.trouble.as_ref().map(trouble_words),
    }
}

fn sent_why(transfer: &Transfer) -> Option<String> {
    let name = peer_name(transfer);
    match transfer.state {
        TransferState::Declined => Some(format!("{name} turned it down.")),
        state if state.is_finished() => None,
        _ => match transfer.trouble.as_ref()? {
            Trouble::FileMissing { path } => Some(format!(
                "{} isn't there any more. Put it back, or cancel this.",
                file_name(path)
            )),
            trouble => Some(trouble_words(trouble)),
        },
    }
}

/// Why something this PC sent never got there, and what to do if it can be sent again.
pub fn unsent_words(transfer: &Transfer, can_repeat: bool) -> String {
    const AGAIN: &str = "Send it again.";
    let name = peer_name(transfer);
    let is_expired = transfer.state == TransferState::Expired;
    let (what, then) = match transfer.reason.as_deref() {
        Some("never_uploaded") => (
            "This PC couldn't finish sending it in time.".to_owned(),
            AGAIN,
        ),
        _ if is_expired => (format!("{name} didn't pick it up in time."), AGAIN),
        Some("destination_revoked") => (
            format!("{name} was removed from your account before it arrived."),
            "",
        ),
        Some("sender_revoked") => (
            "This PC was removed from the account before it arrived.".to_owned(),
            "",
        ),
        Some("destination_offline") => (
            format!("{name} was offline, and your server doesn't keep anything for it."),
            "Open Plop on it, then send it again.",
        ),
        Some("file_changed") => (
            "A file changed while it was being sent.".to_owned(),
            "Send it again once it stays the same.",
        ),
        Some("too_large") => (
            "That's more than your account allows in one send.".to_owned(),
            "Send it in parts.",
        ),
        Some("signed_out") => (
            "This PC was signed out before it was sent.".to_owned(),
            AGAIN,
        ),
        Some("content_lost" | "chunks_lost") => ("The server lost part of this.".to_owned(), AGAIN),
        Some("digest_mismatch" | "bad_content") => {
            ("Part of this was damaged on the way.".to_owned(), AGAIN)
        }
        _ => ("This couldn't be sent.".to_owned(), AGAIN),
    };
    match then {
        then if can_repeat && !then.is_empty() => format!("{what} {then}"),
        _ => what,
    }
}

pub fn failure_words(reason: Option<&str>) -> String {
    match reason {
        Some("sender_revoked") => "The device that sent this was removed from your account.",
        Some("destination_revoked") => "This PC was removed from the account before it arrived.",
        // Also when another program kept removing files while they arrived.
        Some("chunks_lost") => "Part of this got lost. Send it again.",
        Some("digest_mismatch" | "bad_content") => {
            "Part of this was damaged on the way. Send it again."
        }
        _ => "This didn't arrive. Send it again.",
    }
    .to_owned()
}

/// Whether something only gets better when a person does something.
pub fn needs_person(trouble: &Trouble) -> bool {
    match trouble {
        Trouble::DiskFull { .. }
        | Trouble::FolderMissing { .. }
        | Trouble::FolderForbidden { .. }
        | Trouble::FileMissing { .. }
        | Trouble::FileForbidden { .. }
        | Trouble::UntrustedSender
        | Trouble::Other { .. } => true,
        Trouble::Offline
        | Trouble::ServerBusy
        | Trouble::QuotaFull
        | Trouble::FileLocked { .. }
        | Trouble::UnverifiedReceipt => false,
    }
}

pub fn trouble_words(trouble: &Trouble) -> String {
    match trouble {
        Trouble::Offline => "Waiting for the connection".to_owned(),
        Trouble::ServerBusy => "The server is busy. Plop keeps trying.".to_owned(),
        Trouble::QuotaFull => "The server is full. Plop keeps trying.".to_owned(),
        Trouble::DiskFull { needed: 0, .. } => "The drive is full. Free up some space.".to_owned(),
        Trouble::DiskFull { needed, free } => format!(
            "The drive is too full: this needs {}, and {} is free.",
            size(*needed),
            size(*free)
        ),
        Trouble::FolderMissing { folder } => format!(
            "Plop can't reach {}. Connect the drive, or choose another folder in Settings.",
            folder.display()
        ),
        Trouble::FolderForbidden { folder } => format!(
            "Windows doesn't let Plop write in {}. Choose another folder in Settings.",
            folder.display()
        ),
        Trouble::FileLocked { path } => format!(
            "Another program is using {}. Plop keeps trying.",
            file_name(path)
        ),
        Trouble::FileMissing { path } => format!("{} isn't there any more.", file_name(path)),
        Trouble::FileForbidden { path } => format!(
            "Windows doesn't let Plop read {}. Change its permissions in File Explorer, or cancel this.",
            file_name(path)
        ),
        Trouble::UntrustedSender => {
            "This came from a device you haven't approved, so Plop didn't open it.".to_owned()
        }
        Trouble::UnverifiedReceipt => "Waiting for the other device to confirm".to_owned(),
        Trouble::Other { message } => plain(message),
    }
}

/// What a failing database means. The engine's own message starts with where it comes from.
pub fn database_words(problem: &str) -> String {
    let why = problem.strip_prefix("Database: ").unwrap_or(problem);
    format!(
        "Plop can't save anything, so nothing arrives: {}",
        plain(why)
    )
}

pub fn file_name(path: &std::path::Path) -> String {
    plain(&path.file_name().unwrap_or_default().to_string_lossy())
}

/// How the connection is, in a few words, and whether trying again by hand makes sense.
pub fn connection(connection: &Connection) -> (Tone, &'static str, Option<&'static str>) {
    match connection {
        Connection::Online => (Tone::Good, "Connected", None),
        Connection::Connecting => (Tone::Calm, "Connecting…", None),
        Connection::Offline => (Tone::Calm, "Offline", None),
        Connection::Retrying { .. } => (Tone::Calm, "Offline", Some("Try now")),
        Connection::TooOld => (Tone::Bad, "Needs an update", Some("Update Plop")),
        Connection::Replaced => (Tone::Bad, "Open in another copy", Some("Use this one")),
    }
}

/// What the tray icon tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Connected,
    Offline,
    /// Plop needs the person. The words say what for.
    Attention(String),
}

/// How Plop as a whole is doing. `set_up` is false until the first-run steps are done.
pub fn standing(snapshot: &Snapshot, set_up: bool) -> Standing {
    let attention = |words: &str| Standing::Attention(words.to_owned());
    match &snapshot.account {
        Account::SignedOut { .. } if set_up => return attention("sign in again"),
        Account::SignedOut { .. } => return attention("finish setting up"),
        Account::Waiting(_) => return attention("approve this PC on another device"),
        Account::Ready(_) => {}
    }
    match snapshot.connection {
        Connection::TooOld => return attention("needs an update"),
        Connection::Replaced => return attention("open in another copy"),
        _ => {}
    }
    if let Some(device) = snapshot.devices.iter().find(|d| d.waiting) {
        return Standing::Attention(format!("{} wants to join", plain(&device.name)));
    }
    if snapshot.database_problem.is_some() {
        return attention("can't save what arrives");
    }
    let is_stuck = |direction| {
        snapshot.transfers.iter().any(|t| {
            t.direction == direction
                && !t.state.is_finished()
                && t.trouble.as_ref().is_some_and(needs_person)
        })
    };
    if is_stuck(Direction::Incoming) {
        return attention("something can't arrive");
    }
    if is_stuck(Direction::Outgoing) {
        return attention("something can't be sent");
    }
    match snapshot.connection {
        Connection::Online => Standing::Connected,
        _ => Standing::Offline,
    }
}

/// Whether quitting now would interrupt something. What's stuck doesn't count.
pub fn is_transferring(snapshot: &Snapshot) -> bool {
    snapshot.transfers.iter().any(|t| {
        matches!(
            t.state,
            TransferState::Receiving | TransferState::Saving | TransferState::Sending
        ) && t.trouble.is_none()
    })
}

/// Whether a device can be reached now, in a word or two.
pub fn presence(device: &Device) -> (Tone, &'static str) {
    match (device.online, device.push) {
        (true, _) => (Tone::Good, "Online"),
        (false, true) => (Tone::Calm, "Asleep"),
        (false, false) => (Tone::Calm, "Offline"),
    }
}

pub fn device_kind(device: &Device) -> &'static str {
    match (device.kind.as_str(), device.platform.as_str()) {
        ("desktop", "windows") => "Windows PC",
        ("desktop", _) => "Computer",
        ("extension", _) => "Browser extension",
        (_, "ios") => "iPhone",
        (_, "android") => "Android phone",
        (_, "windows" | "macos" | "linux") => "Browser on a computer",
        _ => "Browser",
    }
}

/// A device's name, with its short code when another device has the same one.
pub fn device_name(snapshot: &Snapshot, id: &Id) -> String {
    name_of(snapshot, id, usize::MAX)
}

/// The same for a list or a sentence, which a long name would make hard to read.
pub fn short_device_name(snapshot: &Snapshot, id: &Id) -> String {
    name_of(snapshot, id, SHORT_NAME)
}

fn name_of(snapshot: &Snapshot, id: &Id, longest: usize) -> String {
    let Some(device) = snapshot.devices.iter().find(|d| d.id == *id) else {
        return format!("a removed device ({})", id.short());
    };
    let name = plain(&device.name);
    let has_double = |d: &Device| d.id != *id && plain(&d.name) == name;
    let has_double = snapshot.devices.iter().any(has_double);
    let name = shorten(&name, longest);
    if has_double {
        format!("{name} ({})", id.short())
    } else {
        name
    }
}

/// Who approved a device: `Approved by this PC and iPhone`.
pub fn approved_by(snapshot: &Snapshot, by: &[Id]) -> Option<String> {
    let names: Vec<String> = by
        .iter()
        .map(|id| match snapshot.devices.iter().find(|d| d.id == *id) {
            Some(device) if device.this_device => "this PC".to_owned(),
            _ => device_name(snapshot, id),
        })
        .collect();
    (!names.is_empty()).then(|| format!("Approved by {}", list(&names)))
}

/// Why the person has to sign in again. None for the first time.
pub fn signed_out_words(why: Option<SignedOut>) -> Option<&'static str> {
    Some(match why? {
        SignedOut::Expired => "You were signed out. Sign in again to keep receiving.",
        SignedOut::Removed => {
            "Another device removed this PC from the account or turned it away. Sign in to add it. Files you already received are still here."
        }
        SignedOut::KeysLost => {
            "Windows lost this PC's sign-in, so it has to be added again. Files you already received are still here."
        }
        SignedOut::TooManyAttempts => {
            "The numbers didn't match three times. Sign in again to start over."
        }
    })
}

pub fn comparison_end_words(end: ComparisonEnd, name: &str) -> String {
    match end {
        ComparisonEnd::Rejected => format!("{name} wasn't added."),
        ComparisonEnd::Tampered => format!(
            "The check with {name} failed, so it wasn't added. Someone may be interfering with your connection. Try another network."
        ),
        ComparisonEnd::Replaced => {
            format!("Another of your devices is comparing numbers with {name}.")
        }
        ComparisonEnd::TooManyAttempts => {
            format!("The check with {name} failed three times. Sign in on {name} again.")
        }
    }
}

/// A problem in words for people. The engine's own message starts with where it comes from, which
/// is for the log.
pub fn problem_words(problem: &Problem) -> String {
    let code = match &problem.kind {
        ProblemKind::Offline => {
            return "Plop can't reach the server. Check your internet connection.".to_owned();
        }
        ProblemKind::Server(code) => code.as_str(),
        _ => "",
    };
    match code {
        "forbidden" => "That username or password isn't right.",
        "invalid_code" => "That code isn't right, or it was already used.",
        "conflict" => "That name is taken. Choose another one.",
        "rate_limited" => "Too many tries. Wait a minute, then try again.",
        "client_too_old" => "This version of Plop is too old. Update it, then try again.",
        "internal" | "unavailable" => "The server has a problem. Try again in a few minutes.",
        _ => {
            let message = &problem.message;
            let without_source = message.strip_prefix("Server: ").unwrap_or(message);
            return plain(without_source);
        }
    }
    .to_owned()
}

fn is_photo(name: &str) -> bool {
    let ending = name.rsplit('.').next().unwrap_or_default();
    matches!(
        ending.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "heic" | "heif" | "webp" | "gif" | "avif" | "dng"
    )
}

/// Whether there are photos and nothing but photos.
pub fn are_photos(files: &[TransferFile]) -> bool {
    !files.is_empty() && files.iter().all(|file| is_photo(&file.name))
}

/// What a button that copies says, where there's also another one or not.
pub fn copy_words(part: Part, photos: usize, is_alone: bool) -> &'static str {
    match part {
        _ if is_alone => "Copy",
        Part::Text => "Copy text",
        Part::Photos if photos == 1 => "Copy photo",
        Part::Photos => "Copy photos",
    }
}

/// What several files are called together.
pub fn files_words(names: &[&str]) -> String {
    if names.iter().all(|name| is_photo(name)) {
        count(names.len(), "photo", "photos")
    } else {
        count(names.len(), "file", "files")
    }
}

#[cfg(test)]
pub mod tests {
    use plop_core::{Sending, Settings, SignedIn};

    use super::*;

    pub fn id(number: u8) -> Id {
        plop_core::Id::from_slice(&[number; 16]).unwrap()
    }

    pub fn arrived(number: u8, text: Option<&str>, files: &[&str]) -> Transfer {
        Transfer {
            id: id(number),
            direction: Direction::Incoming,
            peer: id(200),
            peer_name: "iPhone".into(),
            state: TransferState::Delivered,
            reason: None,
            trouble: None,
            text: text.map(str::to_owned),
            tags: vec![],
            files: files
                .iter()
                .map(|name| TransferFile {
                    name: (*name).into(),
                    size: 2048,
                    path: None,
                })
                .collect(),
            total_bytes: 2048,
            done_bytes: 2048,
            folder: Some(r"C:\Plop\1".into()),
            added_at: 1,
            finished_at: Some(2),
            expires_at: None,
        }
    }

    pub fn device(number: u8, name: &str) -> Device {
        Device {
            id: id(number),
            name: name.into(),
            kind: "web".into(),
            platform: "ios".into(),
            this_device: number == 1,
            trusted: true,
            waiting: false,
            online: true,
            push: false,
            can_receive: true,
            max_file_bytes: None,
            keys_refused: false,
            approved_by: vec![],
            default_destination: None,
            last_seen_at: Some(1),
        }
    }

    pub fn ready() -> Snapshot {
        Snapshot {
            account: Account::Ready(SignedIn {
                server: "https://plop.example/".into(),
                username: "sam".into(),
                account: id(9),
                device: id(1),
                device_name: "Desk".into(),
            }),
            connection: Connection::Online,
            devices: vec![device(1, "Desk"), device(2, "iPhone")],
            invite: None,
            comparison: None,
            transfers: vec![],
            sending: Sending::default(),
            settings: Settings {
                receive_folder: r"C:\Plop".into(),
                library_keeps: None,
            },
            database_problem: None,
        }
    }

    #[test]
    fn what_arrived_offers_what_fits_it() {
        let offers = |t: &Transfer| card(t, false).offers;
        let copy = Offer::Copy(Part::Text);
        assert_eq!(
            offers(&arrived(1, Some("hi"), &[])),
            std::slice::from_ref(&copy)
        );
        let link = "https://a.example/x";
        let one = card(&arrived(1, Some(link), &[]), false);
        assert_eq!(one.name, "Link");
        assert_eq!(one.offers, [Offer::OpenLink(link.into()), copy.clone()]);
        let two = arrived(1, Some("https://a.example https://b.example"), &[]);
        assert_eq!(offers(&two), std::slice::from_ref(&copy));
        let files = card(&arrived(1, Some("look"), &["a", "b", "c", "d", "e"]), false);
        assert_eq!(files.offers, [Offer::OpenFolder, copy.clone()]);
        let photo = Offer::Copy(Part::Photos);
        let photos = arrived(1, None, &["a.jpg", "b.HEIC"]);
        assert_eq!(offers(&photos), [Offer::OpenFolder, photo.clone()]);
        let both = arrived(1, Some("Us"), &["a.jpg"]);
        assert_eq!(offers(&both), [Offer::OpenFolder, photo, copy]);
        let mixed = arrived(1, None, &["a.jpg", "b.pdf"]);
        assert_eq!(offers(&mixed), [Offer::OpenFolder]);
        assert_eq!((files.files.len(), files.more_files), (4, 1));
        assert_eq!(files.name, "5 files");
        assert_eq!(files.state, (Tone::Good, "Delivered".into()));
        assert_eq!(files.why, None);
    }

    #[test]
    fn a_long_message_is_folded_and_never_shown_without_end() {
        let short = card(&arrived(1, Some("hi"), &[]), false);
        assert_eq!((short.folded, short.is_cut), (None, false));

        let long = arrived(1, Some(&"a line\n".repeat(20)), &[]);
        let lines = |card: &Card| card.text.as_ref().unwrap().lines().count();
        let folded = card(&long, false);
        assert_eq!((lines(&folded), folded.folded), (6, Some(true)));
        let whole = card(&long, true);
        assert_eq!((lines(&whole), whole.folded), (20, Some(false)));
        assert!(!whole.is_cut);

        let huge = card(&arrived(1, Some(&"a line\n".repeat(87_000)), &[]), true);
        assert_eq!((lines(&huge), huge.is_cut), (200, true));

        // A link is offered only once it can be seen.
        let below = arrived(
            1,
            Some(&format!("{}https://a.example", "\n.".repeat(9))),
            &[],
        );
        assert_eq!(card(&below, false).offers, [Offer::Copy(Part::Text)]);
        assert_eq!(card(&below, true).offers.len(), 2);
    }

    #[test]
    fn a_transfer_on_its_way_shows_progress_or_what_is_wrong() {
        let mut transfer = arrived(1, None, &["film.mp4"]);
        transfer.state = TransferState::Receiving;
        transfer.total_bytes = 10 << 20;
        transfer.done_bytes = 10_485_759;
        let shown = card(&transfer, false);
        // Never 100% before it's done.
        assert_eq!(shown.state, (Tone::Calm, "99%".into()));
        assert_eq!(shown.offers, [Offer::Decline]);

        transfer.trouble = Some(Trouble::DiskFull {
            needed: 10 << 20,
            free: 1 << 20,
        });
        let shown = card(&transfer, false);
        assert_eq!(shown.state, (Tone::Warning, "Low storage".into()));
        assert!(shown.why.unwrap().contains("10 MB"));
        assert_eq!(shown.offers, [Offer::TryAgain, Offer::Decline]);
    }

    fn outgoing(number: u8, state: TransferState) -> Transfer {
        let mut transfer = arrived(number, None, &["a.jpg"]);
        transfer.direction = Direction::Outgoing;
        transfer.peer = id(2);
        transfer.state = state;
        transfer.folder = None;
        transfer.files[0].path = Some(r"C:\Pictures\a.jpg".into());
        transfer
    }

    #[test]
    fn what_was_sent_shows_its_true_state() {
        let shown = |change: &dyn Fn(&mut Transfer)| {
            let mut transfer = outgoing(1, TransferState::Sending);
            transfer.done_bytes = 0;
            change(&mut transfer);
            let mut snapshot = ready();
            snapshot.transfers = vec![transfer];
            let pasted = Pasted {
                folder: Path::new(r"C:\Plop\pasted"),
                kept: &HashSet::from([r"C:\Plop\pasted\kept.png".into()]),
            };
            let mut cards = sent(&snapshot, &HashSet::new(), pasted, 0, &TimeZone::UTC);
            cards.pop().unwrap()
        };
        let preparing = shown(&|_| {});
        assert_eq!(preparing.peer, "To iPhone");
        assert_eq!(preparing.state, (Tone::Calm, "Preparing".into()));
        assert_eq!(preparing.offers, [Offer::Cancel, Offer::OpenFolder]);
        assert_eq!(shown(&|t| t.done_bytes = 1024).state.1, "50%");

        let waiting = shown(&|t| {
            t.state = TransferState::Sent;
            t.expires_at = Some(86_400);
        });
        assert_eq!(waiting.state.1, "Waiting");
        assert_eq!(
            waiting.why.as_deref(),
            Some("iPhone hasn't picked it up yet. The server keeps it until tomorrow, 00:00.")
        );
        assert_eq!(waiting.progress, None);
        // The server says it's delivered, but the phone's receipt doesn't.
        let unproven = shown(&|t| {
            t.state = TransferState::Sent;
            t.trouble = Some(Trouble::UnverifiedReceipt);
        });
        assert_eq!(unproven.state.1, "Waiting");

        let failed = shown(&|t| {
            t.state = TransferState::Failed;
            t.reason = Some("file_changed".into());
        });
        assert_eq!(failed.state, (Tone::Bad, "Didn't send".into()));
        assert!(failed.why.unwrap().contains("changed while"));
        assert_eq!(failed.offers, [Offer::SendAgain, Offer::OpenFolder]);

        let delivered = |change: &dyn Fn(&mut Transfer)| {
            shown(&|t| {
                t.state = TransferState::Delivered;
                change(t);
            })
        };
        assert_eq!(delivered(&|_| {}).state, (Tone::Good, "Delivered".into()));
        // Nobody to send it to any more, and nothing to send any more.
        assert_eq!(delivered(&|t| t.peer = id(77)).offers, [Offer::OpenFolder]);
        let pasted = |t: &mut Transfer| t.files[0].path = Some(r"C:\Plop\pasted\1.png".into());
        assert_eq!(delivered(&pasted).offers, []);

        // A pasted picture that didn't get there can be sent as long as it's kept.
        let expired = |picture: &str| {
            shown(&|t| {
                t.state = TransferState::Expired;
                t.text = Some("Look at this".into());
                t.files[0].path = Some(format!(r"C:\Plop\pasted\{picture}").into());
            })
        };
        let kept = expired("kept.png");
        let copy = Offer::Copy(Part::Text);
        assert_eq!(kept.offers, [Offer::SendAgain, copy.clone()]);
        let words = "iPhone didn't pick it up in time.";
        assert_eq!(kept.why.unwrap(), format!("{words} Send it again."));
        let gone = expired("gone.png");
        assert_eq!(gone.offers, [copy], "the message is still there");
        assert_eq!(gone.why.unwrap(), words);

        let unfinished = shown(&|t| {
            t.state = TransferState::Expired;
            t.reason = Some("never_uploaded".into());
        });
        let words = "This PC couldn't finish sending it in time. Send it again.";
        assert_eq!(unfinished.why.as_deref(), Some(words));
    }

    #[test]
    fn what_is_under_way_comes_first() {
        let mut snapshot = ready();
        snapshot.transfers = vec![
            outgoing(1, TransferState::Delivered),
            arrived(2, None, &["b.jpg"]),
            outgoing(3, TransferState::Sent),
            outgoing(4, TransferState::Failed),
            outgoing(5, TransferState::Sending),
        ];
        let pasted = Pasted {
            folder: Path::new("nowhere"),
            kept: &HashSet::new(),
        };
        let cards = sent(&snapshot, &HashSet::new(), pasted, 0, &TimeZone::UTC);
        let ids: Vec<Id> = cards.iter().map(|card| card.id).collect();
        assert_eq!(ids, [3, 5, 1, 4].map(id));
        assert_eq!(received(&snapshot, &HashSet::new()).len(), 1);
    }

    #[test]
    fn the_tray_asks_for_what_matters_most() {
        let mut snapshot = ready();
        assert_eq!(standing(&snapshot, true), Standing::Connected);
        snapshot.connection = Connection::Connecting;
        assert_eq!(standing(&snapshot, true), Standing::Offline);

        let mut stuck = arrived(1, None, &["a"]);
        stuck.state = TransferState::Receiving;
        stuck.trouble = Some(Trouble::Offline);
        snapshot.transfers = vec![stuck.clone()];
        assert_eq!(standing(&snapshot, true), Standing::Offline);
        stuck.trouble = Some(Trouble::DiskFull { needed: 0, free: 0 });
        snapshot.transfers = vec![stuck];
        assert!(matches!(standing(&snapshot, true), Standing::Attention(_)));
        snapshot.database_problem = Some("Database: disk I/O error.".into());
        assert_eq!(
            standing(&snapshot, true),
            Standing::Attention("can't save what arrives".into())
        );

        let mut waiting = device(3, "Pixel");
        waiting.waiting = true;
        snapshot.devices.push(waiting);
        assert_eq!(
            standing(&snapshot, true),
            Standing::Attention("Pixel wants to join".into())
        );
        snapshot.account = Account::SignedOut { why: None };
        assert_eq!(
            standing(&snapshot, false),
            Standing::Attention("finish setting up".into())
        );
    }

    #[test]
    fn quitting_only_interrupts_what_is_moving() {
        let mut snapshot = ready();
        snapshot.transfers = vec![arrived(1, None, &["a"])];
        assert!(!is_transferring(&snapshot));
        snapshot.transfers[0].state = TransferState::Receiving;
        assert!(is_transferring(&snapshot));
        snapshot.transfers[0].trouble = Some(Trouble::Offline);
        assert!(!is_transferring(&snapshot));
    }

    #[test]
    fn problems_are_told_in_plain_words() {
        let words = |kind, message: &str| {
            problem_words(&Problem {
                kind,
                message: message.into(),
            })
        };
        let server = |code: &str| ProblemKind::Server(code.into());
        assert_eq!(
            words(server("forbidden"), "Server: forbidden"),
            "That username or password isn't right."
        );
        assert_eq!(
            words(
                server("invalid_request"),
                "Server: The password is too short."
            ),
            "The password is too short."
        );
        assert_eq!(
            words(ProblemKind::Refused, "Give this device a name."),
            "Give this device a name."
        );
    }

    #[test]
    fn devices_are_described_in_plain_words() {
        let snapshot = ready();
        assert_eq!(device_kind(&snapshot.devices[1]), "iPhone");
        assert_eq!(
            approved_by(&snapshot, &[id(1), id(2)]).as_deref(),
            Some("Approved by this PC and iPhone")
        );
        assert_eq!(approved_by(&snapshot, &[]), None);
        let mut doubled = snapshot.clone();
        doubled.devices.push(device(0xab, "iPhone"));
        assert_eq!(device_name(&doubled, &id(0xab)), "iPhone (ABAB ABAB)");
        doubled.devices[1].name = "iPhone\u{200b}".into();
        assert_eq!(device_name(&doubled, &id(0xab)), "iPhone (ABAB ABAB)");
        assert_eq!(device_name(&doubled, &id(1)), "Desk");
        assert_eq!(files_words(&["a.JPG", "b.heic"]), "2 photos");
        assert_eq!(files_words(&["a.jpg", "b.pdf"]), "2 files");
    }
}
