//! What the engine's pages brought so far. How many things each day has is known from the start, so
//! everything has its place at once, and only the parts that are looked at are read.

use std::collections::HashSet;
use std::ops::Range;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use plop_core::{Cursor, Day, Id, Item, Page};

/// Things read at once.
const PAGE: usize = 200;
/// The engine gives no more at once.
const LONGEST_PAGE: usize = 500;
/// More than this isn't kept once it's far away.
const MOST_KEPT: usize = 3000;

pub struct Section {
    pub date: Date,
    pub count: usize,
    /// The day's first things, as many as were read.
    items: Vec<Item>,
    /// Read since the library last changed. Until then, the old ones are better than none.
    is_current: bool,
}

/// What to read next.
#[derive(Clone, Debug, PartialEq)]
pub struct Wanted {
    date: Date,
    /// Before this moment, in seconds since 1970.
    pub until: i64,
    pub after: Option<Cursor>,
    pub most: usize,
}

/// Where something is in the list, or would be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spot {
    Here(usize),
    /// It isn't in the list. What comes after it is here.
    Gone(usize),
    /// Somewhere among these, which weren't read yet.
    Unread(Range<usize>),
}

/// Newest first.
#[derive(Default)]
pub struct Catalog {
    pub sections: Vec<Section>,
}

/// The day a moment is in.
pub fn day_of(at: i64, zone: &TimeZone) -> Date {
    let time = Timestamp::from_second(at).unwrap_or_default();
    time.to_zoned_datetime(zone.clone()).date()
}

/// The moment a day begins, in seconds since 1970.
pub fn start_of(date: Date, zone: &TimeZone) -> i64 {
    let start = date.to_zoned_datetime(zone.clone()).ok();
    start.map_or(i64::MIN / 2, |start| start.timestamp().as_second())
}

/// The moment after a day.
pub fn end_of(date: Date, zone: &TimeZone) -> i64 {
    let next = date.tomorrow().ok();
    next.map_or(i64::MAX / 2, |next| start_of(next, zone))
}

impl Catalog {
    pub fn len(&self) -> usize {
        self.sections.iter().map(|section| section.count).sum()
    }

    /// Takes the days as they are now. What was read stays until it's read again.
    fn set_days(&mut self, days: &[Day]) {
        let mut old = std::mem::take(&mut self.sections);
        let sections = days.iter().map(|day| {
            let known = old.iter_mut().find(|section| section.date == day.date);
            let mut items = known.map_or(Vec::new(), |s| std::mem::take(&mut s.items));
            let count = day.count as usize;
            items.truncate(count);
            Section {
                date: day.date,
                count,
                items,
                is_current: false,
            }
        });
        self.sections = sections.collect();
    }

    /// Takes the days and the newest things as they are now.
    pub fn renew(&mut self, days: &[Day], newest: Page, zone: &TimeZone) {
        self.set_days(days);
        if let Some(first) = self.sections.first() {
            let wanted = Wanted {
                date: first.date,
                until: end_of(first.date, zone),
                after: None,
                most: newest.items.len(),
            };
            self.take(&wanted, newest, zone);
        }
    }

    /// The section a thing is in, and its place there.
    fn place_of(&self, index: usize) -> Option<(usize, usize)> {
        let mut first = 0;
        for (at, section) in self.sections.iter().enumerate() {
            if index < first + section.count {
                return Some((at, index - first));
            }
            first += section.count;
        }
        None
    }

    pub fn get(&self, index: usize) -> Option<&Item> {
        let (section, at) = self.place_of(index)?;
        self.sections[section].items.get(at)
    }

    pub fn index_of(&self, id: &Id) -> Option<usize> {
        let mut first = 0;
        for section in &self.sections {
            if let Some(at) = section.items.iter().position(|item| item.id == *id) {
                return Some(first + at);
            }
            first += section.count;
        }
        None
    }

    /// Finds something, also after it left the list or while nobody looked at its day.
    pub fn find(&self, thing: Cursor, zone: &TimeZone) -> Spot {
        let date = day_of(thing.at, zone);
        let before = self.sections.iter().take_while(|s| s.date > date);
        let (skipped, first) = before.fold((0, 0), |(n, sum), s| (n + 1, sum + s.count));
        let section = self.sections.get(skipped).filter(|s| s.date == date);
        let Some(section) = section else {
            return Spot::Gone(first);
        };
        let is_newer = |item: &Item| (item.at, item.id) > (thing.at, thing.id);
        let at = section.items.partition_point(is_newer);
        match section.items.get(at) {
            Some(item) if item.id == thing.id => Spot::Here(first + at),
            Some(_) => Spot::Gone(first + at),
            None if section.is_current && at == section.count => Spot::Gone(first + at),
            None if at < section.count => Spot::Unread(first + at..first + section.count),
            // Its day got shorter, and which ones went isn't known yet.
            None => Spot::Unread(first..first + section.count.max(1)),
        }
    }

    /// The first thing of a day, or of the next earlier day that has one.
    pub fn start_of(&self, date: Date) -> Option<usize> {
        let before = self.sections.iter().take_while(|s| s.date > date);
        let first = before.map(|section| section.count).sum();
        (first < self.len()).then_some(first)
    }

    /// Everything that was read.
    pub fn known(&self) -> impl Iterator<Item = &Item> {
        self.sections.iter().flat_map(|section| &section.items)
    }

    /// What's missing among these things, the first of it first.
    pub fn wanted(&self, things: Range<usize>, zone: &TimeZone) -> Option<Wanted> {
        let mut first = 0;
        for section in &self.sections {
            let (start, end) = (first, first + section.count);
            first = end;
            if end <= things.start || start >= things.end {
                continue;
            }
            let needed = things.end.min(end) - start;
            let has = section.items.len();
            let (after, most) = match section.is_current {
                true if has >= needed => continue,
                true => (section.items.last().map(cursor), PAGE),
                false => (None, needed.max(has).clamp(PAGE, LONGEST_PAGE)),
            };
            return Some(Wanted {
                date: section.date,
                until: end_of(section.date, zone),
                after,
                most,
            });
        }
        None
    }

    /// Puts a page where it belongs.
    pub fn take(&mut self, wanted: &Wanted, page: Page, zone: &TimeZone) {
        let place = |sections: &[Section], date| sections.iter().position(|s| s.date == date);
        let Some(first) = place(&self.sections, wanted.date) else {
            return;
        };
        let mut at = first;
        if wanted.after.is_none() {
            self.sections[at].start_over();
        }
        let is_last = page.next.is_none();
        for item in page.items {
            let date = day_of(item.at, zone);
            if self.sections[at].date != date {
                self.sections[at].count = self.sections[at].items.len();
                // Days that came in between have nothing any more.
                match place(&self.sections, date).filter(|next| *next > at) {
                    Some(next) if !self.sections[next].is_current => {
                        for section in &mut self.sections[at + 1..next] {
                            section.start_over();
                            section.count = 0;
                        }
                        at = next;
                        self.sections[at].start_over();
                    }
                    // It was read before, or a day this doesn't know yet.
                    _ => return,
                }
            }
            let section = &mut self.sections[at];
            if section
                .items
                .iter()
                .rev()
                .take(8)
                .all(|known| known.id != item.id)
            {
                section.items.push(item);
                section.count = section.count.max(section.items.len());
            }
        }
        if is_last {
            self.sections[at].count = self.sections[at].items.len();
        }
    }

    pub fn remove(&mut self, gone: &[Id]) {
        let gone: HashSet<&Id> = gone.iter().collect();
        for section in &mut self.sections {
            let before = section.items.len();
            section.items.retain(|item| !gone.contains(&item.id));
            section.count -= before - section.items.len();
        }
    }

    /// Forgets what's far from `seen` once there's too much.
    pub fn let_go(&mut self, seen: Range<usize>) {
        if self.known().count() <= MOST_KEPT {
            return;
        }
        let near = seen.start.saturating_sub(PAGE)..seen.end + PAGE;
        let mut first = 0;
        for section in &mut self.sections {
            let (start, end) = (first, first + section.count);
            first = end;
            if end <= near.start || start >= near.end {
                section.items = Vec::new();
            }
        }
    }
}

impl Section {
    fn start_over(&mut self) {
        self.items.clear();
        self.is_current = true;
    }
}

pub fn cursor(item: &Item) -> Cursor {
    Cursor {
        at: item.at,
        id: item.id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::item_of;
    use crate::present::tests::arrived;

    const DAY: i64 = 24 * 3600;

    /// Things on several days, newest first, each day with so many.
    fn library(counts: &[usize]) -> Vec<Item> {
        let mut items = Vec::new();
        for (day, count) in counts.iter().enumerate() {
            for n in 0..*count {
                let mut item = item_of(&arrived(1, Some("hi"), &[]));
                let number = (items.len() as u128).to_be_bytes();
                item.id = Id::from_slice(&number).unwrap();
                item.at = 100 * DAY - day as i64 * DAY + 50_000 - n as i64;
                items.push(item);
            }
        }
        items
    }

    fn days(items: &[Item]) -> Vec<Day> {
        let mut days: Vec<Day> = Vec::new();
        for item in items {
            let date = day_of(item.at, &TimeZone::UTC);
            match days.last_mut().filter(|day| day.date == date) {
                Some(day) => day.count += 1,
                None => days.push(Day { date, count: 1 }),
            }
        }
        days
    }

    /// Reads as the engine would until nothing is missing, and says how often.
    fn read(catalog: &mut Catalog, items: &[Item], things: Range<usize>) -> usize {
        let mut times = 0;
        while let Some(wanted) = catalog.wanted(things.clone(), &TimeZone::UTC) {
            times += 1;
            assert!(times < 100, "it never ends: {wanted:?}");
            let after = |item: &&Item| match wanted.after {
                Some(after) => (item.at, item.id) < (after.at, after.id) || item.at < after.at,
                None => item.at < wanted.until,
            };
            let mut found = items.iter().filter(after).cloned();
            let page: Vec<Item> = found.by_ref().take(wanted.most).collect();
            let next = found.next().and(page.last()).map(cursor);
            catalog.take(&wanted, Page { items: page, next }, &TimeZone::UTC);
        }
        times
    }

    #[test]
    fn only_what_is_looked_at_is_read() {
        let items = library(&[3; 4000]);
        let mut catalog = Catalog::default();
        catalog.set_days(&days(&items));
        assert_eq!(catalog.len(), 12_000);
        assert_eq!(read(&mut catalog, &items, 0..40), 1);
        assert_eq!(catalog.get(7), Some(&items[7]));
        assert_eq!(catalog.get(9_000), None);
        // Far away, without anything in between.
        assert_eq!(read(&mut catalog, &items, 9_000..9_040), 1);
        assert!((9_000..9_040).all(|at| catalog.get(at) == Some(&items[at])));
        assert_eq!(catalog.index_of(&items[9_010].id), Some(9_010));
        assert_eq!(catalog.known().count(), 2 * PAGE);
        // Back up, to where the two meet.
        read(&mut catalog, &items, 8_700..9_100);
        assert!((8_700..9_100).all(|at| catalog.get(at) == Some(&items[at])));
    }

    #[test]
    fn a_full_day_is_read_in_several_pages() {
        let items = library(&[2, 1000, 3]);
        let mut catalog = Catalog::default();
        catalog.set_days(&days(&items));
        assert_eq!(read(&mut catalog, &items, 900..1005), 4);
        assert!((0..1005).all(|at| at < 2 || catalog.get(at) == Some(&items[at])));
    }

    #[test]
    fn changes_are_read_again_and_the_old_shows_until_then() {
        let mut items = library(&[3, 3, 3]);
        let mut catalog = Catalog::default();
        catalog.set_days(&days(&items));
        read(&mut catalog, &items, 0..9);
        items[4].favorite = true;
        let gone = items.remove(1).id;
        catalog.remove(&[gone]);
        assert_eq!(catalog.len(), 8);
        catalog.set_days(&days(&items));
        assert!(!catalog.get(3).unwrap().favorite, "the old one");
        assert_eq!(read(&mut catalog, &items, 0..8), 1);
        assert!((0..8).all(|at| catalog.get(at) == Some(&items[at])));

        // The days are older than the page.
        let before = days(&items);
        items.drain(2..5);
        catalog.set_days(&before);
        read(&mut catalog, &items, 0..8);
        assert_eq!(catalog.len(), 5);
        assert!((0..5).all(|at| catalog.get(at) == Some(&items[at])));
    }

    #[test]
    fn removing_thousands_takes_no_time() {
        let items = library(&[50_000]);
        let mut catalog = Catalog::default();
        catalog.set_days(&days(&items));
        let gone: Vec<Id> = items[1..].iter().map(|item| item.id).collect();
        let wanted = catalog.wanted(0..1, &TimeZone::UTC).unwrap();
        let next = None;
        catalog.take(&wanted, Page { items, next }, &TimeZone::UTC);
        let start = std::time::Instant::now();
        catalog.remove(&gone);
        let took = start.elapsed();
        assert!(took.as_millis() < 1000, "{took:?}");
        assert_eq!(catalog.len(), 1);
    }

    #[test]
    fn what_left_the_list_leaves_its_place_behind() {
        let mut items = library(&[3, 3, 1]);
        let mut catalog = Catalog::default();
        let spot = |catalog: &Catalog, item: &Item| catalog.find(cursor(item), &TimeZone::UTC);
        catalog.set_days(&days(&items));
        assert_eq!(spot(&catalog, &items[4]), Spot::Unread(3..6));
        read(&mut catalog, &items, 0..7);
        assert_eq!(spot(&catalog, &items[4]), Spot::Here(4));
        // One leaves in the middle, one is the last of its day, and one is all its day has.
        let gone = [items[4].clone(), items[5].clone(), items[6].clone()];
        items.truncate(4);
        catalog.set_days(&days(&items));
        assert_eq!(spot(&catalog, &gone[2]), Spot::Gone(4));
        read(&mut catalog, &items, 0..4);
        assert_eq!(spot(&catalog, &gone[0]), Spot::Gone(4));
        assert_eq!(spot(&catalog, &gone[1]), Spot::Gone(4));
        let first = items.remove(0);
        catalog.remove(&[first.id]);
        assert_eq!(spot(&catalog, &first), Spot::Gone(0));
    }

    #[test]
    fn much_of_what_is_far_away_is_let_go() {
        let items = library(&[10; 1000]);
        let mut catalog = Catalog::default();
        catalog.set_days(&days(&items));
        read(&mut catalog, &items, 0..9_999);
        catalog.let_go(5_000..5_040);
        assert!((5_000..5_040).all(|at| catalog.get(at).is_some()));
        assert!(catalog.known().count() <= 2 * PAGE + 80);
        assert_eq!(catalog.len(), 10_000);
        read(&mut catalog, &items, 0..30);
        assert_eq!(catalog.get(0), Some(&items[0]));
    }

    #[test]
    fn a_day_without_anything_leads_to_an_earlier_one() {
        let items = library(&[2, 2]);
        let mut catalog = Catalog::default();
        catalog.set_days(&days(&items));
        let newest = catalog.sections[0].date;
        assert_eq!(catalog.start_of(newest), Some(0));
        assert_eq!(catalog.start_of(newest.tomorrow().unwrap()), Some(0));
        assert_eq!(catalog.start_of(newest.yesterday().unwrap()), Some(2));
        assert_eq!(catalog.start_of(Date::constant(1970, 1, 2)), None);
    }
}
