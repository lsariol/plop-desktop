//! Two PCs that send to each other over a network that breaks at random, while the person does all
//! kinds of things: whatever arrives is whole, and nothing is lost or arrives twice. `SEEDS=100..200`
//! tries others.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::road::Road;
use common::{Desk, join_by_link, noise, until};
use plop_core::{Command, Id, Reply, TransferRoute, TransferState};
use plop_fake::{FakeServer, Policy, Verdict};

const MIB: usize = 1 << 20;

struct Chance(u64);

impl Chance {
    fn of(&mut self, most: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % most
    }
}

async fn round(seed: u64) {
    let mut chance = Chance(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let server = FakeServer::start().await;
    // Every other time, what's larger than this can only go directly.
    let has_little_room = seed.is_multiple_of(2);
    if has_little_room {
        server.set_policy(Policy {
            pending_bytes: 10 * MIB as u64,
            ..Policy::queue()
        });
    }
    let road = Road::of(&server);
    let mut desks = [Desk::new(), Desk::new()];
    let [one, two] = &mut desks;
    one.register(&server).await;
    join_by_link(one, two).await;
    let mut bad = Chance(seed.wrapping_mul(31) | 1);
    server.judge(move |request| {
        if !request.contains("transfers/") {
            return Verdict::Pass;
        }
        match bad.of(40) {
            0 => Verdict::LoseAnswer,
            1 => Verdict::Cut,
            2 => Verdict::Refuse(503, "unavailable"),
            3 => Verdict::RefuseFor(429, "rate_limited", 0),
            4 if request.starts_with("PUT") => Verdict::Refuse(429, "quota_full"),
            5..=20 if request.starts_with("PUT") => Verdict::Delay(Duration::from_millis(300)),
            _ => Verdict::Pass,
        }
    });
    let mut sent: BTreeMap<String, (Id, usize, Vec<u8>)> = BTreeMap::new();
    for step in 0..70 {
        let from = chance.of(2) as usize;
        let known = desks[from].snapshot().transfers;
        let some = match known.len() as u64 {
            0 => None,
            count => Some(known[chance.of(count) as usize].id),
        };
        let desk = &mut desks[from];
        let run = async |command| _ = desk.engine().run(command).await;
        match (chance.of(24), some) {
            (0..=5, _) if sent.len() < 5 => {
                let size = [20 * MIB, 33 * MIB, 9 * MIB + 7, 3 * MIB][chance.of(4) as usize];
                let content = noise(size, seed * 100 + step);
                let name = format!("{step}.bin");
                let file = desk.file(&name, &content);
                let to = desks[1 - from].account().1;
                let send = Command::Send {
                    to,
                    text: None,
                    tags: vec![],
                    files: vec![file],
                };
                match desks[from].engine().run(send).await {
                    Ok(Reply::Sending(id)) => _ = sent.insert(id.to_string(), (id, from, content)),
                    refused => assert!(has_little_room, "seed {seed}: {refused:?}"),
                }
            }
            (6, Some(transfer)) => run(Command::Pause { transfer }).await,
            (7 | 8, Some(transfer)) => run(Command::Resume { transfer }).await,
            (9, Some(transfer)) if chance.of(4) == 0 => run(Command::Cancel { transfer }).await,
            (10, Some(transfer)) if chance.of(4) == 0 => run(Command::Decline { transfer }).await,
            (11, _) if chance.of(2) == 0 => {
                desk.stop();
                desk.start();
            }
            (12, _) => server.cut_events(),
            (13, _) => run(Command::SetDirect { on: false }).await,
            (14, _) => run(Command::SetDirect { on: true }).await,
            (15, _) => road.cut(),
            (16 | 17, _) => road.mend(),
            (18, _) => road.set_speed(3 * MIB as u64),
            (19, _) => road.set_speed(0),
            _ => tokio::time::sleep(Duration::from_millis(chance.of(400))).await,
        }
    }
    server.stop_judging();
    road.mend();
    road.set_speed(0);
    for desk in &mut desks {
        desk.until_online().await;
        desk.run(Command::SetDirect { on: true }).await;
        for transfer in desk.snapshot().transfers {
            let resume = Command::Resume {
                transfer: transfer.id,
            };
            let _ = desk.engine().run(resume).await;
        }
    }
    for (id, from, content) in sent.values() {
        let what = format!("the end of seed {seed}");
        let is_over = |t: &plop_core::Transfer| t.finished_at.is_some();
        let ended = desks[*from].until_transfer(id, &what, is_over).await;
        if has_little_room && ended.reason.as_deref() == Some("direct_off") {
            continue;
        }
        let states = [
            TransferState::Delivered,
            TransferState::Canceled,
            TransferState::Declined,
        ];
        assert!(states.contains(&ended.state), "seed {seed}: {ended:?}");
        if ended.state != TransferState::Delivered {
            continue;
        }
        let whole = |t: &plop_core::Transfer| t.state == TransferState::Delivered;
        let got = desks[1 - from].until_transfer(id, "it", whole).await;
        let path = got.files[0].path.as_ref().unwrap();
        assert!(std::fs::read(path).unwrap() == *content, "seed {seed}");
        for transfer in [&ended, &got] {
            assert_eq!(transfer.done_bytes, transfer.total_bytes, "seed {seed}");
            if let Some(TransferRoute::Both {
                direct_bytes,
                server_bytes,
            }) = transfer.route
            {
                let both = direct_bytes + server_bytes;
                assert!(both <= transfer.total_bytes, "seed {seed}: {both} counted");
            }
        }
    }
    until(|| desks.iter().all(Desk::has_no_leftovers)).await;
    for desk in &desks {
        // Each arrived once.
        let shown = desk.snapshot().transfers;
        let count = shown.iter().filter(|t| t.state == TransferState::Delivered);
        let on_server = sent.values().filter(|(id, ..)| {
            let state = server.transfer(id).map(|t| t["state"].clone());
            state.is_some_and(|state| state == "delivered")
        });
        assert_eq!(count.count(), on_server.count(), "seed {seed}");
    }

    // After all that they still connect.
    server.judge(|request| match request.starts_with("PUT") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    let file = desks[0].file("last.bin", &noise(20 * MIB, seed));
    let to = desks[1].account().1;
    let id = desks[0].send(to, None, vec![file]).await;
    let last = desks[0].until_state(&id, TransferState::Delivered).await;
    assert_eq!(last.route, Some(TransferRoute::Direct), "seed {seed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn whatever_breaks_everything_arrives_whole_and_once() {
    let seeds = std::env::var("SEEDS").unwrap_or("1..3".into());
    let (from, to) = seeds.split_once("..").unwrap();
    let mut failed = vec![];
    for seed in from.parse::<u64>().unwrap()..to.parse().unwrap() {
        if let Err(error) = tokio::spawn(round(seed)).await {
            let why = error.into_panic();
            let why = why.downcast_ref::<String>().cloned().unwrap_or_default();
            failed.push(format!("seed {seed}: {}", &why[..why.len().min(3000)]));
        }
    }
    let count = failed.len();
    assert!(failed.is_empty(), "{count} failed:\n{}", failed.join("\n"));
}
