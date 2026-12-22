//! Starting again by itself: after a crash, and when memory was lost somewhere.

use std::panic::PanicHookInfo;
use std::time::Duration;

use jiff::Timestamp;

/// Plop needs about 20 MB without a window. Beyond this, something keeps what it shouldn't.
const FAR_ABOVE_NORMAL: u64 = 150 << 20;
/// A restart that didn't help isn't repeated for this long.
const BETWEEN_MEMORY_RESTARTS: Duration = Duration::from_secs(3600);
/// How many crashes are too many to start again, each within a number of seconds.
const CRASHES_ALLOWED: [(usize, i64); 2] = [(3, 600), (10, DAY)];
const DAY: i64 = 24 * 3600;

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
        let within = |period: i64| move |at: &i64| (0..period).contains(&(now - at));
        let mut recent: Vec<i64> = self.0.iter().copied().filter(within(DAY)).collect();
        recent.push(now);
        let is_allowed =
            |(most, period)| recent.iter().copied().filter(within(period)).count() <= most;
        CRASHES_ALLOWED
            .into_iter()
            .all(is_allowed)
            .then_some(Self(recent))
    }
}

/// Whether a panic outside the main thread ends Plop all the same. Rust stops the process after
/// one that can't unwind, and only its words tell.
pub fn is_fatal(panic: &PanicHookInfo) -> bool {
    let words = panic.payload_as_str().unwrap_or_default();
    words.starts_with("panic in a function that cannot unwind")
        || words.starts_with("panic in a destructor during cleanup")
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
        assert!(crashes.after_another(at(3600)).is_some());
        assert_eq!(Crashes::from_argument("nonsense,,"), Crashes::default());
    }

    #[test]
    fn gives_up_when_it_crashes_all_day() {
        let hour = |hour: i64| Timestamp::from_second(1_800_000_000 + hour * 3600).unwrap();
        let mut crashes = Crashes::default();
        for at in 0..10 {
            crashes = crashes.after_another(hour(at)).unwrap();
        }
        assert_eq!(crashes.after_another(hour(10)), None);
        let next_day = crashes.after_another(hour(30)).unwrap();
        assert_eq!(next_day.0.len(), 4);
    }

    /// Starts this same test in a second process, whose thread panics where nothing may unwind.
    #[test]
    fn a_panic_that_cannot_unwind_is_noticed() {
        use std::sync::atomic::{AtomicU32, Ordering};
        const NOTE: &str = "PLOP_TEST_PANIC_NOTE";
        extern "C" fn cannot_unwind() {
            panic!("the first panic");
        }
        if let Some(note) = std::env::var_os(NOTE) {
            let panics = AtomicU32::new(0);
            std::panic::set_hook(Box::new(move |panic| {
                if panics.fetch_add(1, Ordering::SeqCst) == 0 {
                    assert!(!is_fatal(panic));
                    return;
                }
                std::fs::write(&note, is_fatal(panic).to_string()).unwrap();
                // Before Rust ends it in a way that Windows may report.
                plop_os::process::end_now();
            }));
            let _ = std::thread::spawn(|| cannot_unwind()).join();
            unreachable!("the panic ends the process");
        }
        let note = std::env::temp_dir().join(format!("plop-test-panic-{}", std::process::id()));
        let ran = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["a_panic_that_cannot_unwind", "--test-threads=1"])
            .env(NOTE, &note)
            .output()
            .unwrap();
        assert!(!ran.status.success());
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "true");
        std::fs::remove_file(note).unwrap();
    }
}
