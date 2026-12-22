//! Starting again by itself: after a crash, and when memory was lost somewhere.

use std::time::Duration;

use jiff::Timestamp;

/// Plop needs about 20 MB without a window. Beyond this, something keeps what it shouldn't.
const FAR_ABOVE_NORMAL: u64 = 150 << 20;
/// A restart that didn't help isn't repeated for this long.
const BETWEEN_MEMORY_RESTARTS: Duration = Duration::from_secs(3600);
/// After this many crashes within `CRASH_PERIOD`, Plop stays closed.
const CRASHES_ALLOWED: usize = 3;
const CRASH_PERIOD: i64 = 600;

/// Whether to start again to give memory back. `running` is how long this Plop has been running.
pub fn is_bloated(private_bytes: u64, idle: bool, running: Duration) -> bool {
    idle && private_bytes > FAR_ABOVE_NORMAL && running > BETWEEN_MEMORY_RESTARTS
}

/// When Plop crashed recently, in seconds since 1970. Each Plop hands it to the one it starts, so
/// it needs no file, which a full disk would lose.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Crashes(Vec<i64>);

impl Crashes {
    /// Reads what `to_argument` wrote.
    pub fn from_argument(argument: &str) -> Self {
        Self(
            argument
                .split(',')
                .filter_map(|at| at.parse().ok())
                .collect(),
        )
    }

    pub fn to_argument(&self) -> String {
        let times: Vec<String> = self.0.iter().map(i64::to_string).collect();
        times.join(",")
    }

    /// The crashes the next Plop has to know about, or none if starting again doesn't help.
    pub fn after_another(&self, now: Timestamp) -> Option<Self> {
        let now = now.as_second();
        let is_recent = |at: &i64| (0..CRASH_PERIOD).contains(&(now - at));
        let mut recent: Vec<i64> = self.0.iter().copied().filter(is_recent).collect();
        recent.push(now);
        (recent.len() <= CRASHES_ALLOWED).then_some(Self(recent))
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
        let at = |second: i64| Timestamp::from_second(1_800_000_000 + second).unwrap();
        let mut crashes = Crashes::default();
        for second in [0, 10, 20] {
            let next = crashes.after_another(at(second)).unwrap();
            crashes = Crashes::from_argument(&next.to_argument());
            assert_eq!(crashes, next);
        }
        assert_eq!(crashes.after_another(at(30)), None);
        let much_later = crashes.after_another(at(3600)).unwrap();
        assert_eq!(much_later.0.len(), 1);
        assert_eq!(Crashes::from_argument("nonsense,,"), Crashes::default());
    }
}
