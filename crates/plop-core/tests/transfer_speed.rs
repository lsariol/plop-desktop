//! How fast large transfers go on this PC, through a server or directly, how much memory that takes,
//! and how long the engine takes to answer meanwhile. It means something only on a release build:
//! `cargo test --release -p plop-core --test transfer_speed -- --ignored --nocapture`
//!
//! It needs three times as much free disk space as a transfer has, 5 GB unless `PLOP_TEST_GB` says
//! otherwise. The server and the receiver are processes of their own, so each one's memory is its
//! own. `PLOP_TEST_DIRECT=off` allows no direct connections. `PLOP_TEST_SERVER` uses another server
//! on this PC, with the invite in `PLOP_TEST_INVITE`.

mod common;

use std::io::{BufRead, BufReader, Lines, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, Stdio};
use std::time::{Duration, Instant};

use common::{Desk, TempFolder, noise};
use plop_core::{Command, Engine, Id, Query, Snapshot, TransferState};
use plop_fake::{FakeServer, INVITE, Policy};

const ROLE: &str = "PLOP_TEST_ROLE";
const FOLDER: &str = "PLOP_TEST_FOLDER";
const MIB: usize = 1 << 20;

/// Longest and usual waits for an answer of the engine.
#[derive(Default)]
struct Waits(Vec<Duration>);

impl Waits {
    fn describe(&mut self) -> String {
        self.0.sort();
        let at = |part: usize| {
            self.0
                .get((self.0.len() * part / 100).min(self.0.len() - 1))
        };
        let ms = |wait: Option<&Duration>| wait.map_or(0.0, |w| w.as_secs_f64() * 1e3);
        format!(
            "half within {:.1} ms, 99% within {:.1} ms, longest {:.1} ms",
            ms(at(50)),
            ms(at(99)),
            ms(at(100))
        )
    }
}

/// Waits until a transfer is in a state, and asks the engine for things all the while.
async fn watch(engine: &Engine, id: Id, state: TransferState) -> (Duration, String) {
    let started = Instant::now();
    let is_there = |s: &Snapshot| s.transfers.iter().any(|t| t.id == id && t.state == state);
    let (mut snapshots, mut pages) = (Waits::default(), Waits::default());
    let waiting = async {
        let mut events = engine.events();
        while !is_there(&engine.snapshot()) {
            events.next().await.expect("Plop is running");
        }
    };
    let asking = async {
        loop {
            let asked = Instant::now();
            engine.snapshot();
            snapshots.0.push(asked.elapsed());
            let asked = Instant::now();
            engine.library(Query::default(), None, 50).await.unwrap();
            pages.0.push(asked.elapsed());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        () = waiting => {}
        () = asking => {}
    }
    let took = started.elapsed();
    let words = format!(
        "a snapshot: {}; a library page: {}",
        snapshots.describe(),
        pages.describe()
    );
    (took, words)
}

/// Another process with a part to play.
struct Helper {
    child: Child,
    to: ChildStdin,
    from: Lines<BufReader<ChildStdout>>,
}

impl Helper {
    fn start(role: &str, folder: &Path) -> Self {
        let mut child = Process::new(std::env::current_exe().unwrap())
            .args(["--exact", "helper", "--nocapture", "--ignored"])
            .env(ROLE, role)
            .env(FOLDER, folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            to: child.stdin.take().unwrap(),
            from: BufReader::new(child.stdout.take().unwrap()).lines(),
            child,
        }
    }

    fn tell(&mut self, line: &str) {
        writeln!(self.to, "{line}").unwrap();
    }

    /// The next answer. Everything else a test prints is passed over.
    fn hear(&mut self) -> String {
        loop {
            let line = self.from.next().expect("the helper is running").unwrap();
            if let Some((_, answer)) = line.split_once("> ") {
                return answer.to_owned();
            }
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Not a test of its own: the measurement runs it as the server and as the receiver.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a part of the measurement"]
async fn helper() {
    let (Ok(role), Ok(folder)) = (std::env::var(ROLE), std::env::var(FOLDER)) else {
        return;
    };
    let folder = PathBuf::from(folder);
    let mut told = BufReader::new(std::io::stdin()).lines();
    if role == "server" {
        let server = FakeServer::start().await;
        server.set_policy(Policy {
            max_transfer_bytes: 1 << 40,
            pending_bytes: 1 << 40,
            ..Policy::vault()
        });
        server.keep_chunks_in(folder);
        println!("> {}", server.url);
        // Until the measurement is over.
        tokio::task::spawn_blocking(move || told.next())
            .await
            .unwrap();
        return;
    }
    let mut desk = Desk::with(|options| options.receive_folder = folder);
    while let Some(Ok(line)) = told.next() {
        let (word, rest) = line.split_once(' ').unwrap_or((&line, ""));
        match word {
            "join" => {
                let device_name = "Receiver".into();
                let link = rest.into();
                desk.run(Command::JoinLink { link, device_name }).await;
                desk.until_online().await;
                println!("> {}", desk.account().1);
            }
            "stop" => {
                desk.stop();
                println!("> stopped");
            }
            "start" => {
                desk.start();
                let id = serde_json::from_value(rest.into()).unwrap();
                let state = TransferState::Delivered;
                let (took, waits) = watch(desk.engine(), id, state).await;
                println!("> {} {waits}", took.as_secs_f64());
            }
            "receive" => {
                let known = desk.snapshot().transfers.len();
                let offered = desk.until("the offer", |s| s.transfers.len() > known).await;
                let id = offered.transfers[0].id;
                let state = TransferState::Delivered;
                let (_, waits) = watch(desk.engine(), id, state).await;
                println!("> {waits}");
            }
            "wipe" => {
                std::fs::remove_dir_all(desk.received()).unwrap();
                println!("> wiped");
            }
            _ => panic!("{line}?"),
        }
    }
}

/// The most private memory a process ever had, in MB, and what it has now.
fn memory(process: u32) -> String {
    let ask = format!(
        "$p = Get-Process -Id {process}; [int]($p.PeakPagedMemorySize64 / 1MB); [int]($p.PrivateMemorySize64 / 1MB)"
    );
    let answer = Process::new("powershell")
        .args(["-NoProfile", "-Command", &ask])
        .output()
        .unwrap();
    let answer = String::from_utf8(answer.stdout).unwrap();
    let mut numbers = answer.split_whitespace();
    let mut next = || numbers.next().unwrap_or("?").to_owned();
    format!("{} MB at most, {} MB now", next(), next())
}

/// Random bytes, or lines as a log has them.
fn write(path: &Path, bytes: u64, is_random: bool) {
    let mut file = std::fs::File::create(path).unwrap();
    let mut left = bytes;
    let mut number = 0;
    while left > 0 {
        number += 1;
        let mut part = match is_random {
            true => noise(8 * MIB, number),
            false => log(number),
        };
        part.truncate(left.min(part.len() as u64) as usize);
        file.write_all(&part).unwrap();
        left -= part.len() as u64;
    }
    file.sync_all().unwrap();
}

fn log(seed: u64) -> Vec<u8> {
    let numbers = noise(MIB, seed);
    let lines = numbers.as_chunks::<8>().0.iter().enumerate().map(|(at, n)| {
        format!(
            "2026-12-24T10:{:02}:{:02}Z INFO request handled path=/api/items/{} status=200 bytes={}\n",
            at / 60 % 60,
            at % 60,
            u16::from_be_bytes([n[0], n[1]]),
            u16::from_be_bytes([n[2], n[3]])
        )
    });
    lines.collect::<String>().into_bytes()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "moves many gigabytes"]
async fn large_transfers_are_fast_small_in_memory_and_out_of_the_way() {
    let gigabytes = std::env::var("PLOP_TEST_GB").map_or(5.0, |n| n.parse::<f64>().unwrap());
    let bytes = (gigabytes * 1e9) as u64;
    let folder = TempFolder::new();
    let (kept, received) = (folder.0.join("server"), folder.0.join("received"));
    std::fs::create_dir_all(&kept).unwrap();
    let mut server = None;
    let url = match std::env::var("PLOP_TEST_SERVER") {
        Ok(url) => url,
        Err(_) => server.insert(Helper::start("server", &kept)).hear(),
    };
    let invite = std::env::var("PLOP_TEST_INVITE").unwrap_or(INVITE.into());
    let mut desk = Desk::new();
    desk.run(Command::Register {
        server: url,
        invite: invite.as_str().into(),
        username: "someone".into(),
        password: "a long password".into(),
        device_name: "Sender".into(),
    })
    .await;
    desk.until_online().await;
    let mut receiver = Helper::start("receiver", &received);
    desk.run(Command::Invite).await;
    let invite = desk.until("a code", |s| s.invite.is_some()).await.invite;
    receiver.tell(&format!("join {}", invite.unwrap().link.0));
    let to: Id = serde_json::from_value(receiver.hear().into()).unwrap();
    let is_trusted = |s: &Snapshot| s.devices.iter().any(|d| d.id == to && d.trusted);
    desk.until("trusting it", is_trusted).await;
    let on = std::env::var("PLOP_TEST_DIRECT").is_err();
    desk.run(Command::SetDirect { on }).await;

    let mb = |took: f64| bytes as f64 / 1e6 / took;
    for (what, is_random) in [("random", true), ("compressible", false)] {
        println!("\n{gigabytes} GB of {what} data");
        let file = folder.0.join(format!("{what}.bin"));
        write(&file, bytes, is_random);

        receiver.tell("stop");
        receiver.hear();
        let started = Instant::now();
        let id = desk.send(to, None, vec![file.clone()]).await;
        let (_, waits) = watch(desk.engine(), id, TransferState::Sent).await;
        let took = started.elapsed().as_secs_f64();
        println!("  sending alone: {took:.1} s, {:.0} MB/s", mb(took));
        println!("    {waits}");

        receiver.tell(&format!("start {id}"));
        let answer = receiver.hear();
        let (took, waits) = answer.split_once(' ').unwrap();
        let took: f64 = took.parse().unwrap();
        println!("  receiving alone: {took:.1} s, {:.0} MB/s", mb(took));
        println!("    {waits}");
        watch(desk.engine(), id, TransferState::Delivered).await;
        receiver.tell("wipe");
        receiver.hear();

        receiver.tell("receive");
        let started = Instant::now();
        let id = desk.send(to, None, vec![file.clone()]).await;
        let (_, waits) = watch(desk.engine(), id, TransferState::Delivered).await;
        let took = started.elapsed().as_secs_f64();
        println!("  both at once: {took:.1} s, {:.0} MB/s", mb(took));
        let sent = desk.until_transfer(&id, "it", |_| true).await;
        println!("    by {:?}", sent.route.unwrap());
        println!("    sender: {waits}");
        println!("    receiver: {}", receiver.hear());
        println!(
            "  the sender's private memory: {}",
            memory(std::process::id())
        );
        println!("  the receiver's: {}", memory(receiver.child.id()));
        receiver.tell("wipe");
        receiver.hear();
        std::fs::remove_file(&file).unwrap();
    }
    drop((receiver, server));
}
