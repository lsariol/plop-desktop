//! Names for received files. A sender's names are only suggestions: they never choose a folder.

use std::collections::HashSet;

/// Stays inside Windows' limit of 255 characters, with room for " (n)".
const MAX_NAME_BYTES: usize = 200;
/// An "extension" longer than this is just part of the name.
const MAX_EXTENSION_BYTES: usize = 20;

/// Turns a received name into a plain Windows file name.
pub(crate) fn safe_name(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or_default();
    let replaced: String = base
        .chars()
        .map(|c| if is_forbidden(c) { '_' } else { c })
        .collect();
    let trimmed = replaced
        .trim_end_matches(['.', ' '])
        .trim_start_matches(' ');
    // Last, since cutting a long name can leave any of these.
    match shorten(trimmed).as_str() {
        "" => "file".to_owned(),
        name if is_reserved(name) => format!("_{name}"),
        name => name.to_owned(),
    }
}

/// Characters Windows refuses, and those that make a name look like another one, such as the
/// right-to-left override that shows "exe.jpg" for a program.
fn is_forbidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Names Windows treats as devices, with or without an extension.
fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
        return true;
    }
    let port = stem.strip_prefix("COM").or(stem.strip_prefix("LPT"));
    let mut digits = port.unwrap_or_default().chars();
    matches!(
        (digits.next(), digits.next()),
        (Some('1'..='9' | '¹' | '²' | '³'), None)
    )
}

fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= MAX_EXTENSION_BYTES => name.split_at(dot),
        _ => (name, ""),
    }
}

fn shorten(name: &str) -> String {
    if name.len() <= MAX_NAME_BYTES {
        return name.to_owned();
    }
    let (stem, extension) = split_extension(name);
    let mut end = MAX_NAME_BYTES - extension.len();
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    // Windows drops a dot or space at the end, which could make it another file's name.
    let stem = stem[..end].trim_end_matches(['.', ' ']);
    format!("{stem}{extension}")
}

/// Hands out names that are unique ignoring case, as Windows compares them.
#[derive(Default)]
pub(crate) struct Names(HashSet<String>);

impl Names {
    /// Returns the name, or "name (2).ext" and so on when it's taken.
    pub fn claim(&mut self, name: &str) -> String {
        let (stem, extension) = split_extension(name);
        std::iter::once(name.to_owned())
            .chain((2..).map(|n| format!("{stem} ({n}){extension}")))
            .find(|candidate| self.0.insert(candidate.to_lowercase()))
            .expect("the numbers don't run out")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        for (given, want) in [
            ("report.pdf", "report.pdf"),
            ("../../evil.txt", "evil.txt"),
            (r"C:\Users\x\a.txt", "a.txt"),
            ("folder/", "folder"),
            ("nul", "_nul"),
            ("COM1.log", "_COM1.log"),
            ("lpt9", "_lpt9"),
            ("COM¹", "_COM¹"),
            ("NUL .txt", "_NUL .txt"),
            ("console.txt", "console.txt"),
            ("COM10", "COM10"),
            ("a<b>c|d?e*f\".txt", "a_b_c_d_e_f_.txt"),
            ("stream.txt:hidden", "stream.txt_hidden"),
            ("tab\there", "tab_here"),
            ("photo\u{202e}gpj.exe", "photo_gpj.exe"),
            ("photo\u{61c}gpj.exe", "photo_gpj.exe"),
            ("dots...", "dots"),
            ("trailing. ", "trailing"),
            ("   ", "file"),
            ("", "file"),
            ("..", "file"),
            ("  lead.txt", "lead.txt"),
            (".gitignore", ".gitignore"),
        ] {
            assert_eq!(safe_name(given), want, "{given:?}");
        }
    }

    #[test]
    fn long_names_keep_their_extension() {
        let name = safe_name(&format!("{}.jpg", "é".repeat(150)));
        assert!(name.len() <= MAX_NAME_BYTES && name.starts_with('é') && name.ends_with(".jpg"));
        let name = safe_name(&format!("a.{}", "x".repeat(300)));
        assert_eq!(name.len(), MAX_NAME_BYTES);
    }

    #[test]
    fn a_cut_name_is_still_safe() {
        let long = "a".repeat(199);
        assert_eq!(safe_name(&format!("{long}.{}", "b".repeat(50))), long);
        assert_eq!(safe_name(&format!("{long} {}", "b".repeat(50))), long);
        assert_eq!(safe_name(&format!("NUL{}b", " ".repeat(300))), "_NUL");
        assert_eq!(safe_name(&format!("{}b", ".".repeat(300))), ".b");
        let dots = format!("{}{}", ".".repeat(300), "b".repeat(50));
        assert_eq!(safe_name(&dots), "file");
    }

    #[test]
    fn taken_names_get_a_number() {
        let mut names = Names::default();
        let claimed = [
            "message.txt",
            "a.txt",
            "A.TXT",
            "a.txt",
            "Message.txt",
            ".env",
            ".env",
        ]
        .map(|name| names.claim(name));
        assert_eq!(
            claimed,
            [
                "message.txt",
                "a.txt",
                "A (2).TXT",
                "a (3).txt",
                "Message (2).txt",
                ".env",
                ".env (2)"
            ]
        );
    }
}
