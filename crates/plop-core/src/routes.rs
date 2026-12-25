//! Which way a send's next pieces go while both ways are open. The direct one is preferred, unless
//! it's clearly slower than the server.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::time::Instant;

/// A speed is what moved in this long, while nothing went the other way.
const WINDOW: Duration = Duration::from_secs(5);
/// A direct connection this fast stays, without finding out how fast the server is.
const FAST: f64 = 10e6;
/// How much of the server's speed the direct way needs. It spares the server, so a bit less will do.
const ENOUGH: f64 = 0.7;
/// Finding out how fast the server is takes about two windows, so there has to be as much left.
const WORTH_IT: Duration = Duration::from_secs(10);
/// How long it's known how fast the server is.
const TRUE_FOR: Duration = Duration::from_secs(180);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    Server,
    Direct,
}

/// How things are at some moment.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    pub at: Instant,
    /// What went over the network so far.
    pub server_bytes: u64,
    pub direct_bytes: u64,
    /// Whether pieces are still on their way.
    pub server_moves: bool,
    pub direct_moves: bool,
    /// What didn't arrive yet. Nothing once all of it is on its way: the wait for the last
    /// confirmations says nothing about how fast either way is.
    pub left: u64,
    /// The person's own, which holds for both ways.
    pub limit: Option<u64>,
}

pub(crate) struct Choice {
    way: Way,
    is_open: bool,
    /// Trying the server out, to compare the two.
    on_trial: bool,
    server_speed: Option<f64>,
    /// When the server was last in use.
    server_seen: Option<Instant>,
    direct_speed: Option<f64>,
    /// Since only this way was in use.
    alone: VecDeque<(Instant, u64)>,
}

impl Choice {
    pub fn new() -> Self {
        Self {
            way: Way::Server,
            is_open: false,
            on_trial: false,
            server_speed: None,
            server_seen: None,
            direct_speed: None,
            alone: VecDeque::new(),
        }
    }

    /// Where the next piece goes.
    pub fn way(&self) -> Way {
        self.way
    }

    /// Whether the open direct connection turned out to be of no use.
    pub fn gave_up_direct(&self) -> bool {
        self.is_open && self.way == Way::Server && !self.on_trial
    }

    pub fn direct_opened(&mut self) {
        self.is_open = true;
        self.go(Way::Direct);
    }

    pub fn direct_closed(&mut self) {
        self.is_open = false;
        self.go(Way::Server);
    }

    /// It may work again, however fast it is then.
    pub fn server_is_back(&mut self) {
        self.server_speed = self.server_speed.filter(|speed| *speed > 0.0);
    }

    /// Whatever keeps it from working, the direct way can't be slower.
    pub fn server_failed(&mut self) {
        (self.server_speed, self.server_seen) = (Some(0.0), None);
        if self.is_open {
            self.go(Way::Direct);
        }
    }

    fn go(&mut self, way: Way) {
        self.way = way;
        self.on_trial = false;
        self.alone.clear();
    }

    /// Learns how fast each way is, and changes to the other one if that's better.
    pub fn look(&mut self, seen: Seen) {
        let (moved, other_moves) = match self.way {
            Way::Server => (seen.server_bytes, seen.direct_moves),
            Way::Direct => (seen.direct_bytes, seen.server_moves),
        };
        if other_moves || seen.left == 0 {
            self.alone.clear();
            return;
        }
        self.alone.push_back((seen.at, moved));
        while self
            .alone
            .get(1)
            .is_some_and(|(at, _)| seen.at - *at >= WINDOW)
        {
            self.alone.pop_front();
        }
        let (since, before) = self.alone[0];
        let time = seen.at - since;
        if time < WINDOW {
            return;
        }
        let speed = (moved - before) as f64 / time.as_secs_f64();
        match self.way {
            Way::Server => (self.server_speed, self.server_seen) = (Some(speed), Some(seen.at)),
            Way::Direct => self.direct_speed = Some(speed),
        }
        self.compare(seen);
    }

    fn compare(&mut self, seen: Seen) {
        if self.server_seen.is_some_and(|at| seen.at - at >= TRUE_FOR) {
            (self.server_speed, self.server_seen) = (None, None);
        }
        let (true, Some(direct)) = (self.is_open, self.direct_speed) else {
            return;
        };
        let limit = seen.limit.map_or(f64::INFINITY, |limit| limit as f64);
        match self.server_speed.map(|speed| speed.min(limit)) {
            Some(server) if direct < server * ENOUGH => self.go(Way::Server),
            Some(_) if self.way == Way::Server => self.go(Way::Direct),
            Some(_) => {}
            None if direct < FAST.min(limit * ENOUGH)
                && seen.left as f64 > direct * WORTH_IT.as_secs_f64() =>
            {
                self.go(Way::Server);
                self.on_trial = true;
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: f64 = 1e6;

    /// A line on which each way has a speed of its own, looked at twice a second.
    struct Line {
        choice: Choice,
        seen: Seen,
        server: f64,
        direct: f64,
    }

    impl Line {
        fn new(server: f64, direct: f64) -> Self {
            Self {
                choice: Choice::new(),
                seen: Seen {
                    at: Instant::now(),
                    server_bytes: 0,
                    direct_bytes: 0,
                    server_moves: false,
                    direct_moves: false,
                    left: 10_000_000_000,
                    limit: None,
                },
                server,
                direct,
            }
        }

        /// Returns which way each half second went.
        fn run(&mut self, seconds: u64) -> Vec<Way> {
            (0..2 * seconds)
                .map(|_| {
                    let way = self.choice.way();
                    let limit = self.seen.limit.map_or(f64::INFINITY, |l| l as f64);
                    let bytes = |speed: f64| (speed.min(limit) / 2.0) as u64;
                    self.seen.at += Duration::from_millis(500);
                    match way {
                        Way::Server => self.seen.server_bytes += bytes(self.server),
                        Way::Direct => self.seen.direct_bytes += bytes(self.direct),
                    }
                    self.choice.look(self.seen);
                    way
                })
                .collect()
        }

        fn time_by_server(&mut self, seconds: u64) -> usize {
            let ways = self.run(seconds);
            ways.iter().filter(|way| **way == Way::Server).count() / 2
        }
    }

    #[test]
    fn a_fast_direct_connection_takes_over_and_stays() {
        let mut line = Line::new(5.0 * MB, 40.0 * MB);
        assert_eq!(line.time_by_server(10), 10);
        line.choice.direct_opened();
        assert_eq!(line.time_by_server(60), 0);
        assert!(!line.choice.gave_up_direct());
    }

    #[test]
    fn one_slower_than_the_server_is_given_up() {
        let mut line = Line::new(5.0 * MB, 1.0 * MB);
        line.run(10);
        line.choice.direct_opened();
        line.run(6);
        assert_eq!(line.choice.way(), Way::Server);
        assert!(line.choice.gave_up_direct());
        line.choice.direct_closed();
        assert!(!line.choice.gave_up_direct());
        assert_eq!(line.time_by_server(60), 60);
    }

    #[test]
    fn a_slow_one_is_compared_once_with_a_server_of_unknown_speed() {
        for (server, stays) in [(1.0, true), (2.5, true), (4.0, false)] {
            let mut line = Line::new(server * MB, 2.0 * MB);
            line.choice.direct_opened();
            let time = line.time_by_server(60);
            assert_eq!(line.choice.way() == Way::Direct, stays, "{server}");
            assert_eq!(line.choice.gave_up_direct(), !stays, "{server}");
            assert!(!stays || (4..=6).contains(&time), "{server}: {time}");
        }
    }

    #[test]
    fn one_that_becomes_slow_is_given_up() {
        let mut line = Line::new(5.0 * MB, 40.0 * MB);
        line.run(10);
        line.choice.direct_opened();
        line.run(10);
        line.direct = 0.0;
        line.run(10);
        assert!(line.choice.gave_up_direct());
    }

    #[test]
    fn a_limit_makes_neither_look_slow() {
        let mut line = Line::new(5.0 * MB, 40.0 * MB);
        line.run(10);
        line.choice.direct_opened();
        line.seen.limit = Some(1_000_000);
        assert_eq!(line.time_by_server(60), 0);

        let mut line = Line::new(5.0 * MB, 40.0 * MB);
        line.seen.limit = Some(1_000_000);
        line.choice.direct_opened();
        assert_eq!(line.time_by_server(60), 0, "there's nothing to find out");
    }

    #[test]
    fn little_is_left_to_the_direct_connection() {
        let mut line = Line::new(5.0 * MB, 2.0 * MB);
        line.seen.left = 15_000_000;
        line.choice.direct_opened();
        assert_eq!(line.time_by_server(60), 0);
    }

    #[test]
    fn waiting_for_the_last_confirmations_isnt_slowness() {
        let mut line = Line::new(2.0 * MB, 4.0 * MB);
        line.run(10);
        line.choice.direct_opened();
        line.run(10);
        (line.direct, line.seen.left) = (0.0, 0);
        assert_eq!(line.time_by_server(60), 0);
    }

    #[test]
    fn a_server_that_fails_is_never_faster() {
        let mut line = Line::new(5.0 * MB, 2.0 * MB);
        line.choice.direct_opened();
        line.run(6);
        assert_eq!(line.choice.way(), Way::Server, "it's tried out");
        assert!(!line.choice.gave_up_direct());
        line.choice.server_failed();
        assert_eq!(line.time_by_server(60), 0);
    }

    #[test]
    fn what_still_goes_the_other_way_isnt_measured() {
        let mut line = Line::new(5.0 * MB, 40.0 * MB);
        line.run(10);
        line.choice.direct_opened();
        line.direct = 0.1 * MB;
        line.seen.server_moves = true;
        assert_eq!(line.time_by_server(30), 0);
        line.seen.server_moves = false;
        line.run(6);
        assert!(line.choice.gave_up_direct());
    }
}
