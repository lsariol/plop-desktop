//! One end of a direct connection on this computer, for measuring and for trying it with a browser.
//! It talks to whoever started it in lines of JSON: the signals, both ways, and at last a report.
//!
//! peer send|receive <MiB> [seed]
//!
//! The seed gives both devices their keys, so two processes know each other. The chunks of 4 MiB
//! are filled with their own number. It stays at the loopback address, which Firefox doesn't use:
//! for that one ADDRESS names one of this computer's other addresses.

use std::io::{BufRead, Write, stdin, stdout};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use bytes::Bytes;
use plop_direct::{Addresses, Chunks, Config, Inbox, Signal, Signals, answer, offer};
use plop_protocol::{Attempt, Fixed, Identity, sha256};
use tokio::sync::mpsc;

const CHUNK: usize = 4 << 20;

type Fallible = Result<(), Box<dyn std::error::Error>>;

fn say(line: &impl serde::Serialize) {
    let line = serde_json::to_string(line).expect("always valid JSON");
    println!("{line}");
    let _ = stdout().flush();
}

fn pass_on(mut signals: Signals, inbox: Inbox, mut arriving: mpsc::UnboundedReceiver<Signal>) {
    tokio::spawn(async move {
        while let Some(signal) = signals.next().await {
            say(&signal);
        }
    });
    tokio::spawn(async move {
        while let Some(signal) = arriving.recv().await {
            inbox.put(signal);
        }
    });
}

fn device(seed: &str, end: &str) -> Result<Identity, plop_protocol::Error> {
    let secret = |use_: &str| sha256(format!("{seed} {end} {use_}").as_bytes()).0;
    Identity::from_secrets(&secret("signing"), &secret("encryption"), 1)
}

#[tokio::main]
async fn main() -> Fallible {
    let args: Vec<String> = std::env::args().collect();
    let sends = args.get(1).is_some_and(|word| word == "send");
    let size: usize = args.get(2).map_or(Ok(64), |size| size.parse())?;
    let seed = args.get(3).map_or("peer", String::as_str);
    let (sender, destination) = (device(seed, "sender")?, device(seed, "destination")?);
    let attempt = Attempt {
        account: Fixed([1; 16]),
        transfer: Fixed([2; 16]),
        session: Fixed([3; 16]),
        sender: sender.device_id(),
        destination: destination.device_id(),
    };
    let address = std::env::var("ADDRESS").map_or(Ok(Ipv4Addr::LOCALHOST), |a| a.parse())?;
    if address.is_unspecified() {
        return Err("ADDRESS: that means every address; name a single one".into());
    }
    let config = Config {
        addresses: Addresses::These(vec![address.into()]),
        open_within: Duration::from_secs(30),
        ..Config::default()
    };

    let (arrives, mut arriving) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in stdin().lock().lines().map_while(Result::ok) {
            match serde_json::from_str::<Signal>(&line) {
                Ok(signal) => _ = arrives.send(signal),
                Err(e) => eprintln!("not a signal: {e}"),
            }
        }
    });

    let begin = Instant::now();
    let chunks = u32::try_from((size << 20) / CHUNK)?;
    let opened;
    if sends {
        let (opening, signals) = offer(&config, attempt, &sender, destination.sign_pub(), chunks)?;
        pass_on(signals, opening.inbox(), arriving);
        let (mut outgoing, mut gots) = opening.opened().await?;
        opened = begin.elapsed();
        let confirmed = tokio::spawn(async move {
            for _ in 0..chunks {
                gots.next().await?;
            }
            Ok::<_, plop_direct::Error>(())
        });
        for chunk in 0..chunks {
            let sealed = Bytes::from(vec![chunk as u8; CHUNK]);
            let mut parts = outgoing.begin(chunk, sealed).await?;
            while parts.next_size().is_some() {
                parts.send_next().await?;
            }
        }
        confirmed.await??;
        outgoing.close().await;
    } else {
        let first = arriving.recv().await.ok_or("no offer came")?;
        let piece = move |chunk| (chunk < chunks).then_some(CHUNK as u64);
        let key = sender.sign_pub();
        let chunks = Chunks {
            have: vec![],
            piece_size: Box::new(piece),
        };
        // Each run is a transfer of its own, so no session comes twice.
        let first_use = |_: &_| true;
        let (opening, signals) = answer(
            &config,
            attempt,
            &destination,
            &key,
            &first,
            first_use,
            chunks,
        )?;
        pass_on(signals, opening.inbox(), arriving);
        let (mut incoming, stored) = opening.opened().await?;
        opened = begin.elapsed();
        while let Some(arrived) = incoming.next().await? {
            if let Some(chunk) = arrived.chunk {
                let right = chunk.sealed.iter().all(|byte| *byte == chunk.number as u8);
                if !right || chunk.sealed.len() != CHUNK {
                    return Err(format!("chunk {} is damaged", chunk.number).into());
                }
                stored.got(chunk.number).await?;
            }
        }
    }
    let took = begin.elapsed() - opened;
    say(&serde_json::json!({
        "opened_ms": opened.as_millis() as u64,
        "seconds": took.as_secs_f64(),
        "mb_per_second": (f64::from(chunks) * CHUNK as f64 / 1e6 / took.as_secs_f64()).round(),
    }));
    Ok(())
}
