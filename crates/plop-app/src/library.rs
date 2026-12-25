//! What the library shows of something: the picture on its tile and the words below it.

pub mod catalog;
pub mod filter;

use std::path::Path;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use plop_core::{
    Direction, ITEM_TEXT, Id, Item, ItemDetails, ItemFile, Kind, Tag, TagColor, Transfer,
    TransferFile, TransferState,
};

use crate::dates;
use crate::present::{Card, Tone};
use crate::text::{self, plain, shorten, show};
use crate::thumbnails::File;
use crate::thumbnails::helper::ending;

/// Pictures on a tile before "+12".
pub const MOST_PICTURES: usize = 4;
/// Lines and characters of a message that can fit on a tile.
const WORDS: (usize, usize) = (9, 260);
/// Characters of a message that's still on its way in which links are looked for. It can be long,
/// and this happens each time it's drawn.
const LINKS_WITHIN: usize = 4000;
/// A message up to this long is written large.
const FEW_WORDS: usize = 48;
/// Characters of a message as a title, more than a line has room for.
const TITLE: usize = 120;

/// What a file is that isn't in the library yet. The engine knows the others better.
fn kind(name: &str) -> Kind {
    match ending(name).as_str() {
        "jpg" | "jpeg" | "png" | "heic" | "heif" | "webp" | "gif" | "avif" | "dng" | "bmp"
        | "tif" | "tiff" => Kind::Image,
        "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" | "wmv" | "3gp" | "mts" => Kind::Video,
        _ => Kind::Other,
    }
}

/// The better a kind is to look at, the lower.
fn rank(kind: Kind) -> usize {
    let best = [Kind::Image, Kind::Video, Kind::Audio, Kind::Document];
    best.iter().position(|k| *k == kind).unwrap_or(best.len())
}

/// Something still on its way, as if it were in the library.
pub fn item_of(transfer: &Transfer) -> Item {
    let files = details_files(transfer);
    let mut kinds: Vec<Kind> = Vec::new();
    for file in &files {
        if !kinds.contains(&file.kind) {
            kinds.push(file.kind);
        }
    }
    let text = transfer.text.as_deref().unwrap_or_default();
    Item {
        id: transfer.id,
        direction: transfer.direction,
        peer: transfer.peer,
        peer_name: transfer.peer_name.clone(),
        state: transfer.state,
        reason: transfer.reason.clone(),
        at: transfer.added_at,
        text: Some(text.chars().take(ITEM_TEXT).collect()).filter(|t: &String| !t.is_empty()),
        text_is_cut: text.chars().nth(ITEM_TEXT).is_some(),
        links: plop_core::links(beginning(text), 1),
        file_count: files.len() as u32,
        files,
        total_bytes: transfer.total_bytes,
        kinds,
        tags: vec![],
        favorite: false,
        read: true,
        folder: transfer.folder.clone(),
    }
}

/// The part of a text that's looked through, without a word that's cut off.
fn beginning(text: &str) -> &str {
    match text.char_indices().nth(LINKS_WITHIN) {
        Some((end, _)) => {
            let last = text[..end].rfind(char::is_whitespace);
            &text[..last.unwrap_or(0)]
        }
        None => text,
    }
}

fn details_files(transfer: &Transfer) -> Vec<ItemFile> {
    let files = transfer.files.iter().enumerate();
    files
        .map(|(at, file)| ItemFile {
            position: at as u32,
            name: file.name.clone(),
            size: file.size,
            kind: kind(&file.name),
            // What was sent is the person's own, but what's arriving isn't checked yet.
            may_open: transfer.direction == Direction::Outgoing
                && file.path.as_deref().is_some_and(plop_core::may_open),
            path: file.path.clone(),
        })
        .collect()
}

pub fn details_of(transfer: &Transfer) -> ItemDetails {
    let item = item_of(transfer);
    ItemDetails {
        text: transfer.text.clone(),
        files: item.files.clone(),
        history: vec![],
        route: transfer.route,
        saved_bytes: transfer.saved_bytes,
        retries: transfer.retries,
        also_received_by: transfer.also_received_by.clone(),
        item,
    }
}

/// Something in the library as the transfer it was.
pub fn transfer_of(item: &Item, text: Option<&String>, files: &[ItemFile]) -> Transfer {
    Transfer {
        id: item.id,
        direction: item.direction,
        peer: item.peer,
        peer_name: item.peer_name.clone(),
        state: item.state,
        reason: item.reason.clone(),
        trouble: None,
        text: text.cloned(),
        tags: vec![],
        files: files
            .iter()
            .map(|file| TransferFile {
                name: file.name.clone(),
                size: file.size,
                done_bytes: file.size,
                path: file.path.clone(),
            })
            .collect(),
        total_bytes: item.total_bytes,
        done_bytes: item.total_bytes,
        stage: None,
        bytes_per_second: None,
        seconds_left: None,
        saved_bytes: 0,
        retries: 0,
        route: None,
        redirect_to: None,
        also_received_by: vec![],
        folder: item.folder.clone(),
        added_at: item.at,
        finished_at: Some(item.at),
        expires_at: None,
    }
}

/// One of an item's files, as a tile needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shot {
    pub file: File,
    pub kind: Kind,
}

/// What fills a tile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Face {
    Words {
        text: String,
        is_short: bool,
    },
    Link {
        site: String,
        /// The rest of its address.
        page: String,
    },
    Files {
        /// The best first.
        shots: Vec<Shot>,
        more: usize,
    },
}

/// What follows the site in a link. All of it if anything is before the site.
fn page(link: &str) -> &str {
    let address = link.split_once("://").map_or(link, |(_, address)| address);
    let after = address.strip_prefix("www.").unwrap_or(address);
    match after.strip_prefix(site(link)) {
        Some("/") => "",
        Some(page) => page,
        None => address,
    }
}

/// A tag as it's shown. Its color never stands alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagLook {
    pub name: String,
    pub color: Option<TagColor>,
}

/// Something sent or received, as the library shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Thing {
    pub id: Id,
    pub face: Face,
    pub title: String,
    /// The same where the picture is too small to read anything on it.
    pub title_alone: String,
    /// `From iPhone`.
    pub peer: String,
    /// The time of the day it's listed under.
    pub time: String,
    pub size: Option<String>,
    /// How it's going. None for what simply arrived.
    pub state: Option<(Tone, String)>,
    pub why: Option<String>,
    pub progress: Option<f32>,
    pub rate: Option<String>,
    pub time_left: Option<String>,
    pub is_paused: bool,
    pub is_favorite: bool,
    pub is_unread: bool,
    pub tags: Vec<TagLook>,
    /// What a screen reader says for all of it.
    pub spoken: String,
}

/// What something is called where there's no picture beside it.
pub fn title_alone(item: &Item) -> String {
    match face(item) {
        Face::Link { site, .. } => site,
        Face::Files { .. } if words(item).is_empty() || hides_program(item) => files_title(item),
        _ => words(item),
    }
}

/// Whatever is said about a program, its own name has to show: a message can call it a photo.
fn hides_program(item: &Item) -> bool {
    let has_program = item.kinds.contains(&Kind::Program) || item.files.iter().any(may_run);
    has_program && !words(item).is_empty()
}

fn may_run(file: &ItemFile) -> bool {
    // The kind isn't known yet while it's on its way.
    let is_strange = file.kind == Kind::Other && !plop_core::may_open(Path::new(&file.name));
    file.kind == Kind::Program || is_strange
}

/// The beginning of its message, on one line.
fn words(item: &Item) -> String {
    let words = item.text.as_deref().map(str::trim).unwrap_or_default();
    plain(&shorten(words, TITLE))
}

pub fn thing(item: &Item, card: Card, all_tags: &[Tag], now: i64, zone: &TimeZone) -> Thing {
    let face = face(item);
    let title_alone = title_alone(item);
    let title = match &face {
        Face::Words { .. } => "Message".to_owned(),
        Face::Link { .. } => "Link".to_owned(),
        Face::Files { .. } => title_alone.clone(),
    };
    let is_plain = item.direction == Direction::Incoming && item.state == TransferState::Delivered;
    let kind = match (&face, item.file_count) {
        (Face::Words { .. }, _) => "Message",
        (Face::Link { .. }, _) => "Link",
        (Face::Files { .. }, 1) => "File",
        (Face::Files { .. }, _) => "Files",
    };
    let tags: Vec<TagLook> = tag_looks(&item.tags, all_tags);
    let state = (!is_plain).then(|| card.state.clone());
    let spoken = [
        Some(format!("{kind}: {title_alone}")),
        hides_program(item).then(|| words(item)),
        Some(card.peer.clone()),
        Some(text::when_in_sentence(item.at, now, zone)),
        (!item.read).then(|| "new".to_owned()),
        item.favorite.then(|| "favorite".to_owned()),
        state.as_ref().map(|(_, words)| words.clone()),
        card.why.clone(),
        (!tags.is_empty()).then(|| {
            let names: Vec<&str> = tags.iter().map(|tag| tag.name.as_str()).collect();
            format!("tagged {}", names.join(", "))
        }),
    ];
    Thing {
        id: item.id,
        title,
        title_alone,
        peer: card.peer,
        time: time(item.at, zone),
        size: (item.file_count > 0).then(|| text::size(item.total_bytes)),
        state,
        why: card.why,
        progress: card.progress,
        rate: card.rate,
        time_left: card.time_left,
        is_paused: card.is_paused,
        is_favorite: item.favorite,
        is_unread: !item.read,
        spoken: spoken.into_iter().flatten().collect::<Vec<_>>().join(", "),
        tags,
        face,
    }
}

pub fn tag_looks(tags: &[Id], all: &[Tag]) -> Vec<TagLook> {
    let found = tags
        .iter()
        .filter_map(|id| all.iter().find(|t| t.id == *id));
    found
        .map(|tag| TagLook {
            name: plain(&tag.name),
            color: tag.color,
        })
        .collect()
}

pub fn shot(file: &ItemFile) -> Shot {
    Shot {
        kind: file.kind,
        file: File {
            path: file.path.clone(),
            ending: ending(&file.name),
        },
    }
}

fn face(item: &Item) -> Face {
    if item.file_count == 0 {
        let text = item.text.as_deref().unwrap_or_default().trim();
        let shown = show(text, WORDS.0, WORDS.1);
        return match &shown.links[..] {
            [link] if link == text => Face::Link {
                site: site(link).to_owned(),
                page: page(link).to_owned(),
            },
            _ => Face::Words {
                is_short: shown.text.chars().count() <= FEW_WORDS
                    && shown.text.lines().count() <= 3,
                text: shown.text,
            },
        };
    }
    let mut shots: Vec<Shot> = item.files.iter().map(shot).collect();
    // Keeps the order of those that are equally good.
    shots.sort_by_key(|shot| rank(shot.kind));
    shots.truncate(MOST_PICTURES);
    let more = (item.file_count as usize).saturating_sub(shots.len());
    Face::Files { shots, more }
}

/// `example.com` for `https://www.example.com/a`.
fn site(link: &str) -> &str {
    let rest = link.split_once("://").map_or(link, |(_, rest)| rest);
    let host = rest.split(['/', '\\', '?', '#']).next().unwrap_or(rest);
    // Before an @ is a user name, which can look like another site.
    let host = host.rsplit('@').next().unwrap_or(host);
    host.strip_prefix("www.").unwrap_or(host)
}

/// What several files are called together, never only how many there are.
pub fn files_title(item: &Item) -> String {
    let only = |wanted: Kind| {
        let is_other = |kind: &Kind| ![wanted, Kind::Text, Kind::Link].contains(kind);
        !item.kinds.iter().any(is_other)
    };
    let many = item.file_count;
    let best = item.files.iter().min_by_key(|file| {
        let is_hidden = hides_program(item) && may_run(file);
        (!is_hidden, rank(file.kind))
    });
    let best = best.map(|file| plain(&file.name)).unwrap_or_default();
    match many {
        0 | 1 => best,
        _ if only(Kind::Image) => format!("{many} photos"),
        _ if only(Kind::Video) => format!("{many} videos"),
        _ => format!("{best} and {} more", many - 1),
    }
}

/// Splits a name so that its ending stays in sight when the rest has no room: an ending is what
/// tells a photo from a program. With several files, it's how many more there are.
pub fn split_ending(name: &str) -> (&str, &str) {
    let first = name.strip_suffix(" more").and_then(|name| {
        let (first, more) = name.rsplit_once(" and ")?;
        more.parse::<usize>().is_ok().then_some(first)
    });
    if let Some(first) = first {
        return name.split_at(first.len());
    }
    match name.rfind('.') {
        Some(at) if at > 0 && name.len() - at <= 8 && !name[at..].contains(' ') => {
            name.split_at(at)
        }
        _ => (name, ""),
    }
}

fn time(at: i64, zone: &TimeZone) -> String {
    let time = Timestamp::from_second(at).ok();
    let time = time.map(|time| time.to_zoned_datetime(zone.clone()));
    time.map_or(String::new(), |time| dates::time(time.time()))
}

/// Things below one title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub title: String,
    pub count: usize,
}

/// What a day is called.
pub fn day_title(day: Date, today: Date) -> String {
    if day == today {
        "Today".to_owned()
    } else if today.yesterday().is_ok_and(|yesterday| yesterday == day) {
        "Yesterday".to_owned()
    } else if day.year() == today.year() {
        dates::weekday_and_day(day)
    } else {
        dates::date(day)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::tests::like_america;
    use crate::present::received_card;
    use crate::present::tests::arrived;

    fn shown(text: Option<&str>, files: &[&str]) -> Thing {
        let transfer = arrived(1, text, files);
        let card = received_card(&transfer, false);
        thing(&item_of(&transfer), card, &[], 2, &TimeZone::UTC)
    }

    #[test]
    fn a_tile_shows_what_was_sent() {
        let words = shown(Some(" Bring milk\n"), &[]);
        let is_short = true;
        let text = "Bring milk".to_owned();
        assert_eq!(words.face, Face::Words { text, is_short });
        assert_eq!(words.title, "Message");
        assert_eq!(words.title_alone, "Bring milk");
        assert_eq!(words.spoken, "Message: Bring milk, From iPhone, just now");

        let link = shown(Some("https://www.example.com/a?b=1"), &[]);
        let (site, page) = ("example.com".into(), "/a?b=1".into());
        assert_eq!(link.face, Face::Link { site, page });
        assert_eq!(super::page("https://example.com/"), "");
        let trick = "https://bank.example@example.com/b";
        assert_eq!(super::site(trick), "example.com");
        assert_eq!(super::page(trick), "bank.example@example.com/b");
        let both = shown(Some("See https://example.com"), &[]);
        assert!(matches!(both.face, Face::Words { .. }));
    }

    #[test]
    fn the_best_files_come_first_and_the_rest_is_counted() {
        let files = ["a.pdf", "b.MOV", "c.zip", "d.jpg", "e.exe", "f.heic"];
        let mixed = shown(None, &files);
        let Face::Files { shots, more } = &mixed.face else {
            panic!("{mixed:?}");
        };
        let endings: Vec<_> = shots.iter().map(|shot| &shot.file.ending[..]).collect();
        assert_eq!((endings, *more), (vec!["jpg", "heic", "mov", "pdf"], 2));
        assert_eq!(mixed.title, "d.jpg and 5 more");
        assert_eq!(shown(None, &["a.jpg", "b.png"]).title, "2 photos");
        assert_eq!(shown(None, &["a.jpg"]).title, "a.jpg");
        assert_eq!(shown(Some("Us two"), &["a.jpg"]).title, "Us two");
    }

    #[test]
    fn a_message_never_hides_the_name_of_a_program() {
        let program = shown(Some("Our photos.jpg"), &["photos.jpg.exe"]);
        assert_eq!(program.title, "photos.jpg.exe");
        assert_eq!(program.title_alone, "photos.jpg.exe");
        let spoken = "File: photos.jpg.exe, Our photos.jpg, From iPhone, just now";
        assert_eq!(program.spoken, spoken);
        let hidden = shown(Some("Us two"), &["a.jpg", "b.jpg", "c.exe"]);
        assert_eq!(hidden.title, "c.exe and 2 more");
    }

    #[test]
    fn links_are_looked_for_only_at_the_beginning() {
        let links = |text: &str| item_of(&arrived(1, Some(text), &[])).links;
        let before = "word ".repeat(790);
        assert_eq!(links(&format!("{before} https://example.com/a")).len(), 1);
        // Half an address is another address.
        let cut = format!("{before} https://example.com/{}", "a".repeat(200));
        assert!(links(&cut).is_empty());
        assert!(links(&format!("{before}{before} https://example.com")).is_empty());
    }

    #[test]
    fn an_ending_stays_in_sight() {
        assert_eq!(split_ending("photo.jpg.exe"), ("photo.jpg", ".exe"));
        assert_eq!(split_ending("2 photos"), ("2 photos", ""));
        assert_eq!(split_ending("a.pdf and 2 more"), ("a.pdf", " and 2 more"));
        assert_eq!(split_ending(".gitignore"), (".gitignore", ""));
        assert_eq!(split_ending("Look at this. Now"), ("Look at this. Now", ""));
    }

    #[test]
    fn many_files_are_counted_though_only_a_few_are_known() {
        let files: Vec<String> = (0..60).map(|n| format!("{n}.jpg")).collect();
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        let transfer = arrived(1, None, &files);
        let mut item = item_of(&transfer);
        item.files.truncate(4);
        let title = |item: &Item| {
            let thing = thing(
                item,
                received_card(&transfer, false),
                &[],
                2,
                &TimeZone::UTC,
            );
            let Face::Files { shots, more } = &thing.face else {
                panic!("{thing:?}");
            };
            assert_eq!((shots.len(), *more), (4, 56));
            thing.title
        };
        assert_eq!(title(&item), "60 photos");
        // A document that isn't among the first four.
        item.kinds.push(Kind::Document);
        assert_eq!(title(&item), "0.jpg and 59 more");
    }

    #[test]
    fn days_have_the_names_people_use() {
        let title = |day: &str| day_title(day.parse().unwrap(), "2026-12-22".parse().unwrap());
        assert_eq!(title("2026-12-22"), "Today");
        assert_eq!(title("2026-12-21"), "Yesterday");
        assert_eq!(title("2026-12-05"), "Saturday, 5 December");
        assert_eq!(title("2025-12-05"), "5 December 2025");
        like_america();
        assert_eq!(title("2026-12-05"), "Saturday, December 5");
        assert_eq!(title("2025-12-05"), "December 5, 2025");
        assert_eq!(time(14 * 3600 + 300, &TimeZone::UTC), "2:05 PM");
    }
}
