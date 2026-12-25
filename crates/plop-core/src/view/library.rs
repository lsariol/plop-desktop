//! The library: what was received here and sent from here, and the tags on it.
//!
//! Reading goes through the [`Engine`](crate::Engine)'s own functions, a page at a time, and
//! never through the snapshot. [`Event::Library`](crate::Event::Library) and
//! [`Event::Tags`](crate::Event::Tags) say when to read again.

use std::path::PathBuf;

use jiff::civil::Date;
use plop_protocol::Id;
use serde::{Deserialize, Serialize};

use super::{Direction, Recipient, TransferRoute, TransferState};
pub use crate::kinds::Kind;

/// How many characters of a message an [`Item`] has.
pub const ITEM_TEXT: usize = 600;
/// How many links and files an [`Item`] has.
pub const ITEM_LINKS: usize = 3;
pub const ITEM_FILES: usize = 4;
/// How many tags the account may have.
pub const MOST_TAGS: usize = 500;

/// Something that was received or sent, short enough for a list. What's still on its way isn't in
/// the library yet: the snapshot has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: Id,
    pub direction: Direction,
    /// The device at the other end.
    pub peer: Id,
    /// What that device is called now, or was when it was last known.
    pub peer_name: String,
    pub state: TransferState,
    /// Why it failed, as in [`Transfer::reason`](crate::Transfer::reason).
    pub reason: Option<String>,
    /// When it began to arrive or was sent, in seconds since 1970. It never changes.
    pub at: i64,
    /// The first [`ITEM_TEXT`] characters of the message.
    pub text: Option<String>,
    pub text_is_cut: bool,
    /// The first [`ITEM_LINKS`] web addresses of the whole message, `http` and `https` only.
    pub links: Vec<String>,
    /// All files, or if there are more than [`ITEM_FILES`], the best to show: pictures and videos
    /// first, then the others, each in their own order.
    pub files: Vec<ItemFile>,
    /// How many there are in all.
    pub file_count: u32,
    pub total_bytes: u64,
    pub kinds: Vec<Kind>,
    /// Live tags, by name.
    pub tags: Vec<Id>,
    pub favorite: bool,
    /// False only for something received that nobody has looked at yet.
    pub read: bool,
    /// Where it was saved. None for a send, and for a receive that failed.
    pub folder: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemFile {
    /// Which of the item's files it is, counted from 0.
    pub position: u32,
    pub name: String,
    pub size: u64,
    pub kind: Kind,
    /// Whether "Open" may be offered. Everything else has "Show in folder" only, since opening it
    /// could run something. Ask [`may_open`](crate::may_open) again right before opening.
    pub may_open: bool,
    /// The file on this PC. None when it was never saved.
    pub path: Option<PathBuf>,
}

/// An item with everything there is about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemDetails {
    pub item: Item,
    /// The whole message.
    pub text: Option<String>,
    pub files: Vec<ItemFile>,
    /// Oldest first.
    pub history: Vec<HistoryEntry>,
    /// Which way it went, how much compressing saved, and how often a piece had to be moved again.
    /// None and zero for one from before these were kept.
    pub route: Option<TransferRoute>,
    pub saved_bytes: u64,
    pub retries: u32,
    /// As in [`Transfer::also_received_by`](crate::Transfer::also_received_by).
    pub also_received_by: Vec<Recipient>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Seconds since 1970.
    pub at: i64,
    pub state: TransferState,
    /// Such as the reason it failed.
    pub detail: Option<String>,
}

/// Which items to find. The empty one finds all of them, but never what's still on its way.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    /// Words from messages, links and the names of files, tags and devices. Each one must be there,
    /// the last one at least as the beginning of a word. Case and accents don't matter.
    pub text: String,
    pub direction: Option<Direction>,
    /// Any of these.
    pub kinds: Vec<Kind>,
    /// Any of these file extensions, such as `pdf`.
    pub formats: Vec<String>,
    /// Any of these at the other end.
    pub devices: Vec<Id>,
    /// All of these.
    pub tags: Vec<Id>,
    pub untagged: bool,
    pub favorites: bool,
    pub unread: bool,
    /// From this moment on, in seconds since 1970.
    pub from: Option<i64>,
    /// Up to but not including this moment.
    pub until: Option<i64>,
    pub order: Order,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    #[default]
    NewestFirst,
    OldestFirst,
}

/// The last item of a page. The next page starts after it, whatever arrives meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub at: i64,
    pub id: Id,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub items: Vec<Item>,
    /// None at the end.
    pub next: Option<Cursor>,
}

/// How many items a day has, by this PC's calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Day {
    pub date: Date,
    pub count: u64,
}

/// What the library can be filtered by, the most frequent first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choices {
    /// Every device in it, also ones that were removed since.
    pub devices: Vec<DeviceChoice>,
    pub formats: Vec<FormatChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceChoice {
    pub id: Id,
    pub name: String,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatChoice {
    /// A file extension in lower case, such as `pdf`.
    pub format: String,
    /// How many items have such a file.
    pub count: u64,
}

/// A file that isn't where it was saved or sent from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingFile {
    pub item: Id,
    pub position: u32,
}

/// One of the account's tags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub id: Id,
    pub name: String,
    /// None also for a color this version doesn't know.
    pub color: Option<TagColor>,
    pub pinned: bool,
    /// How many items here have it, those still on their way included.
    pub count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagColor {
    Red,
    Orange,
    Yellow,
    Green,
    Teal,
    Blue,
    Purple,
    Pink,
}

/// What `Command::ChangeTag` changes about a tag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagChange {
    Name(String),
    Color(Option<TagColor>),
    Pinned(bool),
}

/// Which items to read again. A page that shows none of them stays right.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryChange {
    /// Just became part of the library: it arrived, or the send is over.
    pub added: Vec<Id>,
    pub changed: Vec<Id>,
    /// Not in the library any more.
    pub gone: Vec<Id>,
}

/// Something `Forget` or `DeleteFiles` didn't touch, so its record stays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftAlone {
    pub item: Id,
    /// The file that couldn't be moved to the Recycle Bin. Others of the item may have been.
    pub file: Option<String>,
    /// A sentence for people.
    pub why: String,
}
