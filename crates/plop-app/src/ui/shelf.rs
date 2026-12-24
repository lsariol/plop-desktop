//! Where everything in the library is. Each row's height is known without drawing it, so only
//! what's in sight has to be drawn, however much there is.

use std::ops::Range;

use crate::library::Group;
use crate::preferences::View;

/// How wide a tile is at least, in a narrow window and in a wide one. Changing this changes how
/// large everything in the library is.
const LEAST_TILE: (f32, f32) = (156., 196.);
/// The same for the gallery.
const LEAST_PICTURE: (f32, f32) = (140., 190.);
/// Between tiles, and between the pictures of the gallery.
const GAP: f32 = 16.;
const SEAM: f32 = 4.;
/// Around the page.
pub const MARGIN: f32 = 32.;
/// The day above its things.
pub const TITLE: f32 = 44.;
const AFTER_GROUP: f32 = 12.;
/// The words below the picture.
const CAPTION: f32 = 62.;
const LIST_ROW: f32 = 64.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row {
    /// The title of a group, and the first thing after it.
    Title(usize, usize),
    /// The things from the first to before the second.
    Things(usize, usize),
}

impl Row {
    fn first(self) -> usize {
        match self {
            Self::Title(_, first) | Self::Things(first, _) => first,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub top: f32,
    pub height: f32,
    pub row: Row,
}

/// Where a key leads from the thing that's chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shelf {
    pub rows: Vec<Placed>,
    pub height: f32,
    pub columns: usize,
    /// How wide each thing is.
    pub width: f32,
    /// Between things beside each other.
    pub gap: f32,
    pub margin: f32,
    /// How much larger than usual the text is.
    pub scale: f32,
    count: usize,
}

impl Shelf {
    pub fn new(groups: &[Group], view: View, full_width: f32, scale: f32) -> Self {
        let width = (full_width - 2. * MARGIN).max(1.);
        // As many as fit beside each other, and how wide that makes them.
        let across = |(narrow, wide): (f32, f32), gap: f32| {
            // Larger text needs wider tiles, but not so wide that few are left.
            let least = if width < 800. { narrow } else { wide } * scale.min(1.5);
            let columns = ((width + gap) / (least + gap)).floor().max(1.);
            (columns as usize, ((width + gap) / columns - gap).floor())
        };
        let (columns, thing_width, thing_height, gap) = match view {
            View::Tiles => {
                let (columns, tile) = across(LEAST_TILE, GAP);
                let height = picture_height(tile) + CAPTION * scale;
                (columns, tile, height, GAP)
            }
            View::Gallery => {
                let (columns, side) = across(LEAST_PICTURE, SEAM);
                (columns, side, side, SEAM)
            }
            View::List => (1, width, LIST_ROW * scale, 0.),
        };
        let mut shelf = Self {
            columns,
            width: thing_width,
            gap,
            margin: MARGIN,
            scale,
            ..Self::default()
        };
        for (at, group) in groups.iter().enumerate() {
            shelf.push(TITLE * scale, Row::Title(at, shelf.count), 0.);
            let end = shelf.count + group.count;
            while shelf.count < end {
                let next = (shelf.count + columns).min(end);
                shelf.push(thing_height, Row::Things(shelf.count, next), gap);
                shelf.count = next;
            }
            shelf.height += AFTER_GROUP;
        }
        shelf
    }

    fn push(&mut self, height: f32, row: Row, gap: f32) {
        let top = self.height;
        self.rows.push(Placed { top, height, row });
        self.height += height + gap;
    }

    /// The rows between two heights.
    pub fn within(&self, top: f32, bottom: f32) -> Range<usize> {
        let first = self.rows.partition_point(|row| row.top + row.height <= top);
        let last = self.rows.partition_point(|row| row.top < bottom);
        first..last.max(first)
    }

    /// The row a thing is in.
    pub fn row_of(&self, thing: usize) -> Option<Placed> {
        self.place_of(thing).map(|at| self.rows[at])
    }

    fn place_of(&self, thing: usize) -> Option<usize> {
        let after = self.rows.partition_point(|row| row.row.first() <= thing);
        (thing < self.count).then(|| after - 1)
    }

    /// The thing a key leads to, in a window that shows `page` of the height.
    pub fn step(&self, from: usize, step: Step, page: f32) -> usize {
        let last = self.count.saturating_sub(1);
        let Some(at) = self.place_of(from) else {
            return last;
        };
        let column = from - self.rows[at].row.first();
        let there = |row: &Placed| match row.row {
            Row::Title(..) => None,
            Row::Things(first, end) => Some((first + column).min(end - 1)),
        };
        let (before, after) = (&self.rows[..at], &self.rows[at + 1..]);
        let top = self.rows[at].top;
        match step {
            Step::Left => from.saturating_sub(1),
            Step::Right => (from + 1).min(last),
            Step::First => 0,
            Step::Last => last,
            Step::Up => before.iter().rev().find_map(there).unwrap_or(from),
            Step::Down => after.iter().find_map(there).unwrap_or(from),
            Step::PageUp => {
                let near = |row: &&Placed| row.top >= top - page;
                let mut near = before.iter().filter(near);
                near.find_map(there).unwrap_or(from)
            }
            Step::PageDown => {
                let near = after.partition_point(|row| row.top <= top + page);
                let mut near = after[..near].iter().rev();
                near.find_map(there).unwrap_or(from)
            }
        }
    }
}

/// How high the picture on a tile is.
pub fn picture_height(tile_width: f32) -> f32 {
    (tile_width * 0.8).round()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shelf(counts: &[usize], view: View, width: f32) -> Shelf {
        let group = |count: &usize| Group {
            title: String::new(),
            count: *count,
        };
        let groups: Vec<_> = counts.iter().map(group).collect();
        Shelf::new(&groups, view, width, 1.)
    }

    #[test]
    fn tiles_fill_the_width() {
        for (width, columns) in [(200., 1), (408., 2), (668., 3), (1368., 6), (2344., 10)] {
            let shelf = shelf(&[30], View::Tiles, width);
            assert_eq!(shelf.columns, columns, "{width}");
            let across = shelf.columns as f32 * (shelf.width + GAP) - GAP;
            assert!((0. ..shelf.columns as f32).contains(&(width - 2. * MARGIN - across)));
        }
    }

    #[test]
    fn keys_lead_across_groups() {
        // Three columns: 0 1 2 / 3, then 4 5, then 6 7 8 / 9.
        let shelf = shelf(&[4, 2, 4], View::Tiles, 668.);
        let step = |from, step| shelf.step(from, step, 520.);
        assert_eq!(step(2, Step::Down), 3, "a shorter row");
        assert_eq!(step(3, Step::Down), 4);
        assert_eq!(step(5, Step::Down), 7);
        assert_eq!(step(8, Step::Up), 5);
        assert_eq!((step(0, Step::Up), step(9, Step::Down)), (0, 9));
        assert_eq!((step(0, Step::Left), step(9, Step::Right)), (0, 9));
        assert_eq!((step(5, Step::Right), step(4, Step::Left)), (6, 3));
        assert_eq!((step(5, Step::First), step(5, Step::Last)), (0, 9));
        assert_eq!(step(0, Step::PageDown), 4);
        assert_eq!(step(9, Step::PageUp), 4);
        assert_eq!(step(5, Step::PageUp), 1);
    }

    #[test]
    fn only_rows_in_sight_are_found_among_thousands() {
        let days = vec![17; 3000];
        let shelf = shelf(&days, View::Tiles, 1368.);
        let half = shelf.height / 2.;
        let seen = shelf.within(half, half + 700.);
        assert!((3..8).contains(&seen.len()), "{seen:?}");
        let above = shelf.rows[seen.start - 1];
        assert!(above.top + above.height <= half);
        assert!(shelf.rows[seen.end].top >= half + 700.);
        let row = shelf.row_of(50_999).unwrap();
        assert_eq!(row.row, Row::Things(50_995, 51_000));
        assert_eq!(shelf.row_of(51_000), None);
    }
}
