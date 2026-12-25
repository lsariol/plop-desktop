use serde::{Deserialize, Serialize};

/// A range of chunk numbers, both ends included, as the API writes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Range(pub u64, pub u64);

/// A set of a transfer's chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChunkSet {
    total: u64,
    bits: Vec<u64>,
}

impl ChunkSet {
    pub fn new(total: u64) -> Self {
        Self {
            total,
            bits: vec![0; total.div_ceil(64) as usize],
        }
    }

    pub fn from_ranges(total: u64, ranges: &[Range]) -> Self {
        let mut set = Self::new(total);
        for Range(first, last) in ranges {
            for chunk in *first..=(*last).min(total.saturating_sub(1)) {
                set.insert(chunk);
            }
        }
        set
    }

    pub fn of(total: u64, chunks: impl Iterator<Item = u64>) -> Self {
        let mut set = Self::new(total);
        chunks.for_each(|chunk| set.insert(chunk));
        set
    }

    /// Removes the chunks that aren't in the other set, which has the same total.
    pub fn keep_only(&mut self, other: &Self) {
        for (bits, others) in self.bits.iter_mut().zip(&other.bits) {
            *bits &= others;
        }
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn remove(&mut self, chunk: u64) {
        if chunk < self.total {
            self.bits[(chunk / 64) as usize] &= !(1 << (chunk % 64));
        }
    }

    pub fn insert(&mut self, chunk: u64) {
        if chunk < self.total {
            self.bits[(chunk / 64) as usize] |= 1 << (chunk % 64);
        }
    }

    pub fn contains(&self, chunk: u64) -> bool {
        chunk < self.total && self.bits[(chunk / 64) as usize] & (1 << (chunk % 64)) != 0
    }

    pub fn missing(&self) -> impl Iterator<Item = u64> + '_ {
        let words = self.bits.iter().zip((0..self.total).step_by(64));
        words
            .filter(|(word, _)| **word != u64::MAX)
            .flat_map(|(_, first)| first..self.total.min(first + 64))
            .filter(|chunk| !self.contains(*chunk))
    }

    pub fn is_full(&self) -> bool {
        self.missing().next().is_none()
    }
}

/// Joins sorted chunk numbers into ranges.
pub(crate) fn to_ranges(chunks: impl IntoIterator<Item = u64>) -> Vec<Range> {
    let mut ranges: Vec<Range> = Vec::new();
    for chunk in chunks {
        match ranges.last_mut() {
            Some(Range(_, last)) if *last + 1 == chunk => *last = chunk,
            _ => ranges.push(Range(chunk, chunk)),
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_become_sets_and_back() {
        // A server's ranges may reach past the end; those chunks don't exist.
        let set = ChunkSet::from_ranges(130, &[Range(0, 2), Range(64, 64), Range(128, u64::MAX)]);
        let have: Vec<u64> = (0..200).filter(|c| set.contains(*c)).collect();
        assert_eq!(have, [0, 1, 2, 64, 128, 129]);
        assert_eq!(
            to_ranges(have),
            [Range(0, 2), Range(64, 64), Range(128, 129)]
        );
        assert_eq!(set.missing().count(), 124);
        assert!(ChunkSet::new(0).is_full());
        assert_eq!(ChunkSet::from_ranges(0, &[Range(0, 5)]), ChunkSet::new(0));
        assert_eq!(serde_json::to_string(&Range(1, 2)).unwrap(), "[1,2]");
    }
}
