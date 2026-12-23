//! What the person has written but not sent: one draft for the Send page and one for Quick Send.
//! They belong to an account and survive restarts.

use std::collections::HashSet;
use std::io::{self, ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use gpui::{ClipboardEntry, ClipboardItem, Image, ImageFormat};
use jiff::ZonedDateTime;
use plop_core::{Id, limits};
use serde::{Deserialize, Serialize};

use crate::present::file_name;
use crate::text::count;

const FILE: &str = "drafts.json";

/// Where a draft is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Page,
    Quick,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    /// The device the person chose. None means the default one.
    pub to: Option<Id>,
    pub text: String,
    pub tags: Vec<String>,
    pub files: Vec<Attached>,
}

/// A file to send, which is read only once it's sent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attached {
    pub path: PathBuf,
    #[serde(skip)]
    pub found: Found,
}

/// What was at a path when Plop last looked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Found {
    #[default]
    NotLooked,
    File {
        size: u64,
    },
    Folder,
    Gone,
    /// Windows doesn't let Plop read it.
    Forbidden,
    /// Such as a network drive that doesn't answer.
    Unreadable,
}

/// Looks at files, which can take long on a network drive.
pub fn look(paths: Vec<PathBuf>) -> Vec<Attached> {
    let look_at = |path: PathBuf| {
        let path = std::path::absolute(&path).unwrap_or(path);
        let look = || {
            let found = std::fs::metadata(&path)?;
            if !found.is_file() {
                return Ok(Found::Folder);
            }
            plop_core::check_readable(&path, &found)?;
            Ok(Found::File { size: found.len() })
        };
        let found = look().unwrap_or_else(|e: io::Error| match e.kind() {
            ErrorKind::NotFound | ErrorKind::NotADirectory => Found::Gone,
            ErrorKind::PermissionDenied => Found::Forbidden,
            _ => Found::Unreadable,
        });
        Attached { path, found }
    };
    paths.into_iter().map(look_at).collect()
}

impl Draft {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.files.is_empty()
    }

    /// The files' sizes, as far as they're known.
    pub fn sizes(&self) -> impl Iterator<Item = u64> {
        self.files.iter().filter_map(|file| match file.found {
            Found::File { size } => Some(size),
            _ => None,
        })
    }

    /// Adds files that aren't in it yet. Answers what couldn't be added, and why.
    pub fn attach(&mut self, files: Vec<Attached>) -> Option<String> {
        // Windows doesn't tell upper and lower case apart.
        let key = |path: &Path| path.to_string_lossy().to_lowercase();
        let mut known: HashSet<String> = self.files.iter().map(|f| key(&f.path)).collect();
        let mut refused = None;
        let mut too_many = 0;
        for file in files {
            let name = file_name(&file.path);
            let problem = match file.found {
                _ if file.path.to_str().is_none() => {
                    format!("{name} has a name that can't be sent. Rename it first.")
                }
                Found::Folder => "Folders can't be sent. Choose the files in them.".to_owned(),
                Found::Gone => format!("{name} isn't there any more."),
                Found::Forbidden => format!(
                    "Windows doesn't let Plop read {name}. Change its permissions in File Explorer, or choose another file."
                ),
                Found::Unreadable => {
                    format!("Plop can't read {name}. Check that you can open it.")
                }
                Found::NotLooked | Found::File { .. } => {
                    if known.contains(&key(&file.path)) {
                        continue;
                    }
                    if self.files.len() < limits::MAX_FILES {
                        known.insert(key(&file.path));
                        self.files.push(file);
                    } else {
                        too_many += 1;
                    }
                    continue;
                }
            };
            refused.get_or_insert(problem);
        }
        if too_many > 0 {
            let left_out = count(too_many, "wasn't added", "weren't added");
            return Some(format!(
                "Plop sends at most {} files at once, so {left_out}.",
                limits::MAX_FILES
            ));
        }
        refused
    }

    /// Adds what was typed as tags, with a comma between two. Answers what's wrong with them.
    pub fn add_tags(&mut self, typed: &str) -> Option<String> {
        for tag in typed.split(',') {
            let tag = tag.split_whitespace().collect::<Vec<_>>().join(" ");
            if tag.is_empty() || self.tags.contains(&tag) {
                continue;
            }
            if tag.chars().count() > limits::MAX_TAG_LENGTH {
                return Some(format!(
                    "A tag has at most {} characters.",
                    limits::MAX_TAG_LENGTH
                ));
            }
            if self.tags.len() == limits::MAX_TAGS {
                return Some(format!("There's room for {} tags.", limits::MAX_TAGS));
            }
            self.tags.push(tag);
        }
        None
    }
}

/// Both drafts, as they're saved.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Drafts {
    pub account: Option<Id>,
    pub page: Draft,
    pub quick: Draft,
}

impl Drafts {
    /// Reads them. A damaged file gives none.
    pub fn load(folder: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(folder.join(FILE)) else {
            return Self::default();
        };
        serde_json::from_str(&text).unwrap_or_else(|e| {
            tracing::warn!(err = %e, "drafts.json can't be read, so the drafts are gone");
            Self::default()
        })
    }

    pub fn save(&self, folder: &Path) -> io::Result<()> {
        let path = folder.join(FILE);
        if self.page == Draft::default() && self.quick == Draft::default() {
            return match std::fs::remove_file(path) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        std::fs::create_dir_all(folder)?;
        let new = folder.join("drafts.json.new");
        std::fs::write(&new, serde_json::to_string(self)?)?;
        std::fs::rename(new, path)
    }
}

/// What pasting does.
#[derive(Clone, Debug, PartialEq)]
pub enum Pasted {
    /// The text box takes it.
    Text,
    Files(Vec<PathBuf>),
    Picture(Image),
}

/// Text wins over a picture: spreadsheets and browsers put a picture beside the text they copy.
pub fn pasted(item: &ClipboardItem) -> Pasted {
    let mut picture = None;
    let mut has_text = false;
    for entry in item.entries() {
        match entry {
            ClipboardEntry::ExternalPaths(paths) if !paths.paths().is_empty() => {
                return Pasted::Files(paths.paths().to_vec());
            }
            ClipboardEntry::ExternalPaths(_) => {}
            ClipboardEntry::String(text) => has_text |= !text.text().is_empty(),
            ClipboardEntry::Image(image) => picture = Some(image),
        }
    }
    match picture.filter(|_| !has_text) {
        Some(picture) => Pasted::Picture(picture.clone()),
        None => Pasted::Text,
    }
}

/// Writes a pasted picture to a file of its own, which gets a name the receiver can read.
pub fn keep_picture(folder: &Path, picture: &Image, now: &ZonedDateTime) -> io::Result<PathBuf> {
    let (ending, converted) = match picture.format {
        ImageFormat::Png => ("png", None),
        ImageFormat::Jpeg => ("jpg", None),
        ImageFormat::Webp => ("webp", None),
        ImageFormat::Gif => ("gif", None),
        ImageFormat::Svg => ("svg", None),
        _ => ("png", Some(plop_os::clipboard::to_png(&picture.bytes)?)),
    };
    let bytes = converted.as_deref().unwrap_or(&picture.bytes);
    std::fs::create_dir_all(folder)?;
    let name = now.strftime("Pasted picture %Y-%m-%d %H.%M.%S").to_string();
    for number in 1..1000 {
        let name = match number {
            1 => format!("{name}.{ending}"),
            _ => format!("{name} ({number}).{ending}"),
        };
        let path = folder.join(name);
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                file.write_all(bytes)?;
                return Ok(path);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// Removes the pasted pictures that nothing needs any more. Answers which ones stay.
pub fn clear_pictures(folder: &Path, needed: &HashSet<PathBuf>) -> HashSet<PathBuf> {
    let pictures = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let (kept, old): (HashSet<_>, HashSet<_>) = pictures
        .map(|entry| entry.path())
        .partition(|picture| needed.contains(picture));
    for picture in old {
        if let Err(e) = std::fs::remove_file(picture) {
            tracing::warn!(err = %e, "a pasted picture couldn't be removed");
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::present::tests::id;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let folder = format!("plop-test-drafts-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        fn file(&self, name: &str, content: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn png() -> Image {
        Image {
            format: ImageFormat::Png,
            bytes: b"png".to_vec(),
            id: 1,
        }
    }

    #[test]
    fn drafts_survive_a_restart_and_leave_nothing_behind() {
        let folder = Folder::new("restart");
        assert_eq!(Drafts::load(&folder.0), Drafts::default());
        let mut drafts = Drafts {
            account: Some(id(9)),
            ..Drafts::default()
        };
        drafts.page.text = "Grüße 👋\nfrom here".into();
        drafts.page.tags = vec!["home".into()];
        drafts.page.files = look(vec![folder.file("Übersicht 日本.txt", b"abc")]);
        drafts.quick.to = Some(id(2));
        drafts.save(&folder.0).unwrap();
        let mut read = Drafts::load(&folder.0);
        // Files are looked at again.
        assert_eq!(read.page.files[0].found, Found::NotLooked);
        read.page.files = look(vec![read.page.files.remove(0).path]);
        assert_eq!(read, drafts);

        (drafts.page, drafts.quick) = Default::default();
        drafts.save(&folder.0).unwrap();
        drafts.save(&folder.0).unwrap();
        assert!(!folder.0.join(FILE).exists());
        std::fs::write(folder.0.join(FILE), "{").unwrap();
        assert_eq!(Drafts::load(&folder.0), Drafts::default());
    }

    #[test]
    fn only_files_are_attached_and_each_once() {
        let folder = Folder::new("attach");
        let file = folder.file("a.txt", b"abc");
        let same = PathBuf::from(file.to_string_lossy().to_uppercase());
        let mut draft = Draft::default();
        assert_eq!(draft.attach(look(vec![file.clone(), same, file])), None);
        assert_eq!(draft.files.len(), 1);
        assert_eq!(draft.sizes().sum::<u64>(), 3);

        let words = draft
            .attach(look(vec![folder.0.clone(), folder.file("b.txt", b"")]))
            .unwrap();
        assert!(words.starts_with("Folders can't be sent"), "{words}");
        assert_eq!(draft.files.len(), 2, "what can be sent is still added");
        let words = draft.attach(look(vec![folder.0.join("gone.txt")])).unwrap();
        assert_eq!(words, "gone.txt isn't there any more.");
    }

    #[test]
    fn a_thousand_files_fit_and_no_more() {
        let many = |from: usize, to: usize| {
            let file = |n| Attached {
                path: format!(r"C:\photos\{n}.jpg").into(),
                found: Found::File { size: 1 },
            };
            (from..to).map(file).collect::<Vec<_>>()
        };
        let mut draft = Draft::default();
        assert_eq!(draft.attach(many(0, 1000)), None);
        let words = draft.attach(many(990, 1003)).unwrap();
        assert_eq!(
            words,
            "Plop sends at most 1000 files at once, so 3 weren't added."
        );
        assert_eq!(draft.files.len(), 1000);
    }

    #[test]
    fn tags_are_tidied_and_limited() {
        let mut draft = Draft::default();
        assert_eq!(draft.add_tags(" home , two  words,home,, "), None);
        assert_eq!(draft.tags, ["home", "two words"]);
        assert_eq!(draft.add_tags(&"ä".repeat(50)), None);
        assert!(draft.add_tags(&"ä".repeat(51)).is_some());
        let more: Vec<String> = (0..17).map(|n| n.to_string()).collect();
        assert_eq!(draft.add_tags(&more.join(",")), None);
        assert_eq!(draft.tags.len(), 20);
        assert!(draft.add_tags("one more").is_some());
        assert_eq!(draft.add_tags("home"), None, "it's there already");
    }

    #[test]
    fn pasting_prefers_files_then_text_then_a_picture() {
        let text = || ClipboardEntry::String(gpui::ClipboardString::new("hi".into()));
        let picture = || ClipboardEntry::Image(png());
        let paths = || {
            let paths = vec![PathBuf::from(r"C:\a.txt")];
            ClipboardEntry::ExternalPaths(gpui::ExternalPaths(paths.into()))
        };
        let of = |entries| pasted(&ClipboardItem { entries });
        assert_eq!(of(vec![text()]), Pasted::Text);
        assert_eq!(of(vec![picture(), text()]), Pasted::Text);
        assert_eq!(of(vec![picture()]), Pasted::Picture(png()));
        assert_eq!(
            of(vec![text(), paths()]),
            Pasted::Files(vec![r"C:\a.txt".into()])
        );
        assert_eq!(of(vec![]), Pasted::Text);
    }

    #[test]
    fn pasted_pictures_stay_as_long_as_they_are_needed() {
        let folder = Folder::new("pictures");
        let pictures = folder.0.join("pasted");
        let now = "2026-12-23T07:42:59[UTC]".parse::<ZonedDateTime>().unwrap();
        let first = keep_picture(&pictures, &png(), &now).unwrap();
        let second = keep_picture(&pictures, &png(), &now).unwrap();
        assert_eq!(file_name(&first), "Pasted picture 2026-12-23 07.42.59.png");
        assert_eq!(
            file_name(&second),
            "Pasted picture 2026-12-23 07.42.59 (2).png"
        );
        let needed = HashSet::from([second.clone(), pictures.join("gone.png")]);
        let kept = clear_pictures(&pictures, &needed);
        assert_eq!(kept, HashSet::from([second.clone()]));
        assert!(!first.exists() && second.exists());
        clear_pictures(&pictures, &HashSet::new());
        assert!(!second.exists());
        clear_pictures(&folder.0.join("never made"), &HashSet::new());
    }
}
