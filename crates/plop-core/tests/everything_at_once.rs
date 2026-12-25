//! Everything at once: whatever the person, the network and a crash do, and in whatever order, no
//! send is lost, none goes to two devices without saying so, and what's shown is what the server
//! has. `SEEDS=100..200` tries others.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{Desk, Phone, noise};
use plop_core::{Command, Id, Stage, Transfer, TransferState};
use plop_fake::{FakeServer, Verdict};
use plop_protocol::Outcome;

/// The same choices for the same seed.
struct Chance(u64);

impl Chance {
    fn of(&mut self, most: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % most
    }
}

/// Every transfer the server ever heard of.
fn on_server(server: &FakeServer) -> BTreeSet<Id> {
    let mut ids = BTreeSet::new();
    for line in server.log() {
        let id = line.split('/').nth(1).unwrap_or_default().to_owned();
        if line.contains(" transfers/")
            && let Ok(id) = serde_json::from_value::<Id>(id.into())
            && server.transfer(&id).is_some()
        {
            ids.insert(id);
        }
    }
    ids
}

fn state_on(server: &FakeServer, id: &Id) -> String {
    let transfer = server.transfer(id).expect("it's on the server");
    transfer["state"].as_str().unwrap().to_owned()
}

async fn round(seed: u64) {
    let mut chance = Chance(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let mut phones = vec![];
    for _ in 0..3 {
        phones.push(Phone::new(&server, &mut desk).await);
    }
    let files = [
        desk.file("a.bin", &noise(9 << 20, seed)),
        desk.file("b.txt", b"small"),
        desk.file("empty.txt", b""),
    ];
    let mut bad = Chance(seed.wrapping_mul(31) | 1);
    server.judge(move |request| {
        if !request.contains("transfers") {
            return Verdict::Pass;
        }
        match bad.of(40) {
            0 | 1 => Verdict::LoseAnswer,
            2 => Verdict::Cut,
            3 => Verdict::Refuse(503, "unavailable"),
            4 => Verdict::RefuseFor(429, "rate_limited", 0),
            5 | 6 => Verdict::AnswerLate(Duration::from_millis(30)),
            7 => Verdict::Delay(Duration::from_millis(30)),
            _ => Verdict::Pass,
        }
    });
    let mut sent = 0;
    for _ in 0..60 {
        let known = desk.snapshot().transfers;
        let some = match known.is_empty() {
            true => None,
            false => Some(known[chance.of(known.len() as u64) as usize].clone()),
        };
        let to = phones[chance.of(3) as usize].id;
        let what = chance.of(20);
        match (what, some) {
            (0..=3, _) if sent < 8 => {
                let some_files = match chance.of(4) {
                    0 => vec![],
                    1 => files.to_vec(),
                    n => vec![files[n as usize - 1].clone()],
                };
                desk.send(to, Some(&format!("message {sent}")), some_files)
                    .await;
                sent += 1;
            }
            (4..=6, Some(t)) => _ = desk.engine().run(Command::Pause { transfer: t.id }).await,
            (7..=9, Some(t)) => _ = desk.engine().run(Command::Resume { transfer: t.id }).await,
            (10..=13, Some(t)) => {
                let redirect = Command::Redirect { transfer: t.id, to };
                // Not everyone waits for the answer.
                let patience = Duration::from_millis(chance.of(200));
                let _ = tokio::time::timeout(patience, desk.engine().run(redirect)).await;
            }
            (14, Some(t)) => _ = desk.engine().run(Command::Cancel { transfer: t.id }).await,
            (15, _) => desk.restart().await,
            (16, _) => server.cut_events(),
            (17 | 18, Some(t)) => {
                let is_ready = server
                    .transfer(&t.id)
                    .is_some_and(|s| s["state"] == "ready");
                if let Some(phone) = phones.iter().find(|p| p.id == t.peer)
                    && is_ready
                {
                    // It may be taken back in between, as in life.
                    phone.sign_for(&t.id, Outcome::Delivered);
                }
            }
            _ => tokio::time::sleep(Duration::from_millis(chance.of(60))).await,
        }
    }
    server.stop_judging();
    desk.until_online().await;
    let is_paused = |t: &Transfer| t.stage == Some(Stage::Paused);
    let is_settled = |t: &Transfer| t.state != TransferState::Sending && t.redirect_to.is_none();
    loop {
        let what = format!("the end of seed {seed}");
        let now = desk.until(&what, |s| {
            s.transfers.iter().any(is_paused) || s.transfers.iter().all(is_settled)
        });
        let now = now.await.transfers;
        let Some(paused) = now.iter().find(|t| is_paused(t)) else {
            break;
        };
        let resume = Command::Resume {
            transfer: paused.id,
        };
        let is_there = desk.engine().run(resume).await.is_ok();
        // If it isn't there, another took its place just now, paused as well.
        let is_shown = |t: &Transfer| t.id == paused.id && (is_paused(t) || !is_there);
        desk.until(&what, |s| !s.transfers.iter().any(is_shown))
            .await;
    }
    // Whatever is still under way gets its time.
    let mut wrong = String::new();
    for _ in 0..2400 {
        wrong.clear();
        let shown = desk.snapshot().transfers;
        if shown.len() != sent {
            wrong += &format!("{} are shown of {sent}\n", shown.len());
        }
        for t in &shown {
            let there = server.transfer(&t.id).map(|_| state_on(&server, &t.id));
            let fits = match t.state {
                TransferState::Sent => there.as_deref() == Some("ready"),
                TransferState::Delivered => there.as_deref() == Some("delivered"),
                TransferState::Canceled => there.as_deref().is_none_or(|s| s == "canceled"),
                _ => false,
            };
            if !fits {
                wrong += &format!("{} is shown as {:?} and is {there:?}\n", t.id, t.state);
            }
        }
        for id in on_server(&server) {
            if shown.iter().any(|t| t.id == id) {
                continue;
            }
            let state = state_on(&server, &id);
            let to = &server.transfer(&id).unwrap()["destination_id"];
            let is_it = |device: Id| serde_json::json!(device) == *to;
            let is_told = shown
                .iter()
                .any(|t| is_it(t.peer) || t.also_received_by.iter().any(|d| is_it(d.id)));
            if state != "canceled" && !(state == "delivered" && is_told) {
                wrong += &format!("{id} is {state} and not shown\n");
            }
        }
        if wrong.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(wrong.is_empty(), "seed {seed}: {wrong}");
    // What's recorded is what's shown.
    let states = |desk: &Desk| -> Vec<_> {
        let all = desk.snapshot().transfers.into_iter();
        all.map(|t| (t.id, t.peer, t.state, t.done_bytes, t.also_received_by))
            .collect()
    };
    let before = states(&desk);
    desk.restart().await;
    assert_eq!(states(&desk), before, "seed {seed}");
    for (id, _, state, bytes, _) in before {
        let all = desk.snapshot().transfers;
        let total = all.iter().find(|t| t.id == id).unwrap().total_bytes;
        let is_whole = matches!(state, TransferState::Sent | TransferState::Delivered);
        assert!(
            !is_whole || bytes == total,
            "seed {seed}: {bytes} of {total}, {state:?}"
        );
    }
    // Its folder is waited for, which would hold up the tasks that are to let go of it.
    let gone = tokio::task::spawn_blocking(move || drop(desk));
    gone.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_lost_or_sent_twice_whatever_happens() {
    let seeds = std::env::var("SEEDS").unwrap_or("1..13".into());
    let (from, to) = seeds.split_once("..").unwrap();
    let mut failed = vec![];
    for seed in from.parse::<u64>().unwrap()..to.parse().unwrap() {
        if let Err(error) = tokio::spawn(round(seed)).await {
            let why = error.into_panic();
            let why = why.downcast_ref::<String>().cloned().unwrap_or_default();
            failed.push(why.chars().take(600).collect::<String>());
        }
    }
    assert!(
        failed.is_empty(),
        "{} failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
