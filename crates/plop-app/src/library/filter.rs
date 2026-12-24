//! What the person looks for in the library, and how it's said.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{ToSpan as _, ZonedDateTime};
use plop_core::{Direction, Id, Kind, Query, Tag};

use super::catalog::{end_of, start_of};
use crate::dates;
use crate::text::plain;

/// The kinds a filter offers.
pub const KINDS: [(Kind, &str); 9] = [
    (Kind::Image, "Photos"),
    (Kind::Video, "Videos"),
    (Kind::Text, "Messages"),
    (Kind::Link, "Links"),
    (Kind::Document, "Documents"),
    (Kind::Audio, "Sounds"),
    (Kind::Archive, "ZIP files"),
    (Kind::Program, "Programs"),
    (Kind::Other, "Other files"),
];
/// What the gallery shows.
pub const PICTURES: [Kind; 2] = [Kind::Image, Kind::Video];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dates {
    Today,
    /// So many days, today included.
    Days(i32),
    Month(i16, i8),
}

/// The periods a filter offers. The calendar has the months.
pub const PERIODS: [Dates; 3] = [Dates::Today, Dates::Days(7), Dates::Days(30)];

impl Dates {
    pub fn words(self) -> String {
        match self {
            Self::Today => "Today".to_owned(),
            Self::Days(days) => format!("Last {days} days"),
            Self::Month(year, month) => match Date::new(year, month, 1) {
                Ok(first) => dates::month(first),
                Err(_) => String::new(),
            },
        }
    }

    /// From its first day to its last.
    fn span(self, today: Date) -> Option<(Date, Date)> {
        Some(match self {
            Self::Today => (today, today),
            Self::Days(days) => (today.checked_sub((days - 1).days()).ok()?, today),
            Self::Month(year, month) => {
                let first = Date::new(year, month, 1).ok()?;
                (first, first.last_of_month())
            }
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub text: String,
    /// Any of these.
    pub kinds: Vec<Kind>,
    /// Any of these.
    pub devices: Vec<Id>,
    /// All of these.
    pub tags: Vec<Id>,
    pub untagged: bool,
    pub favorites: bool,
    pub unread: bool,
    pub dates: Option<Dates>,
}

/// One thing a filter asks for, which can be turned on and off by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Kind(Kind),
    Device(Id),
    Tag(Id),
    Untagged,
    Favorites,
    Unread,
    Dates(Dates),
}

fn toggle<T: PartialEq>(all: &mut Vec<T>, one: T) {
    match all.iter().position(|known| *known == one) {
        Some(at) => drop(all.remove(at)),
        None => all.push(one),
    }
}

impl Filter {
    /// Whether it leaves anything out, apart from what was typed.
    pub fn has_parts(&self) -> bool {
        !self.parts().is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && !self.has_parts()
    }

    pub fn has(&self, part: Part) -> bool {
        self.parts().contains(&part)
    }

    pub fn parts(&self) -> Vec<Part> {
        let mut parts: Vec<Part> = self.kinds.iter().copied().map(Part::Kind).collect();
        parts.extend(self.devices.iter().copied().map(Part::Device));
        parts.extend(self.tags.iter().copied().map(Part::Tag));
        let switches = [
            (self.untagged, Part::Untagged),
            (self.favorites, Part::Favorites),
            (self.unread, Part::Unread),
        ];
        parts.extend(switches.into_iter().filter(|(on, _)| *on).map(|(_, p)| p));
        parts.extend(self.dates.map(Part::Dates));
        parts
    }

    pub fn toggle(&mut self, part: Part) {
        match part {
            Part::Kind(kind) => toggle(&mut self.kinds, kind),
            Part::Device(id) => toggle(&mut self.devices, id),
            Part::Tag(id) => {
                toggle(&mut self.tags, id);
                self.untagged = false;
            }
            Part::Untagged => {
                self.untagged = !self.untagged;
                self.tags.clear();
            }
            Part::Favorites => self.favorites = !self.favorites,
            Part::Unread => self.unread = !self.unread,
            Part::Dates(dates) => {
                self.dates = (self.dates != Some(dates)).then_some(dates);
            }
        }
    }

    /// Drops tags that aren't there any more, and answers whether there were any.
    pub fn keep_tags(&mut self, tags: &[Tag]) -> bool {
        let before = self.tags.len();
        self.tags.retain(|id| tags.iter().any(|tag| tag.id == *id));
        before != self.tags.len()
    }

    /// What the engine is asked for.
    pub fn query(&self, direction: Direction, only_pictures: bool, now: &ZonedDateTime) -> Query {
        let zone: TimeZone = now.time_zone().clone();
        let mut kinds = self.kinds.clone();
        if only_pictures {
            kinds.retain(|kind| PICTURES.contains(kind));
            if kinds.is_empty() {
                kinds = PICTURES.to_vec();
            }
        }
        let span = self.dates.and_then(|dates| dates.span(now.date()));
        Query {
            text: self.text.trim().to_owned(),
            direction: Some(direction),
            kinds,
            devices: self.devices.clone(),
            tags: self.tags.clone(),
            untagged: self.untagged,
            favorites: self.favorites,
            unread: self.unread,
            from: span.map(|(first, _)| start_of(first, &zone)),
            until: span.map(|(_, last)| end_of(last, &zone)),
            ..Query::default()
        }
    }
}

pub fn kind_words(kind: Kind) -> &'static str {
    let known = KINDS.iter().find(|(known, _)| *known == kind);
    known.map_or("Other files", |(_, words)| words)
}

pub fn tag_name(id: &Id, tags: &[Tag]) -> String {
    let tag = tags.iter().find(|tag| tag.id == *id);
    tag.map_or("a deleted tag".to_owned(), |tag| plain(&tag.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::present::tests::id;

    fn query(filter: &Filter) -> Query {
        let now = "2026-03-30T12:00[Europe/Berlin]"
            .parse::<ZonedDateTime>()
            .unwrap();
        filter.query(Direction::Incoming, false, &now)
    }

    #[test]
    fn days_begin_and_end_where_the_person_is() {
        let at = |text: &str| Some(text.parse::<jiff::Timestamp>().unwrap().as_second());
        let mut filter = Filter::default();
        assert_eq!((query(&filter).from, query(&filter).until), (None, None));
        filter.toggle(Part::Dates(Dates::Days(2)));
        // The clocks went forward on the first of the two days.
        assert_eq!(query(&filter).from, at("2026-03-28T23:00:00Z"));
        assert_eq!(query(&filter).until, at("2026-03-30T22:00:00Z"));
        filter.toggle(Part::Dates(Dates::Month(2026, 2)));
        assert_eq!(query(&filter).from, at("2026-01-31T23:00:00Z"));
        assert_eq!(query(&filter).until, at("2026-02-28T23:00:00Z"));
        filter.toggle(Part::Dates(Dates::Month(2026, 2)));
        assert_eq!(filter, Filter::default());
    }

    #[test]
    fn parts_go_on_and_off() {
        let mut filter = Filter {
            text: "  ".into(),
            ..Filter::default()
        };
        assert!(filter.is_empty());
        let parts = [
            Part::Kind(Kind::Image),
            Part::Device(id(2)),
            Part::Tag(id(3)),
            Part::Favorites,
        ];
        for part in parts {
            filter.toggle(part);
            assert!(filter.has(part));
        }
        assert_eq!(filter.parts(), parts);
        // Nothing has a tag and none.
        filter.toggle(Part::Untagged);
        assert!(!filter.has(Part::Tag(id(3))));
        filter.toggle(Part::Tag(id(3)));
        assert!(!filter.untagged);
        assert!(filter.keep_tags(&[]));
        for part in filter.parts() {
            filter.toggle(part);
        }
        assert!(filter.is_empty());
    }

    #[test]
    fn the_gallery_asks_only_for_pictures() {
        let kinds = |chosen: &[Kind]| {
            let filter = Filter {
                kinds: chosen.to_vec(),
                ..Filter::default()
            };
            filter
                .query(Direction::Incoming, true, &ZonedDateTime::now())
                .kinds
        };
        assert_eq!(kinds(&[]), PICTURES);
        assert_eq!(kinds(&[Kind::Document]), PICTURES);
        assert_eq!(kinds(&[Kind::Video, Kind::Text]), [Kind::Video]);
    }
}
