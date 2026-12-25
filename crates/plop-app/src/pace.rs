//! How fast something moves, how long it still takes and what it went through, in words.

use plop_core::{Direction, Stage, Transfer, TransferRoute};

use crate::present::{peer_name, trouble, trouble_words};
use crate::text::{count, plain, size};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// Stands where something can't be known, so what's below it stays where it is.
const UNKNOWN: &str = "–";

pub fn rate(bytes_per_second: u64) -> String {
    format!("{}/s", size(bytes_per_second.max(1024)))
}

/// A limit a person can choose: `1 MB/s` and not `1.0 MB/s`.
pub fn limit(bytes_per_second: u64) -> String {
    rate(bytes_per_second).replace(".0 ", " ")
}

/// About how long something still takes, in steps that are large enough to stay for a while.
pub fn time_left(seconds: u64) -> String {
    let time = match seconds {
        0..=50 => format!("{} sec", seconds.div_ceil(10).max(1) * 10),
        _ => match seconds.div_ceil(MINUTE) * MINUTE {
            minutes if minutes < HOUR => format!("{} min", minutes / MINUTE),
            _ => match seconds.div_ceil(10 * MINUTE) * 10 * MINUTE {
                time if time >= DAY => count(time.div_ceil(DAY) as usize, "day", "days"),
                time if time % HOUR == 0 => format!("{} h", time / HOUR),
                time => format!("{} h {} min", time / HOUR, time % HOUR / MINUTE),
            },
        },
    };
    format!("{time} left")
}

fn stage_words(transfer: &Transfer, stage: Stage) -> String {
    if let Some(trouble) = trouble(transfer) {
        return trouble_words(trouble);
    }
    match stage {
        Stage::Preparing => "Getting the files ready".to_owned(),
        Stage::Waiting => "Waiting for its turn".to_owned(),
        Stage::Connecting => "Connecting".to_owned(),
        Stage::Moving => "Moving".to_owned(),
        Stage::Finishing => "Checking that everything is there".to_owned(),
        Stage::WaitingForDevice => format!("Waiting for {}", peer_name(transfer)),
        Stage::Paused => "Paused".to_owned(),
    }
}

fn route_words(transfer: &Transfer, route: TransferRoute) -> String {
    match route {
        TransferRoute::Direct => {
            let way = match transfer.direction {
                Direction::Incoming => "from",
                Direction::Outgoing => "to",
            };
            format!("Directly {way} {}", peer_name(transfer))
        }
        TransferRoute::Server => "Through your server".to_owned(),
        TransferRoute::Both {
            direct_bytes,
            server_bytes,
        } => format!(
            "{} directly, {} through your server",
            size(direct_bytes),
            size(server_bytes)
        ),
    }
}

/// What someone can look up about how a transfer goes or went: names and what they are. The same
/// ones all the while it's on its way. Empty where nothing is known, as for a message.
pub fn facts(transfer: &Transfer) -> Vec<(&'static str, String)> {
    let known = |words: Option<String>| words.unwrap_or_else(|| UNKNOWN.to_owned());
    let saved = match transfer.saved_bytes {
        0 => "Nothing".to_owned(),
        bytes => size(bytes),
    };
    let again = match transfer.retries {
        0 => "Nothing".to_owned(),
        pieces => count(pieces as usize, "piece", "pieces"),
    };
    let route = transfer.route.map(|route| route_words(transfer, route));
    let error = transfer.reason.as_deref().map(plain);
    let mut facts = Vec::new();
    if let Some(stage) = transfer.stage.filter(|_| !transfer.state.is_finished()) {
        if transfer.total_bytes == 0 {
            return facts;
        }
        facts.push(("Stage", stage_words(transfer, stage)));
        let (done, total) = (size(transfer.done_bytes), size(transfer.total_bytes));
        facts.push(("Moved", format!("{done} of {total}")));
        if transfer.files.len() > 1 {
            let is_done = |file: &&plop_core::TransferFile| file.done_bytes >= file.size;
            let done = transfer.files.iter().filter(is_done).count();
            facts.push(("Files", format!("{done} of {}", transfer.files.len())));
        }
        facts.push(("Speed", known(transfer.bytes_per_second.map(rate))));
        facts.push(("Time", known(transfer.seconds_left.map(time_left))));
        facts.push(("Compression saved", saved));
        facts.push(("Moved again", again));
        facts.push(("Route", known(route)));
    } else if let Some(route) = route {
        facts.push(("Route", route));
        facts.push(("Compression saved", saved));
        facts.push(("Moved again", again));
    }
    if !facts.is_empty()
        && let Some(error) = error
    {
        facts.push(("Error", error));
    }
    facts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::present::tests::arrived;
    use plop_core::{TransferState, Trouble};

    #[test]
    fn numbers_are_short_and_stay_for_a_while() {
        assert_eq!(rate(12 << 20), "12 MB/s");
        assert_eq!(rate(3), "1.0 KB/s");
        assert_eq!(limit(1 << 20), "1 MB/s");
        assert_eq!(limit(512 << 10), "512 KB/s");
        for (seconds, words) in [
            (0, "10 sec left"),
            (10, "10 sec left"),
            (11, "20 sec left"),
            (50, "50 sec left"),
            (51, "1 min left"),
            (61, "2 min left"),
            (59 * 60, "59 min left"),
            (59 * 60 + 1, "1 h left"),
            (3601, "1 h 10 min left"),
            (2 * 3600, "2 h left"),
            (23 * 3600 + 3001, "1 day left"),
            (u64::from(u32::MAX), "49711 days left"),
        ] {
            assert_eq!(time_left(seconds), words, "{seconds}");
        }
    }

    fn named<'a>(facts: &'a [(&str, String)], name: &str) -> Option<&'a str> {
        let found = facts.iter().find(|(known, _)| *known == name);
        found.map(|(_, words)| words.as_str())
    }

    #[test]
    fn the_same_facts_are_there_all_the_while_it_moves() {
        let mut transfer = arrived(1, None, &["a.jpg", "b.jpg"]);
        transfer.state = TransferState::Receiving;
        transfer.stage = Some(Stage::Connecting);
        transfer.files[1].done_bytes = 0;
        let names = |facts: &[(&'static str, String)]| -> Vec<&str> {
            facts.iter().map(|(name, _)| *name).collect()
        };
        let before = facts(&transfer);
        assert_eq!(named(&before, "Speed"), Some("–"));
        assert_eq!(named(&before, "Files"), Some("1 of 2"));
        transfer.stage = Some(Stage::Moving);
        transfer.bytes_per_second = Some(5 << 20);
        transfer.seconds_left = Some(100);
        transfer.saved_bytes = 3 << 20;
        transfer.retries = 1;
        transfer.route = Some(TransferRoute::Both {
            direct_bytes: 20 << 20,
            server_bytes: 10 << 20,
        });
        let moving = facts(&transfer);
        assert_eq!(names(&before), names(&moving));
        assert_eq!(named(&moving, "Speed"), Some("5.0 MB/s"));
        assert_eq!(named(&moving, "Time"), Some("2 min left"));
        assert_eq!(named(&moving, "Compression saved"), Some("3.0 MB"));
        assert_eq!(named(&moving, "Moved again"), Some("1 piece"));
        let route = "20 MB directly, 10 MB through your server";
        assert_eq!(named(&moving, "Route"), Some(route));

        transfer.trouble = Some(Trouble::ServerBusy);
        let waiting = facts(&transfer);
        let words = "The server is busy. Plop keeps trying.";
        assert_eq!(named(&waiting, "Stage"), Some(words));
    }

    #[test]
    fn what_is_over_tells_what_it_went_through() {
        let mut transfer = arrived(1, None, &["a.jpg"]);
        assert!(facts(&transfer).is_empty(), "from before this was kept");
        transfer.route = Some(TransferRoute::Direct);
        let over = facts(&transfer);
        assert_eq!(named(&over, "Route"), Some("Directly from iPhone"));
        assert_eq!(named(&over, "Moved again"), Some("Nothing"));
        assert_eq!((named(&over, "Stage"), named(&over, "Error")), (None, None));
        transfer.state = TransferState::Failed;
        transfer.reason = Some("digest_mismatch".into());
        assert_eq!(named(&facts(&transfer), "Error"), Some("digest_mismatch"));
    }
}
