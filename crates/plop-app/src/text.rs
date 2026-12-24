//! Small helpers for the words and numbers Plop shows.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::dates;

/// Whether a character changes the direction of the text around it. Such characters can make an
/// `.exe` look like a picture, and one address like another.
fn turns_text(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Characters nobody sees, which would let two names look the same.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}' | '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200d}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}'
    )
}

fn ends_line(c: char) -> bool {
    matches!(c, '\n'..='\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// Where the lines of a text end. A carriage return and a line feed are one end together.
fn line_ends(text: &str) -> impl Iterator<Item = usize> {
    text.char_indices()
        .filter(|(at, c)| ends_line(*c) && !text[*at..].starts_with("\r\n"))
        .map(|(at, _)| at)
}

/// A name from another device, made safe to show on one line.
pub fn plain(name: &str) -> String {
    name.chars()
        .filter(|c| !turns_text(*c) && !is_invisible(*c))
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

/// A text from another device as it's shown: made safe, and cut when it's too long.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub text: String,
    pub is_cut: bool,
    /// The web addresses that can be seen whole.
    pub links: Vec<String>,
}

/// Shows at most this many lines and characters of a text. The time it takes depends on them, not
/// on the text.
pub fn show(text: &str, lines: usize, characters: usize) -> Shown {
    let text = text.trim();
    let ends = [
        text.char_indices().nth(characters).map(|(at, _)| at),
        line_ends(text).nth(lines - 1),
    ];
    let end = ends.into_iter().flatten().min();
    let safe = |part: &str| part.chars().filter(|c| !turns_text(*c)).collect::<String>();
    let Some(end) = end else {
        let text = safe(text);
        return Shown {
            links: links(&text),
            is_cut: false,
            text,
        };
    };
    let (shown, rest) = text.split_at(end);
    // The cut may have left only the start of an address, which is another address.
    let whole = if rest.starts_with(char::is_whitespace) {
        shown
    } else {
        shown
            .rfind(char::is_whitespace)
            .map_or("", |at| &shown[..at])
    };
    Shown {
        links: links(&safe(whole)),
        is_cut: true,
        // Between words, unless that would leave out too much.
        text: format!(
            "{}…",
            safe(if whole.len() > end / 2 { whole } else { shown }.trim_end())
        ),
    }
}

/// The web addresses that can be seen whole where `lines` lines fit, each with at least `width`
/// characters.
pub fn links_within(text: &str, lines: usize, width: usize) -> Vec<String> {
    let text = text.trim();
    let (mut line, mut column, mut before) = (1, 0, ' ');
    let fits = text.chars().take_while(|c| {
        if ends_line(*c) {
            if (before, *c) != ('\r', '\n') {
                (line, column) = (line + 1, 0);
            }
        } else {
            // Other scripts and symbols can be twice as wide.
            let wide = if c.is_ascii() { 1 } else { 2 };
            column += wide;
            if column > width {
                (line, column) = (line + 1, wide);
            }
        }
        before = *c;
        line <= lines
    });
    show(text, lines, fits.count()).links
}

/// The web addresses in a text, in order. Only `http` and `https`: opening anything else could
/// start a program. One with a name before the host is left out: it looks like the name's own.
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
        let has_host = link.split_once("://").is_some_and(|(_, rest)| {
            let host = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
            host.starts_with(|c: char| c.is_alphanumeric() || c == '[') && !host.contains('@')
        });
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

/// How long the library is kept, for the periods Settings offers and any other.
pub fn keeps_words(days: u32) -> String {
    match days {
        30 => "1 month".to_owned(),
        90 => "3 months".to_owned(),
        365 => "1 year".to_owned(),
        1095 => "3 years".to_owned(),
        days => count(days as usize, "day", "days"),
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
        format!("Today, {}", dates::time(then.time()))
    } else if today.yesterday().is_ok_and(|day| day.date() == then.date()) {
        format!("Yesterday, {}", dates::time(then.time()))
    } else if then.year() == today.year() {
        format!(
            "{}, {}",
            dates::short_day(then.date()),
            dates::time(then.time())
        )
    } else {
        dates::short_date(then.date())
    }
}

/// Until when something lasts, as in `until tomorrow, 14:00`. None for a time that's over.
pub fn until(at: i64, now: i64, zone: &TimeZone) -> Option<String> {
    let local = |second| {
        Timestamp::from_second(second)
            .ok()
            .map(|time| time.to_zoned_datetime(zone.clone()))
    };
    let (then, today) = (local(at)?, local(now)?);
    if at <= now {
        return None;
    }
    let day = if then.date() == today.date() {
        "today".to_owned()
    } else if today.tomorrow().is_ok_and(|day| day.date() == then.date()) {
        "tomorrow".to_owned()
    } else {
        dates::short_day(then.date())
    };
    Some(format!("until {day}, {}", dates::time(then.time())))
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
            "https://bank.example@evil.example/",
        ] {
            assert!(links(not).is_empty(), "{not}");
        }
        assert_eq!(links("https://a.example\" --run"), ["https://a.example"]);
    }

    #[test]
    fn names_cannot_disguise_themselves() {
        assert_eq!(plain("photo\u{202e}gpj.exe"), "photogpj.exe");
        assert_eq!(plain(" two\nlines "), "two lines");
        for hidden in ['\u{200b}', '\u{200d}', '\u{feff}', '\u{ad}', '\u{fe0f}'] {
            assert_eq!(plain(&format!("iPh{hidden}one{hidden}")), "iPhone");
        }
    }

    #[test]
    fn shows_only_the_beginning_of_a_long_text() {
        let short = show(" one\ntwo ", 2, 20);
        assert_eq!((short.text.as_str(), short.is_cut), ("one\ntwo", false));
        assert_eq!(show("one\ntwo\nthree", 2, 20).text, "one\ntwo…");
        assert_eq!(show("ääääää", 2, 4).text, "ääää…");
        assert_eq!(show("a\u{202e}b", 2, 4).text, "ab");

        for end in ["\r", "\r\n", "\u{85}", "\u{2028}", "\u{2029}"] {
            let text = ["one", "two", "three"].join(end);
            assert_eq!(show(&text, 2, 20).text, format!("one{end}two…"));
        }

        let huge = "a line\n".repeat(87_000);
        assert_eq!(show(&huge, 6, 400).text.lines().count(), 6);
        assert!(show(&huge.replace('\n', " "), 6, 400).text.len() < 410);
    }

    #[test]
    fn only_a_link_that_is_seen_whole_counts() {
        let text = "See https://a.example/long/path and https://b.example";
        assert_eq!(show(text, 9, 99).links.len(), 2);
        assert_eq!(show(text, 9, 40).links, ["https://a.example/long/path"]);
        assert!(show(text, 9, 25).links.is_empty());
        assert_eq!(show(text, 9, 31).links, ["https://a.example/long/path"]);
        assert_eq!(
            show("https://a.example\nhttps://b.example", 1, 99).links,
            ["https://a.example"]
        );
        // What's opened is what's shown.
        let turned = show("https://a.example/\u{202e}fdp.exe", 9, 99);
        assert_eq!(turned.links, [turned.text]);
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
    fn tells_when_as_the_person_writes_it() {
        let zone = TimeZone::fixed(jiff::tz::offset(-6));
        let at = |text: &str| text.parse::<Timestamp>().unwrap().as_second();
        let now = at("2026-12-22T18:30:00Z");
        crate::dates::tests::like_america();
        let then = |text| when(at(text), now, &zone);
        assert_eq!(then("2026-12-22T15:05:00Z"), "Today, 9:05 AM");
        assert_eq!(then("2026-12-05T18:00:00Z"), "Dec 5, 12:00 PM");
        assert_eq!(then("2025-12-05T18:00:00Z"), "Dec 5, 2025");
        let until = until(at("2026-12-29T18:00:00Z"), now, &zone);
        assert_eq!(until.as_deref(), Some("until Dec 29, 12:00 PM"));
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
        for (then, words) in [
            ("2026-12-22T18:29:30Z", None),
            ("2026-12-23T04:00:00Z", Some("until today, 22:00")),
            ("2026-12-23T18:00:00Z", Some("until tomorrow, 12:00")),
            ("2026-12-29T18:00:00Z", Some("until 29 Dec, 12:00")),
        ] {
            assert_eq!(until(at(then), now, &zone).as_deref(), words);
        }
        assert_eq!(
            when_in_sentence(at("2026-12-22T15:05:00Z"), now, &zone),
            "today, 09:05"
        );
    }
}
