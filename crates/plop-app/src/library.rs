//! What the library shows of a transfer: the picture on its tile and the words below it.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use plop_core::{Direction, Id, Transfer, TransferFile, TransferState};

use crate::present::{Card, Tone};
use crate::text::{self, plain, shorten, show};
use crate::thumbnails::File;
use crate::thumbnails::helper::ending;

/// Pictures on a tile before "+12".
pub const MOST_PICTURES: usize = 4;
/// Lines and characters of a message that can fit on a tile.
const WORDS: (usize, usize) = (9, 260);
/// A message up to this long is written large.
const FEW_WORDS: usize = 48;
/// Characters of a message as a title, more than a line has room for.
const TITLE: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Image,
    Video,
    Audio,
    Document,
    Archive,
    Program,
    Other,
}

pub fn kind(name: &str) -> Kind {
    match ending(name).as_str() {
        "jpg" | "jpeg" | "png" | "heic" | "heif" | "webp" | "gif" | "avif" | "dng" | "bmp"
        | "tif" | "tiff" | "jxl" | "svg" => Kind::Image,
        "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" | "wmv" | "3gp" | "mts" => Kind::Video,
        "mp3" | "m4a" | "aac" | "wav" | "flac" | "ogg" | "opus" | "wma" => Kind::Audio,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
        | "rtf" | "txt" | "md" | "csv" => Kind::Document,
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "zst" => Kind::Archive,
        "exe" | "msi" | "msix" | "bat" | "cmd" | "com" | "scr" | "ps1" | "vbs" | "js" | "jar"
        | "lnk" | "reg" | "hta" | "appx" | "url" => Kind::Program,
        _ => Kind::Other,
    }
}

/// One of a transfer's files, as a tile needs it.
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

/// A transfer as the library shows it.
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
    /// What a screen reader says for all of it.
    pub spoken: String,
}

pub fn thing(transfer: &Transfer, card: Card, now: i64, zone: &TimeZone) -> Thing {
    let face = face(transfer);
    let words = transfer.text.as_deref().map(str::trim).unwrap_or_default();
    let words = plain(&shorten(words, TITLE));
    let (title, title_alone) = match &face {
        Face::Words { .. } => ("Message".to_owned(), words),
        Face::Link { site, .. } => ("Link".to_owned(), site.clone()),
        Face::Files { .. } => {
            let title = match words.is_empty() {
                true => files_title(&transfer.files),
                false => words,
            };
            (title.clone(), title)
        }
    };
    let is_plain =
        transfer.direction == Direction::Incoming && transfer.state == TransferState::Delivered;
    let kind = match (&face, &transfer.files[..]) {
        (Face::Words { .. }, _) => "Message",
        (Face::Link { .. }, _) => "Link",
        (Face::Files { .. }, [_]) => "File",
        (Face::Files { .. }, _) => "Files",
    };
    let state = (!is_plain).then(|| card.state.clone());
    let spoken = [
        Some(format!("{kind}: {title_alone}")),
        Some(card.peer.clone()),
        Some(text::when_in_sentence(transfer.added_at, now, zone)),
        state.as_ref().map(|(_, words)| words.clone()),
        card.why.clone(),
    ];
    Thing {
        id: transfer.id,
        title,
        title_alone,
        peer: card.peer,
        time: time(transfer.added_at, zone),
        size: (!transfer.files.is_empty()).then(|| text::size(transfer.total_bytes)),
        state,
        why: card.why,
        progress: card.progress,
        spoken: spoken.into_iter().flatten().collect::<Vec<_>>().join(", "),
        face,
    }
}

fn face(transfer: &Transfer) -> Face {
    if transfer.files.is_empty() {
        let text = transfer.text.as_deref().unwrap_or_default().trim();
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
    let mut shots: Vec<Shot> = transfer
        .files
        .iter()
        .map(|file| Shot {
            kind: kind(&file.name),
            file: File {
                path: file.path.clone(),
                ending: ending(&file.name),
            },
        })
        .collect();
    let more = shots.len().saturating_sub(MOST_PICTURES);
    // Keeps the order of those that are equally good.
    shots.sort_by_key(|shot| shot.kind);
    shots.truncate(MOST_PICTURES);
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
fn files_title(files: &[TransferFile]) -> String {
    let all = |wanted: Kind| files.iter().all(|file| kind(&file.name) == wanted);
    let many = files.len();
    let best = files.iter().min_by_key(|file| kind(&file.name));
    let best = best.map(|file| plain(&file.name)).unwrap_or_default();
    match many {
        0 | 1 => best,
        _ if all(Kind::Image) => format!("{many} photos"),
        _ if all(Kind::Video) => format!("{many} videos"),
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
    time.map_or(String::new(), |time| time.strftime("%H:%M").to_string())
}

/// Things below one title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub title: String,
    pub count: usize,
}

/// The transfers of a page as they're listed, as places in `transfers`: first what's under way,
/// then each day's, newest first.
pub fn arrange(
    transfers: &[Transfer],
    direction: Direction,
    now: i64,
    zone: &TimeZone,
) -> (Vec<usize>, Vec<Group>) {
    let listed = (0..transfers.len()).filter(|at| transfers[*at].direction == direction);
    let (mut order, mut over): (Vec<usize>, Vec<usize>) =
        listed.partition(|at| !transfers[*at].state.is_finished());
    over.sort_by_key(|at| std::cmp::Reverse(transfers[*at].added_at));
    let mut groups = Vec::new();
    if !order.is_empty() {
        groups.push(Group {
            title: "On the way".to_owned(),
            count: order.len(),
        });
    }
    let day = |at| {
        let time = Timestamp::from_second(at).unwrap_or_default();
        time.to_zoned_datetime(zone.clone()).date()
    };
    let today = day(now);
    let mut before = None;
    for at in over {
        let day = day(transfers[at].added_at);
        if before.replace(day) != Some(day) {
            let title = day_title(day, today);
            groups.push(Group { title, count: 0 });
        }
        if let Some(group) = groups.last_mut() {
            group.count += 1;
        }
        order.push(at);
    }
    (order, groups)
}

fn day_title(day: Date, today: Date) -> String {
    if day == today {
        "Today".to_owned()
    } else if today.yesterday().is_ok_and(|yesterday| yesterday == day) {
        "Yesterday".to_owned()
    } else if day.year() == today.year() {
        day.strftime("%A, %-d %B").to_string()
    } else {
        day.strftime("%-d %B %Y").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::present::received_card;
    use crate::present::tests::{arrived, id};

    fn shown(text: Option<&str>, files: &[&str]) -> Thing {
        let transfer = arrived(1, text, files);
        let card = received_card(&transfer, false);
        thing(&transfer, card, 2, &TimeZone::UTC)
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
    fn a_disguised_program_is_one_and_shows_its_ending() {
        assert_eq!(kind("photo.jpg.exe"), Kind::Program);
        assert_eq!(split_ending("photo.jpg.exe"), ("photo.jpg", ".exe"));
        assert_eq!(split_ending("2 photos"), ("2 photos", ""));
        assert_eq!(split_ending("a.pdf and 2 more"), ("a.pdf", " and 2 more"));
        assert_eq!(split_ending(".gitignore"), (".gitignore", ""));
        assert_eq!(split_ending("Look at this. Now"), ("Look at this. Now", ""));
    }

    #[test]
    fn days_follow_what_is_under_way() {
        let at = |text: &str| text.parse::<Timestamp>().unwrap().as_second();
        let now = at("2026-12-22T18:30:00Z");
        let zone = TimeZone::fixed(jiff::tz::offset(-6));
        let times = [
            "2026-12-22T17:00:00Z",
            // Still yesterday at UTC-6.
            "2026-12-22T05:59:00Z",
            "2026-12-21T18:00:00Z",
            "2026-12-05T18:00:00Z",
            "2025-12-05T18:00:00Z",
        ];
        let mut transfers: Vec<Transfer> = (1..)
            .zip(times)
            .map(|(number, time)| {
                let mut transfer = arrived(number, Some("hi"), &[]);
                transfer.added_at = at(time);
                transfer
            })
            .collect();
        transfers.push(arrived(9, None, &["a.jpg"]));
        transfers[5].state = TransferState::Receiving;
        let (order, groups) = arrange(&transfers, Direction::Incoming, now, &zone);
        assert_eq!(transfers[order[0]].id, id(9));
        assert_eq!(order, [5, 0, 1, 2, 3, 4]);
        let titles: Vec<_> = groups.iter().map(|g| (&g.title[..], g.count)).collect();
        assert_eq!(
            titles,
            [
                ("On the way", 1),
                ("Today", 1),
                ("Yesterday", 2),
                ("Saturday, 5 December", 1),
                ("5 December 2025", 1),
            ]
        );
        assert!(
            arrange(&transfers, Direction::Outgoing, now, &zone)
                .0
                .is_empty()
        );
    }
}
