//! How fast bytes may go in one direction, all transfers and routes together: within the person's
//! limit, and those of small transfers first.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use crate::engine::lock;
use crate::queue::Class;

/// How many bytes ask at once.
pub(crate) const PART: usize = 64 << 10;
/// What wasn't used of the limit for this long may still be, since timers are late.
const CREDIT: Duration = Duration::from_millis(100);
/// How long after a small piece began large ones may be held back for it.
const COURTESY: Duration = Duration::from_secs(10);
/// A part of a large one still passes after so many of small ones, or this long after the last, so
/// that a stream of small ones doesn't make a large one run out of time.
const SHARE: usize = 8;
const SIGN_OF_LIFE: Duration = Duration::from_secs(1);

pub(crate) struct Pace {
    state: Mutex<State>,
    news: Notify,
}

struct State {
    /// Bytes a second.
    limit: Option<u64>,
    /// When the limit allows the next bytes.
    free_at: Instant,
    /// How many small pieces are moving, and until when large ones are held back for them.
    small: usize,
    courtesy_until: Instant,
    large_passed_at: Instant,
    small_since: usize,
}

impl State {
    /// When to ask again. None if the bytes may go now.
    fn wait(&self, class: Class, now: Instant) -> Option<Instant> {
        let mut until = now;
        if class == Class::Large && self.small > 0 && self.small_since < SHARE {
            let sign_of_life = self.large_passed_at + SIGN_OF_LIFE;
            until = until.max(self.courtesy_until.min(sign_of_life));
        }
        if self.limit.is_some() {
            until = until.max(self.free_at);
        }
        (until > now).then_some(until)
    }

    fn pass(&mut self, class: Class, bytes: usize, now: Instant) {
        if let Some(limit) = self.limit {
            let from = self.free_at.max(now.checked_sub(CREDIT).unwrap_or(now));
            self.free_at = from + Duration::from_secs_f64(bytes as f64 / limit as f64);
        }
        match class {
            Class::Small => self.small_since += 1,
            Class::Large => (self.small_since, self.large_passed_at) = (0, now),
        }
    }
}

impl Pace {
    pub fn new(limit: Option<u64>) -> Self {
        let now = Instant::now();
        Self {
            state: Mutex::new(State {
                limit,
                free_at: now,
                small: 0,
                courtesy_until: now,
                large_passed_at: now,
                small_since: 0,
            }),
            news: Notify::new(),
        }
    }

    pub fn set_limit(&self, limit: Option<u64>) {
        let mut state = lock(&self.state);
        state.limit = limit;
        // What a slower limit made the next bytes wait for doesn't count any more.
        state.free_at = Instant::now();
        drop(state);
        self.news.notify_waiters();
    }

    /// Waits until so many bytes may go.
    pub async fn pass(&self, class: Class, bytes: usize) {
        loop {
            let news = self.news.notified();
            let wait = {
                let mut state = lock(&self.state);
                let now = Instant::now();
                let Some(wait) = state.wait(class, now) else {
                    state.pass(class, bytes, now);
                    if state.small_since == SHARE {
                        self.news.notify_waiters();
                    }
                    return;
                };
                wait
            };
            tokio::select! {
                () = tokio::time::sleep_until(wait) => {}
                () = news => {}
            }
        }
    }

    /// Says that a piece's bytes begin to move. Those of a small one go first until this is
    /// dropped.
    pub fn begin(self: &Arc<Self>, class: Class) -> Moving {
        if class == Class::Small {
            let mut state = lock(&self.state);
            state.small += 1;
            state.courtesy_until = Instant::now() + COURTESY;
        }
        Moving {
            pace: self.clone(),
            class,
        }
    }
}

pub(crate) struct Moving {
    pace: Arc<Pace>,
    class: Class,
}

impl Drop for Moving {
    fn drop(&mut self) {
        if self.class == Class::Small {
            let mut state = lock(&self.pace.state);
            state.small -= 1;
            if state.small == 0 {
                self.pace.news.notify_waiters();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    async fn time_for(pace: &Pace, class: Class, bytes: usize) -> f64 {
        let started = Instant::now();
        for _ in 0..bytes / PART {
            pace.pass(class, PART).await;
        }
        started.elapsed().as_secs_f64()
    }

    #[tokio::test(start_paused = true)]
    async fn everything_together_stays_within_the_limit() {
        let pace = Arc::new(Pace::new(Some(1 << 20)));
        let started = Instant::now();
        let several = (0..4).map(|_| {
            let pace = pace.clone();
            tokio::spawn(async move { time_for(&pace, Class::Large, 1 << 20).await })
        });
        for one in several.collect::<Vec<_>>() {
            one.await.unwrap();
        }
        let took = started.elapsed().as_secs_f64();
        assert!((3.5..4.5).contains(&took), "4 MiB at 1 MiB/s took {took} s");
    }

    #[tokio::test(start_paused = true)]
    async fn a_limit_changes_at_once() {
        let pace = Arc::new(Pace::new(Some(1 << 10)));
        pace.pass(Class::Large, PART).await;
        let waiting = {
            let pace = pace.clone();
            tokio::spawn(async move { time_for(&pace, Class::Large, 1 << 20).await })
        };
        tokio::time::sleep(Duration::from_secs(1)).await;
        pace.set_limit(None);
        let took = waiting.await.unwrap();
        assert!(took < 1.1, "it still waited {took} s");
        pace.set_limit(Some(1 << 20));
        let took = time_for(&pace, Class::Large, 2 << 20).await;
        assert!((1.5..2.5).contains(&took), "{took}");
    }

    /// At the lowest limit too, a large piece is there before the server's five minutes are over.
    #[tokio::test(start_paused = true)]
    async fn a_large_one_is_in_time_beside_a_stream_of_small_ones() {
        for limit in [crate::LOWEST_LIMIT, 64 << 10, 200 << 10] {
            let pace = Arc::new(Pace::new(Some(limit)));
            let small = pace.clone();
            tokio::spawn(async move {
                loop {
                    let _small = small.begin(Class::Small);
                    time_for(&small, Class::Small, 4 << 20).await;
                }
            });
            tokio::time::sleep(Duration::from_millis(1)).await;
            let took = time_for(&pace, Class::Large, 4 << 20).await;
            assert!(took < 290.0, "at {limit}: {took} s");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn small_ones_go_first_but_never_forever() {
        for limit in [None, Some(1 << 20)] {
            let pace = Arc::new(Pace::new(limit));
            pace.pass(Class::Large, PART).await;
            let small = pace.begin(Class::Small);
            let large = {
                let pace = pace.clone();
                tokio::spawn(async move { time_for(&pace, Class::Large, 1 << 20).await })
            };
            tokio::task::yield_now().await;
            let took = time_for(&pace, Class::Small, 1 << 20).await;
            assert!(took < 1.3, "{limit:?}: {took}");
            assert!(!large.is_finished(), "{limit:?}");
            drop(small);
            let took = large.await.unwrap();
            assert!(took < 2.5, "{limit:?}: {took}");

            // One that got stuck holds nothing up for long.
            let _stuck = pace.begin(Class::Small);
            let took = time_for(&pace, Class::Large, 4 << 20).await;
            assert!(took < 15.0, "{limit:?}: {took}");
        }
    }
}
