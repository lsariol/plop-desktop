//! What something is, worked out from names only. Nothing is opened or run to find out.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// What an item or a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A message with more in it than web addresses.
    Text,
    Link,
    Image,
    Video,
    Audio,
    /// PDF, office files and plain text.
    Document,
    Archive,
    /// Anything Windows would run, or that could make it run something.
    Program,
    Other,
}

/// Each kind has the bit of its place here in the database, so new ones go to the end.
const KINDS: [Kind; 9] = [
    Kind::Text,
    Kind::Link,
    Kind::Image,
    Kind::Video,
    Kind::Audio,
    Kind::Document,
    Kind::Archive,
    Kind::Program,
    Kind::Other,
];

/// Longer endings are part of the name.
const MOST_FORMAT: usize = 17;

const IMAGES: &[&str] = &[
    "avif", "bmp", "gif", "heic", "heif", "ico", "jfif", "jpeg", "jpg", "png", "tif", "tiff",
    "webp",
];
/// Pictures whose usual programs also run what's written in them, or are unknown.
const OTHER_IMAGES: &[&str] = &[
    "arw", "cr2", "cr3", "dng", "jxl", "nef", "orf", "psd", "raf", "rw2", "svg", "svgz",
];
const VIDEOS: &[&str] = &[
    "3g2", "3gp", "avi", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "mts", "ogv", "webm",
    "wmv",
];
const SOUNDS: &[&str] = &[
    "aac", "aif", "aiff", "amr", "caf", "flac", "m4a", "mid", "midi", "mp3", "oga", "ogg", "opus",
    "wav", "wma",
];
/// Compressed by their own format, so compressing them again only costs time.
const COMPRESSED: &[&str] = &[
    "3gp", "7z", "aac", "apk", "avif", "bz2", "cab", "docx", "epub", "flac", "gif", "gz", "heic",
    "heif", "jar", "jfif", "jpeg", "jpg", "jxl", "lz4", "lzh", "m2ts", "m4a", "m4v", "mkv", "mov",
    "mp3", "mp4", "mpeg", "mpg", "mts", "odp", "ods", "odt", "oga", "ogg", "ogv", "opus", "png",
    "pptx", "rar", "svgz", "tbz2", "tgz", "txz", "webm", "webp", "wma", "wmv", "xlsx", "xz", "zip",
    "zst",
];
/// Documents that hold nothing to run.
const PLAIN_DOCUMENTS: &[&str] = &["log", "md", "pdf", "text", "txt"];
const DOCUMENTS: &[&str] = &[
    "csv", "doc", "docm", "docx", "dot", "dotm", "dotx", "epub", "htm", "html", "key", "mht",
    "mhtml", "numbers", "odg", "odp", "ods", "odt", "pages", "pot", "potm", "potx", "pps", "ppsm",
    "ppsx", "ppt", "pptm", "pptx", "rtf", "tsv", "vcf", "xls", "xlsb", "xlsm", "xlsx", "xlt",
    "xltm", "xltx", "xps",
];
const ARCHIVES: &[&str] = &[
    "7z", "bz2", "cab", "gz", "img", "iso", "lz", "lz4", "lzh", "rar", "tar", "tbz2", "tgz", "txz",
    "vhd", "vhdx", "xz", "z", "zip", "zst",
];
const PROGRAMS: &[&str] = &[
    "ade",
    "adp",
    "apk",
    "app",
    "appinstaller",
    "application",
    "appref-ms",
    "appx",
    "appxbundle",
    "bas",
    "bat",
    "chm",
    "cmd",
    "com",
    "command",
    "cpl",
    "crt",
    "deb",
    "desktop",
    "diagcab",
    "dll",
    "dmg",
    "drv",
    "exe",
    "fxp",
    "gadget",
    "hlp",
    "hta",
    "inf",
    "ins",
    "ipa",
    "isp",
    "jar",
    "jnlp",
    "js",
    "jse",
    "ksh",
    "lib",
    "library-ms",
    "lnk",
    "mad",
    "maf",
    "mda",
    "mdb",
    "mde",
    "mjs",
    "msc",
    "msh",
    "msh1",
    "msh2",
    "msi",
    "msix",
    "msixbundle",
    "msp",
    "mst",
    "ocx",
    "ops",
    "osd",
    "pcd",
    "pif",
    "pkg",
    "pl",
    "plg",
    "prf",
    "prg",
    "ps1",
    "ps1xml",
    "ps2",
    "ps2xml",
    "psc1",
    "psc2",
    "psd1",
    "psm1",
    "py",
    "pyc",
    "pyo",
    "pyw",
    "pyz",
    "rb",
    "rdp",
    "reg",
    "rpm",
    "scf",
    "scr",
    "sct",
    "search-ms",
    "settingcontent-ms",
    "sh",
    "shb",
    "shs",
    "slk",
    "sys",
    "theme",
    "themepack",
    "url",
    "vb",
    "vbe",
    "vbp",
    "vbs",
    "vsmacros",
    "vsto",
    "website",
    "wsb",
    "wsc",
    "wsf",
    "wsh",
    "xbap",
    "xll",
    "xnk",
];

/// Whether a file's name says that compressing it would only cost time.
pub(crate) fn is_compressed(name: &str) -> bool {
    format(name).is_some_and(|format| COMPRESSED.contains(&&*format))
}

/// What Windows takes for a name's extension, in lower case. Dots and spaces at the end don't
/// count, as for Windows, so they can't hide one.
pub(crate) fn format(name: &str) -> Option<String> {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let (stem, extension) = name.trim_end_matches(['.', ' ']).rsplit_once('.')?;
    let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let is_format = !stem.is_empty()
        && (1..=MOST_FORMAT).contains(&extension.len())
        && extension.chars().all(is_plain);
    is_format.then(|| extension.to_ascii_lowercase())
}

/// What a file is. The sender's media type counts only where the name says nothing.
pub(crate) fn of_file(name: &str, media_type: Option<&str>) -> Kind {
    let format = format(name);
    let is_in = |known: &[&[&str]]| {
        let format = format.as_deref().unwrap_or_default();
        known.iter().any(|formats| formats.contains(&format))
    };
    if is_in(&[PROGRAMS]) {
        Kind::Program
    } else if is_in(&[IMAGES, OTHER_IMAGES]) {
        Kind::Image
    } else if is_in(&[VIDEOS]) {
        Kind::Video
    } else if is_in(&[SOUNDS]) {
        Kind::Audio
    } else if is_in(&[PLAIN_DOCUMENTS, DOCUMENTS]) {
        Kind::Document
    } else if is_in(&[ARCHIVES]) {
        Kind::Archive
    } else {
        media_type.map_or(Kind::Other, of_media_type)
    }
}

fn of_media_type(media_type: &str) -> Kind {
    let media_type = media_type.trim().to_ascii_lowercase();
    match media_type.split(['/', ';']).next().unwrap_or_default() {
        "image" => Kind::Image,
        "video" => Kind::Video,
        "audio" => Kind::Audio,
        _ if media_type.starts_with("text/plain") => Kind::Document,
        _ if media_type == "application/pdf" => Kind::Document,
        _ if media_type == "application/zip" => Kind::Archive,
        _ => Kind::Other,
    }
}

/// Whether opening a file by its name can only show or play it. Pictures, video, audio, PDF and
/// plain text can; everything else is only shown in its folder.
pub fn may_open(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let is_strange = |c: char| {
        c.is_control()
            || matches!(
                c,
                '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            )
            || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | ':')
    };
    if name.contains(is_strange) || name.ends_with(['.', ' ']) {
        return false;
    }
    let openable = [IMAGES, VIDEOS, SOUNDS, PLAIN_DOCUMENTS];
    format(name).is_some_and(|format| openable.iter().any(|known| known.contains(&&*format)))
}

/// What an item is, from its message and what its files are.
pub(crate) fn of_item(text: Option<&str>, files: impl IntoIterator<Item = Kind>) -> Vec<Kind> {
    let text = text.unwrap_or_default();
    let links = links(text, usize::MAX);
    let mut found: Vec<Kind> = files.into_iter().collect();
    if !links.is_empty() {
        found.push(Kind::Link);
    }
    let links: HashSet<&str> = links.iter().map(String::as_str).collect();
    if text.split_whitespace().any(|word| !links.contains(word)) {
        found.push(Kind::Text);
    }
    let mut kinds = KINDS.to_vec();
    kinds.retain(|kind| found.contains(kind));
    kinds
}

pub(crate) fn to_bits(kinds: &[Kind]) -> i64 {
    let bit = |kind: &Kind| KINDS.iter().position(|k| k == kind).map_or(0, |at| 1 << at);
    kinds.iter().map(bit).fold(0, |all, bit| all | bit)
}

pub(crate) fn from_bits(bits: i64) -> Vec<Kind> {
    let has = |(at, _): &(usize, &Kind)| bits & (1 << at) != 0;
    let kinds = KINDS.iter().enumerate().filter(has);
    kinds.map(|(_, kind)| *kind).collect()
}

/// The first web addresses in a text, in order. Only `http` and `https`: opening anything else
/// could start a program. One with a name before the host is left out: it looks like the name's own.
pub fn links(text: &str, most: usize) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut known = HashSet::new();
    for word in text.split(|c: char| c.is_whitespace() || c.is_control() || "<>\"`".contains(c)) {
        if found.len() >= most {
            break;
        }
        let lower = word.to_ascii_lowercase();
        let schemes = ["https://", "http://"];
        let Some(start) = schemes.iter().filter_map(|s| lower.find(s)).min() else {
            continue;
        };
        let mut link = &word[start..];
        let (has_round, has_square) = (link.contains('('), link.contains('['));
        loop {
            let trimmed = link.trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '*']);
            // A closing bracket belongs to the link only if it was opened in it.
            let trimmed = match trimmed.chars().last() {
                Some(')') if !has_round => &trimmed[..trimmed.len() - 1],
                Some(']') if !has_square => &trimmed[..trimmed.len() - 1],
                _ => trimmed,
            };
            if trimmed == link {
                break;
            }
            link = trimmed;
        }
        let has_host = link.split_once("://").is_some_and(|(_, rest)| {
            let host = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
            host.starts_with(|c: char| c.is_alphanumeric() || c == '[') && !host.contains('@')
        });
        if has_host && known.insert(link) {
            found.push(link.to_owned());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_that_are_compressed_already_are_known_by_name() {
        for name in ["Trip.MP4", "photo.jpeg", "backup.tar.gz", "Letter.docx"] {
            assert!(is_compressed(name), "{name}");
        }
        for name in ["notes.txt", "disk.iso", "zip", "photo.jpg.bmp"] {
            assert!(!is_compressed(name), "{name}");
        }
    }

    #[test]
    fn a_dangerous_end_counts_whatever_comes_before_it() {
        for name in [
            "photo.jpg.exe",
            "photo.jpg.EXE",
            "photo.jpg.exe. . ",
            "photo.jpg.exe...",
            "photo.jpg                    .scr",
            "photo\u{202e}gpj.exe",
            "invoice.pdf.lnk",
            "holiday.png.url",
            "run.ps1",
            "folder/photo.jpg.bat",
            "x.settingcontent-ms",
            "x.appref-ms",
        ] {
            assert_eq!(of_file(name, Some("image/jpeg")), Kind::Program, "{name:?}");
            assert!(!may_open(Path::new(name)), "{name:?}");
        }
    }

    #[test]
    fn only_what_can_be_shown_or_played_may_be_opened() {
        for name in [
            "a.jpg",
            "b.HEIC",
            "c.mp4",
            "d.mp3",
            "e.pdf",
            "f.txt",
            "a.exe.jpg",
        ] {
            assert!(may_open(Path::new(name)), "{name:?}");
        }
        for name in [
            "a.svg",
            "a.docx",
            "a.xlsm",
            "a.csv",
            "a.html",
            "a.zip",
            "a.iso",
            "a.unknown",
            "no ending",
            ".jpg",
            "a.jpg ",
            "a.jpg.",
            "a.jpg:hidden.exe",
            "a\u{202e}b.jpg",
            "a\u{200b}.jpg",
            "a.jp\u{200b}g",
            "a.jpg\u{202c}",
            "a.\u{ff4a}\u{ff50}\u{ff47}",
            "",
        ] {
            assert!(!may_open(Path::new(name)), "{name:?}");
        }
    }

    #[test]
    fn a_media_type_counts_only_where_the_name_says_nothing() {
        assert_eq!(of_file("IMG_1", Some("image/jpeg")), Kind::Image);
        assert_eq!(of_file("clip.unknown", Some("Video/x")), Kind::Video);
        assert_eq!(of_file("a.zip", Some("image/png")), Kind::Archive);
        assert_eq!(
            of_file("a.unknown", Some("application/x-msdownload")),
            Kind::Other
        );
        assert_eq!(of_file("a", None), Kind::Other);
        assert!(!may_open(Path::new("IMG_1")));
    }

    #[test]
    fn a_format_is_the_ending_windows_sees() {
        for (name, want) in [
            ("a.PDF", Some("pdf")),
            ("a.tar.gz", Some("gz")),
            ("a.pdf. .", Some("pdf")),
            ("a", None),
            (".gitignore", None),
            ("Mr. Smith's letter", None),
            ("a.b c", None),
            ("a.averyveryverylongending", None),
        ] {
            assert_eq!(format(name).as_deref(), want, "{name:?}");
        }
    }

    #[test]
    fn a_very_long_message_takes_no_time() {
        // Longer than any message, so the difference is plain on every PC.
        let many: String = (0..60_000).map(|n| format!("http://{n:x} ")).collect();
        let brackets = format!("https://a.example/{}", ")".repeat(1_000_000));
        let started = std::time::Instant::now();
        assert_eq!(of_item(Some(&many), []), [Kind::Link]);
        assert_eq!(links(&many, usize::MAX).len(), 60_000);
        assert_eq!(links(&brackets, usize::MAX), ["https://a.example/"]);
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    }

    #[test]
    fn an_item_can_be_several_things() {
        let kinds = |text, files: &[&str]| {
            of_item(Some(text), files.iter().map(|name| of_file(name, None)))
        };
        assert_eq!(kinds("hello", &[]), [Kind::Text]);
        assert_eq!(kinds(" https://a.example ", &[]), [Kind::Link]);
        assert_eq!(
            kinds("see https://a.example", &[]),
            [Kind::Text, Kind::Link]
        );
        assert_eq!(
            kinds("", &["a.jpg", "b.jpg", "c.exe"]),
            [Kind::Image, Kind::Program]
        );
        assert_eq!(of_item(None, []), []);
        for kinds in [vec![], KINDS.to_vec(), vec![Kind::Link, Kind::Other]] {
            assert_eq!(from_bits(to_bits(&kinds)), kinds);
        }
    }

    #[test]
    fn only_web_addresses_are_links() {
        let found = links(
            "See https://plop.example/a?c=(2), then (HTTP://x.example). javascript:alert(1) \
             file:///c:/x https:// https://bank.example@evil.example/ https://y.example",
            3,
        );
        assert_eq!(
            found,
            [
                "https://plop.example/a?c=(2)",
                "HTTP://x.example",
                "https://y.example"
            ]
        );
        assert_eq!(links("https://a.example https://b.example", 1).len(), 1);
    }
}
