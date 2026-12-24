//! How dates and times are written: in English, but with the clock, the order of day and month and
//! the first day of the week that Windows is set to.

use std::cell::RefCell;

use jiff::civil::{Date, Time, Weekday};
use plop_os::region::Region;

thread_local! {
    /// Only the window's thread writes dates.
    static REGION: RefCell<Region> = RefCell::new(europe());
}

/// What most of the world uses, until Windows was asked.
fn europe() -> Region {
    Region {
        long_date: "dddd, d MMMM yyyy".into(),
        short_time: "HH:mm".into(),
        long_time: "HH:mm:ss".into(),
        halves: ["AM".into(), "PM".into()],
        first_day: 0,
    }
}

/// Reads Windows' regional settings again, and answers whether they changed.
pub fn refresh() -> bool {
    if cfg!(test) {
        return false;
    }
    plop_os::region::region().is_some_and(|new| {
        let old = REGION.replace(new);
        REGION.with_borrow(|region| *region != old)
    })
}

/// 14:05 or 2:05 PM.
pub fn time(time: Time) -> String {
    REGION.with_borrow(|region| written(time, &region.short_time, &region.halves))
}

pub fn time_with_seconds(time: Time) -> String {
    REGION.with_borrow(|region| written(time, &region.long_time, &region.halves))
}

/// 5 Dec
pub fn short_day(day: Date) -> String {
    in_order(day, "%-d %b", "%b %-d")
}

/// 5 Dec 2025
pub fn short_date(day: Date) -> String {
    in_order(day, "%-d %b %Y", "%b %-d, %Y")
}

/// 5 December 2025
pub fn date(day: Date) -> String {
    in_order(day, "%-d %B %Y", "%B %-d, %Y")
}

/// Friday, 5 December
pub fn weekday_and_day(day: Date) -> String {
    in_order(day, "%A, %-d %B", "%A, %B %-d")
}

/// Friday, 5 December 2025
pub fn weekday_and_date(day: Date) -> String {
    in_order(day, "%A, %-d %B %Y", "%A, %B %-d, %Y")
}

/// December 2025
pub fn month(day: Date) -> String {
    day.strftime("%B %Y").to_string()
}

pub fn first_day_of_week() -> Weekday {
    let day = REGION.with_borrow(|region| region.first_day);
    Weekday::from_monday_zero_offset(day as i8).unwrap_or(Weekday::Monday)
}

fn in_order(day: Date, day_first: &str, month_first: &str) -> String {
    let is_day_first = REGION.with_borrow(|region| is_day_first(&region.long_date));
    let order = if is_day_first { day_first } else { month_first };
    day.strftime(order).to_string()
}

/// `dddd` is the weekday, which says nothing about the order, and so does what's in quotes.
fn is_day_first(pattern: &str) -> bool {
    let first = parts(pattern).into_iter().find_map(|part| match part {
        Part::Field('d', 1 | 2) => Some(true),
        Part::Field('M', _) => Some(false),
        _ => None,
    });
    first.unwrap_or(true)
}

#[derive(Debug, PartialEq, Eq)]
enum Part {
    /// A letter that stands for something, and how often it's there.
    Field(char, usize),
    Text(String),
}

fn parts(pattern: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut rest = pattern.chars().peekable();
    while let Some(next) = rest.next() {
        parts.push(match next {
            '\'' => {
                let quoted: String = rest.by_ref().take_while(|c| *c != '\'').collect();
                // Two in a row stand for one.
                Part::Text(if quoted.is_empty() {
                    "'".into()
                } else {
                    quoted
                })
            }
            _ if next.is_ascii_alphabetic() => {
                let mut count = 1;
                while rest.next_if_eq(&next).is_some() {
                    count += 1;
                }
                Part::Field(next, count)
            }
            _ => Part::Text(next.into()),
        });
    }
    parts
}

fn written(time: Time, pattern: &str, halves: &[String; 2]) -> String {
    let number = |number: i8, digits: usize| format!("{number:0width$}", width = digits.min(2));
    let hour = time.hour();
    let half = &halves[usize::from(hour >= 12)];
    let parts = parts(pattern).into_iter().map(|part| match part {
        Part::Field('H', digits) => number(hour, digits),
        Part::Field('h', digits) => number((hour + 11) % 12 + 1, digits),
        Part::Field('m', digits) => number(time.minute(), digits),
        Part::Field('s', digits) => number(time.second(), digits),
        Part::Field('t', 1) => half.chars().take(1).collect(),
        Part::Field('t', _) => half.clone(),
        Part::Field(other, count) => other.to_string().repeat(count),
        Part::Text(text) => text,
    });
    parts.collect::<String>().trim().to_owned()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Writes dates as in the United States, in the test that calls it.
    pub fn like_america() {
        REGION.set(Region {
            long_date: "dddd, MMMM d, yyyy".into(),
            short_time: "h:mm tt".into(),
            long_time: "h:mm:ss tt".into(),
            first_day: 6,
            ..europe()
        });
    }

    #[test]
    fn times_follow_the_pattern_of_windows() {
        let halves = ["AM".to_owned(), "PM".to_owned()];
        let at = |time: &str, pattern| written(time.parse().unwrap(), pattern, &halves);
        assert_eq!(at("00:05:09", "h:mm tt"), "12:05 AM");
        assert_eq!(at("12:05:09", "hh:mm:ss tt"), "12:05:09 PM");
        assert_eq!(at("14:05:09", "h:mm t"), "2:05 P");
        assert_eq!(at("09:05:09", "HH.mm"), "09.05");
        assert_eq!(at("09:05:09", "H:mm"), "9:05");
        assert_eq!(at("09:05:09", "H 'h' mm"), "9 h 05");
        assert_eq!(at("09:05:09", "H''mm"), "9'05");
        assert_eq!(at("14:05:09", "tt h:mm"), "PM 2:05");
        let none = [String::new(), String::new()];
        assert_eq!(written("14:05".parse().unwrap(), "H:mm tt", &none), "14:05");
    }

    #[test]
    fn the_order_of_day_and_month_is_read_from_a_long_date() {
        for pattern in ["dddd, d MMMM yyyy", "dd MMMM yyyy", "'den 'd MMMM yyyy", ""] {
            assert!(is_day_first(pattern), "{pattern}");
        }
        for pattern in ["dddd, MMMM d, yyyy", "MMMM dd yyyy", "yyyy'年'M'月'd'日'"] {
            assert!(!is_day_first(pattern), "{pattern}");
        }
    }

    #[test]
    fn dates_are_written_as_the_person_does() {
        let day: Date = "2025-12-05".parse().unwrap();
        let all = [
            short_day,
            short_date,
            date,
            weekday_and_day,
            weekday_and_date,
        ];
        assert_eq!(first_day_of_week(), Weekday::Monday);
        assert_eq!(
            all.map(|write| write(day)),
            [
                "5 Dec",
                "5 Dec 2025",
                "5 December 2025",
                "Friday, 5 December",
                "Friday, 5 December 2025"
            ]
        );
        like_america();
        assert_eq!(first_day_of_week(), Weekday::Sunday);
        assert_eq!(
            all.map(|write| write(day)),
            [
                "Dec 5",
                "Dec 5, 2025",
                "December 5, 2025",
                "Friday, December 5",
                "Friday, December 5, 2025"
            ]
        );
    }
}
