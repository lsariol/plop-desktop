//! Starting again by itself: after a crash, and when memory was lost somewhere.

use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;

/// Plop needs about 20 MB without a window. Beyond this, something keeps what it shouldn't.
const FAR_ABOVE_NORMAL: u64 = 150 << 20;
/// A restart that didn't help isn't repeated for this long.
const BETWEEN_MEMORY_RESTARTS: Duration = Duration::from_secs(3600);
/// After this many crashes within `CRASH_PERIOD`, Plop stays closed.
const CRASHES_ALLOWED: usize = 3;
const CRASH_PERIOD: Duration = Duration::from_secs(600);

/// Whether to start again to give memory back. `running` is how long this Plop has been running.
pub fn is_bloated(private_bytes: u64, idle: bool, running: Duration) -> bool {
    idle && private_bytes > FAR_ABOVE_NORMAL && running > BETWEEN_MEMORY_RESTARTS
}

/// The times of recent crashes, in a small file.
#[derive(Clone)]
pub struct Crashes {
    file: PathBuf,
}

impl Crashes {
    pub fn new(folder: &Path) -> Self {
        Self {
            file: folder.join("crashes.txt"),
        }
    }

    /// Records a crash and answers whether to start again.
    pub fn record(&self, now: Timestamp) -> bool {
        let earlier = std::fs::read_to_string(&self.file).unwrap_or_default();
        let mut recent: Vec<Timestamp> = earlier
            .lines()
            .filter_map(|line| line.parse().ok())
            .filter(|at| {
                let ago = now.duration_since(*at);
                !ago.is_negative() && ago.unsigned_abs() < CRASH_PERIOD
            })
            .collect();
        recent.push(now);
        let lines: Vec<String> = recent.iter().map(Timestamp::to_string).collect();
        // Without the file Plop couldn't tell a crash that repeats, so it stays closed.
        std::fs::write(&self.file, lines.join("\n")).is_ok() && recent.len() <= CRASHES_ALLOWED
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarts_for_memory_only_when_idle_and_not_again_soon() {
        let day = Duration::from_secs(24 * 3600);
        assert!(is_bloated(300 << 20, true, day));
        assert!(!is_bloated(300 << 20, false, day));
        assert!(!is_bloated(300 << 20, true, Duration::from_secs(600)));
        assert!(!is_bloated(40 << 20, true, day));
    }

    #[test]
    fn gives_up_after_a_few_crashes_in_a_row() {
        let folder = std::env::temp_dir().join(format!("plop-test-crashes-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let crashes = Crashes::new(&folder);
        let at = |second: i64| Timestamp::from_second(1_800_000_000 + second).unwrap();
        let restarts = [0, 10, 20, 30].map(|second| crashes.record(at(second)));
        assert_eq!(restarts, [true, true, true, false]);
        assert!(crashes.record(at(3600)));
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(!crashes.record(at(9000)));
    }
}
