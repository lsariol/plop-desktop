//! Small helpers for the words and numbers Plop shows.

use jiff::Timestamp;
use jiff::tz::TimeZone;

/// A name from another device, made safe to show on one line. Characters that reverse text are
/// left out: they can make an `.exe` look like a picture.
pub fn plain(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The start of a text, cut between words when it's longer than `most` characters.
pub fn shorten(text: &str, most: usize) -> String {
    let text = text.trim();
    let Some((end, _)) = text.char_indices().nth(most) else {
        return text.to_owned();
    };
    let cut = &text[..end];
    let cut = match cut.rfind(char::is_whitespace) {
        Some(space) if space > end / 2 => &cut[..space],
        _ => cut,
    };
    format!("{}…", cut.trim_end())
}

/// The web addresses in a text, in order. Only `http` and `https`: opening anything else could
/// start a program.
pub fn links(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || c.is_control() || "<>\"`".contains(c)) {
        let lower = word.to_ascii_lowercase();
        let Some(start) = ["https://", "http://"]
            .iter()
            .filter_map(|scheme| lower.find(scheme))
            .min()
        else {
            continue;
        };
        let mut link = &word[start..];
        loop {
            let trimmed = link.trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '*']);
            // A closing bracket belongs to the link only if it was opened in it.
            let trimmed = match trimmed.chars().last() {
                Some(')') if !trimmed.contains('(') => &trimmed[..trimmed.len() - 1],
                Some(']') if !trimmed.contains('[') => &trimmed[..trimmed.len() - 1],
                _ => trimmed,
            };
            if trimmed == link {
                break;
            }
            link = trimmed;
        }
        let has_host = link
            .split_once("://")
            .is_some_and(|(_, rest)| rest.starts_with(|c: char| c.is_alphanumeric() || c == '['));
        if has_host && !found.iter().any(|known| known == link) {
            found.push(link.to_owned());
        }
    }
    found
}

/// A size in the units File Explorer uses, where 1 KB is 1,024 bytes.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 999.5 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    match unit {
        0 if bytes == 1 => "1 byte".to_owned(),
        0 => format!("{bytes} bytes"),
        _ if value < 9.95 => format!("{value:.1} {}", UNITS[unit]),
        _ => format!("{value:.0} {}", UNITS[unit]),
    }
}

/// `1 file`, `2 files`.
pub fn count(number: usize, one: &str, many: &str) -> String {
    if number == 1 {
        format!("1 {one}")
    } else {
        format!("{number} {many}")
    }
}

/// `Phone`, `Phone and Laptop`, `Phone, Laptop and Tablet`.
pub fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// When something happened, in this PC's time zone. Times are in seconds since 1970.
pub fn when(at: i64, now: i64, zone: &TimeZone) -> String {
    let (Ok(at_time), Ok(now_time)) = (Timestamp::from_second(at), Timestamp::from_second(now))
    else {
        return String::new();
    };
    let (then, today) = (
        at_time.to_zoned_datetime(zone.clone()),
        now_time.to_zoned_datetime(zone.clone()),
    );
    let ago = now - at;
    if (-60..60).contains(&ago) {
        "Just now".to_owned()
    } else if (60..3600).contains(&ago) {
        format!("{} min ago", ago / 60)
    } else if then.date() == today.date() {
        then.strftime("Today, %H:%M").to_string()
    } else if today.yesterday().is_ok_and(|day| day.date() == then.date()) {
        then.strftime("Yesterday, %H:%M").to_string()
    } else if then.year() == today.year() {
        then.strftime("%-d %b, %H:%M").to_string()
    } else {
        then.strftime("%-d %b %Y").to_string()
    }
}

/// The same moment inside a sentence: `last seen today, 09:30`.
pub fn when_in_sentence(at: i64, now: i64, zone: &TimeZone) -> String {
    let text = when(at, now, zone);
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_links_and_nothing_else() {
        assert_eq!(
            links("See https://plop.example/a?b=1&c=(2), then HTTP://x.example."),
            ["https://plop.example/a?b=1&c=(2)", "HTTP://x.example"]
        );
        assert_eq!(links("(https://a.example)"), ["https://a.example"]);
        assert_eq!(links("https://a.example https://a.example").len(), 1);
        for not in [
            "file:///C:/Windows/System32/calc.exe",
            "ms-settings:startupapps",
            "javascript:alert(1)",
            "https://",
            "https:///etc",
            "www.example.com",
        ] {
            assert!(links(not).is_empty(), "{not}");
        }
        assert_eq!(links("https://a.example\" --run"), ["https://a.example"]);
    }

    #[test]
    fn names_cannot_disguise_themselves() {
        assert_eq!(plain("photo\u{202e}gpj.exe"), "photogpj.exe");
        assert_eq!(plain(" two\nlines "), "two lines");
    }

    #[test]
    fn shortens_between_words() {
        assert_eq!(shorten("a short text", 20), "a short text");
        assert_eq!(shorten("one two three four", 12), "one two…");
        assert_eq!(shorten("ääääääääää", 4), "ääää…");
    }

    #[test]
    fn writes_sizes_as_explorer_does() {
        let sizes = [1, 999, 1024, 3_250_586, 104_857_600, 1_073_741_824];
        assert_eq!(
            sizes.map(size),
            [
                "1 byte",
                "999 bytes",
                "1.0 KB",
                "3.1 MB",
                "100 MB",
                "1.0 GB"
            ]
        );
    }

    #[test]
    fn joins_names_and_counts() {
        let names = |n: usize| {
            ["A", "B", "C"][..n]
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(list(&names(1)), "A");
        assert_eq!(list(&names(2)), "A and B");
        assert_eq!(list(&names(3)), "A, B and C");
        assert_eq!(count(1, "file", "files"), "1 file");
        assert_eq!(count(3, "file", "files"), "3 files");
    }

    #[test]
    fn tells_when_in_local_time() {
        let zone = TimeZone::fixed(jiff::tz::offset(-6));
        let at = |text: &str| text.parse::<Timestamp>().unwrap().as_second();
        // Half past noon on Tuesday, 22 December, at UTC-6.
        let now = at("2026-12-22T18:30:00Z");
        for (then, words) in [
            ("2026-12-22T18:29:30Z", "Just now"),
            ("2026-12-22T18:12:00Z", "18 min ago"),
            ("2026-12-22T15:05:00Z", "Today, 09:05"),
            ("2026-12-22T05:59:00Z", "Yesterday, 23:59"),
            ("2026-12-05T18:00:00Z", "5 Dec, 12:00"),
            ("2025-12-05T18:00:00Z", "5 Dec 2025"),
        ] {
            assert_eq!(when(at(then), now, &zone), words);
        }
        assert_eq!(
            when_in_sentence(at("2026-12-22T15:05:00Z"), now, &zone),
            "today, 09:05"
        );
    }
}
