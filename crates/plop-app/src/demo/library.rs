//! The demo's library: the real engine's answers, worked out in memory for a few thousand things.

use std::collections::HashSet;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use plop_core::{
    Choices, Command, Cursor, Day, DeviceChoice, Direction, FormatChoice, HistoryEntry, Id, Item,
    ItemDetails, Kind, LeftAlone, LibraryChange, MissingFile, Page, Problem, ProblemKind, Query,
    Reply, Snapshot, Tag, TagChange, TagColor, TransferState,
};

use super::id;
use crate::library::details_of;
use crate::thumbnails::helper::ending;

/// The numbers of two of the tags.
pub const RECIPES: u8 = 201;
pub const HOLIDAY: u8 = 202;

/// What a command changed.
#[derive(Default)]
pub struct Changed {
    pub library: LibraryChange,
    pub tags: bool,
}

#[derive(Default)]
pub struct Library {
    /// Newest first.
    items: Vec<ItemDetails>,
    tags: Vec<Tag>,
    made: u8,
}

fn kind(name: &str) -> Kind {
    match ending(name).as_str() {
        "jpg" | "jpeg" | "png" | "heic" => Kind::Image,
        "mp4" | "mov" | "avi" => Kind::Video,
        "m4a" | "mp3" => Kind::Audio,
        "pdf" | "pptx" | "docx" | "xlsx" => Kind::Document,
        "zip" => Kind::Archive,
        "exe" => Kind::Program,
        _ => Kind::Other,
    }
}

fn rank(kind: Kind) -> usize {
    match kind {
        Kind::Image => 0,
        Kind::Video => 1,
        _ => 2,
    }
}

fn tag(number: u8, name: &str, color: Option<TagColor>, pinned: bool) -> Tag {
    Tag {
        id: id(number),
        name: name.into(),
        color,
        pinned,
        count: 0,
    }
}

fn refused(kind: ProblemKind, message: &str) -> Problem {
    Problem {
        kind,
        message: message.into(),
    }
}

impl Library {
    /// Everything in the snapshot that's over, with some tags and favorites on it.
    pub fn of(snapshot: &Snapshot) -> Self {
        if snapshot.transfers.is_empty() {
            return Self::default();
        }
        let mut library = Self {
            tags: vec![
                tag(RECIPES, "recipes", Some(TagColor::Orange), true),
                tag(HOLIDAY, "holiday", Some(TagColor::Teal), true),
                tag(203, "work", Some(TagColor::Blue), false),
                tag(204, "to print", None, false),
                tag(205, "receipts", Some(TagColor::Green), false),
                tag(
                    206,
                    "Oma's 80th birthday, all the photos",
                    Some(TagColor::Pink),
                    false,
                ),
            ],
            ..Self::default()
        };
        library.follow(snapshot);
        let newest = library.items.first().map_or(0, |d| d.item.at);
        for details in &mut library.items {
            let item = &mut details.item;
            let text = item.text.as_deref().unwrap_or_default();
            let has = |words: &str| {
                text.contains(words) || item.files.iter().any(|f| f.name.contains(words))
            };
            let tags = [
                ("ancake", RECIPES),
                ("beach", HOLIDAY),
                ("IMG_", HOLIDAY),
                ("budget", 203),
                ("Slides", 203),
                ("Lease", 204),
            ];
            item.tags = tags
                .iter()
                .filter(|(words, _)| has(words))
                .map(|(_, tag)| id(*tag))
                .collect();
            item.favorite = has("Shopping") || has("IMG_1987") || has("pancakes.jpg");
            item.read = item.direction == Direction::Outgoing || item.at < newest - 1300;
        }
        library.count();
        library
    }

    /// Takes in what's over since the last time.
    pub fn follow(&mut self, snapshot: &Snapshot) -> LibraryChange {
        let known: HashSet<Id> = self.items.iter().map(|d| d.item.id).collect();
        let over = snapshot.transfers.iter();
        let over = over.filter(|t| t.state.is_finished() && !known.contains(&t.id));
        let new: Vec<ItemDetails> = over
            .map(|transfer| {
                let mut details = details_of(transfer);
                for file in &mut details.files {
                    file.kind = kind(&file.name);
                    let path = file.path.as_deref();
                    file.may_open = path.is_some_and(plop_core::may_open);
                }
                let mut best = details.files.clone();
                if best.len() > plop_core::ITEM_FILES {
                    best.sort_by_key(|file| rank(file.kind));
                    best.truncate(plop_core::ITEM_FILES);
                }
                let mut kinds: Vec<Kind> = Vec::new();
                for file in &details.files {
                    if !kinds.contains(&file.kind) {
                        kinds.push(file.kind);
                    }
                }
                if details.text.is_some() {
                    kinds.push(Kind::Text);
                }
                if !details.item.links.is_empty() {
                    kinds.push(Kind::Link);
                }
                let ended = |state, after| HistoryEntry {
                    at: transfer.added_at + after,
                    state,
                    detail: None,
                };
                details.history = match transfer.direction {
                    Direction::Incoming => vec![ended(transfer.state, 0)],
                    Direction::Outgoing => vec![
                        ended(TransferState::Sending, 0),
                        ended(TransferState::Sent, 40),
                        ended(transfer.state, 65),
                    ],
                };
                (details.item.files, details.item.kinds) = (best, kinds);
                details
            })
            .collect();
        let added = new.iter().map(|d| d.item.id).collect();
        self.items.extend(new);
        self.items
            .sort_by_key(|d| std::cmp::Reverse((d.item.at, d.item.id)));
        self.count();
        LibraryChange {
            added,
            ..LibraryChange::default()
        }
    }

    fn count(&mut self) {
        for tag in &mut self.tags {
            let has = |d: &&ItemDetails| d.item.tags.contains(&tag.id);
            tag.count = self.items.iter().filter(has).count() as u64;
        }
    }

    fn matches(&self, item: &Item, query: &Query) -> bool {
        let any =
            |wanted: &[Kind]| wanted.is_empty() || wanted.iter().any(|k| item.kinds.contains(k));
        let names = item
            .tags
            .iter()
            .filter_map(|id| self.tags.iter().find(|t| t.id == *id));
        let mut words = item.text.clone().unwrap_or_default() + " " + &item.peer_name;
        names.for_each(|tag| words += &format!(" {}", tag.name));
        item.files
            .iter()
            .for_each(|file| words += &format!(" {}", file.name));
        let words = words.to_lowercase();
        query
            .direction
            .is_none_or(|direction| item.direction == direction)
            && any(&query.kinds)
            && (query.devices.is_empty() || query.devices.contains(&item.peer))
            && query.tags.iter().all(|tag| item.tags.contains(tag))
            && (!query.untagged || item.tags.is_empty())
            && (!query.favorites || item.favorite)
            && (!query.unread || !item.read)
            && query.from.is_none_or(|from| item.at >= from)
            && query.until.is_none_or(|until| item.at < until)
            && query
                .text
                .to_lowercase()
                .split_whitespace()
                .all(|word| words.contains(word))
    }

    pub fn page(&self, query: &Query, after: Option<Cursor>, most: usize) -> Page {
        let is_after = |item: &Item| after.is_none_or(|c| (item.at, item.id) < (c.at, c.id));
        let items = self.items.iter().map(|details| &details.item);
        let mut items = items.filter(|item| is_after(item) && self.matches(item, query));
        let page: Vec<Item> = items.by_ref().take(most).cloned().collect();
        let next = items.next().and(page.last()).map(|item| Cursor {
            at: item.at,
            id: item.id,
        });
        Page { items: page, next }
    }

    pub fn days(&self, query: &Query) -> Vec<Day> {
        let zone = TimeZone::system();
        let mut days: Vec<Day> = Vec::new();
        for details in self.items.iter().filter(|d| self.matches(&d.item, query)) {
            let at = Timestamp::from_second(details.item.at).unwrap_or_default();
            let date = at.to_zoned_datetime(zone.clone()).date();
            match days.last_mut().filter(|day| day.date == date) {
                Some(day) => day.count += 1,
                None => days.push(Day { date, count: 1 }),
            }
        }
        days
    }

    pub fn choices(&self) -> Choices {
        let mut choices = Choices::default();
        for details in &self.items {
            let item = &details.item;
            match choices.devices.iter_mut().find(|d| d.id == item.peer) {
                Some(device) => device.count += 1,
                None => choices.devices.push(DeviceChoice {
                    id: item.peer,
                    name: item.peer_name.clone(),
                    count: 1,
                }),
            }
            for format in details.files.iter().map(|file| ending(&file.name)) {
                match choices.formats.iter_mut().find(|f| f.format == format) {
                    Some(known) => known.count += 1,
                    None => choices.formats.push(FormatChoice { format, count: 1 }),
                }
            }
        }
        choices
    }

    pub fn item(&self, id: Id) -> Option<ItemDetails> {
        self.items.iter().find(|d| d.item.id == id).cloned()
    }

    pub fn missing_files(&self, items: &[Id]) -> Vec<MissingFile> {
        let items = self.items.iter().filter(|d| items.contains(&d.item.id));
        let files = items.flat_map(|d| d.files.iter().map(|file| (d.item.id, file)));
        let missing =
            files.filter(|(_, file)| file.path.as_ref().is_some_and(|path| !path.exists()));
        missing
            .map(|(item, file)| MissingFile {
                item,
                position: file.position,
            })
            .collect()
    }

    pub fn tags(&self) -> Vec<Tag> {
        let mut tags = self.tags.clone();
        tags.sort_by_key(|tag| (!tag.pinned, tag.name.to_lowercase()));
        tags
    }

    pub fn suggest_tags(&self, typed: &str) -> Vec<Tag> {
        let typed = typed.trim().to_lowercase();
        let mut tags = self.tags();
        tags.retain(|tag| tag.name.to_lowercase().contains(&typed));
        tags.truncate(8);
        tags
    }

    /// Carries out a command about the library. None for any other.
    pub fn carry_out(&mut self, command: &Command) -> Option<(Result<Reply, Problem>, Changed)> {
        let mut changed = Changed::default();
        let mut reply = Reply::Done;
        match command {
            Command::SetTags { items, add, remove } => {
                self.change(items, |item| {
                    item.tags
                        .retain(|tag| !remove.contains(tag) && !add.contains(tag));
                    item.tags.extend(add);
                });
                (changed.library.changed, changed.tags) = (items.clone(), true);
            }
            Command::SetFavorite { items, on } => {
                self.change(items, |item| item.favorite = *on);
                changed.library.changed = items.clone();
            }
            Command::SetRead { items, on } => {
                self.change(items, |item| {
                    item.read = *on || item.direction == Direction::Outgoing
                });
                changed.library.changed = items.clone();
            }
            Command::Forget { items } | Command::DeleteFiles { items } => {
                let is_open = |d: &ItemDetails| {
                    matches!(command, Command::DeleteFiles { .. })
                        && d.files.iter().any(|file| file.name.starts_with("budget"))
                };
                let there = self.items.iter().filter(|d| items.contains(&d.item.id));
                let left: Vec<LeftAlone> = there
                    .filter(|d| is_open(d))
                    .map(|d| LeftAlone {
                        item: d.item.id,
                        file: Some(d.files[0].name.clone()),
                        why: "Disk: another program has it open. Try again later.".into(),
                    })
                    .collect();
                let stays = |id: &Id| left.iter().any(|left| left.item == *id);
                self.items
                    .retain(|d| !items.contains(&d.item.id) || stays(&d.item.id));
                changed.library.gone = items.iter().filter(|id| !stays(id)).copied().collect();
                changed.tags = true;
                reply = Reply::LeftAlone(left);
            }
            Command::Locate {
                item,
                position,
                path,
            } => {
                for details in self.items.iter_mut().filter(|d| d.item.id == *item) {
                    let files = details.files.iter_mut().chain(&mut details.item.files);
                    for file in files.filter(|file| file.position == *position) {
                        file.path = Some(path.clone());
                    }
                }
                changed.library.changed = vec![*item];
            }
            Command::CreateTag { name, color } => {
                changed.tags = true;
                reply = Reply::Tag(match self.named(name) {
                    Some(id) => id,
                    None => {
                        self.made += 1;
                        let tag = tag(210 + self.made, name.trim(), *color, false);
                        self.tags.push(tag);
                        id(210 + self.made)
                    }
                });
            }
            Command::ChangeTag { tag, change } => {
                if let TagChange::Name(name) = change
                    && let Some(other) = self.named(name).filter(|other| other != tag)
                {
                    let problem =
                        refused(ProblemKind::TagExists(other), "Another tag has that name.");
                    return Some((Err(problem), changed));
                }
                for tag in self.tags.iter_mut().filter(|known| known.id == *tag) {
                    match change {
                        TagChange::Name(name) => tag.name = name.trim().to_owned(),
                        TagChange::Color(color) => tag.color = *color,
                        TagChange::Pinned(pinned) => tag.pinned = *pinned,
                    }
                }
                changed.tags = true;
            }
            Command::MergeTags { tag, into } => {
                for details in self.items.iter_mut().filter(|d| d.item.tags.contains(tag)) {
                    details
                        .item
                        .tags
                        .retain(|known| known != tag && known != into);
                    details.item.tags.push(*into);
                    changed.library.changed.push(details.item.id);
                }
                self.tags.retain(|known| known.id != *tag);
                changed.tags = true;
            }
            Command::DeleteTag { tag } => {
                for details in self.items.iter_mut().filter(|d| d.item.tags.contains(tag)) {
                    details.item.tags.retain(|known| known != tag);
                    changed.library.changed.push(details.item.id);
                }
                self.tags.retain(|known| known.id != *tag);
                changed.tags = true;
            }
            Command::ExportLibrary { .. } => {
                let items = self.items.len() as u64;
                reply = Reply::Exported { items };
            }
            _ => return None,
        }
        self.count();
        Some((Ok(reply), changed))
    }

    fn change(&mut self, items: &[Id], change: impl Fn(&mut Item)) {
        let chosen = self.items.iter_mut().filter(|d| items.contains(&d.item.id));
        chosen.for_each(|details| change(&mut details.item));
    }

    fn named(&self, name: &str) -> Option<Id> {
        let name = name.trim().to_lowercase();
        let tag = self.tags.iter().find(|tag| tag.name.to_lowercase() == name);
        tag.map(|tag| tag.id)
    }
}
