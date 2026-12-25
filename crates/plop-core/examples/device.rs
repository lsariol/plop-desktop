//! A device that runs the engine and is told what to do in lines of JSON, for tests with browsers:
//! `{"run": Command}` answers `{"reply": Reply}` or `{"problem": Problem}`, and `"snapshot"` the snapshot.
//! Its data goes to the folder it's given, and its secrets are gone with it.

use std::path::PathBuf;
use std::sync::Arc;

use plop_core::{Command, Engine, MemorySecrets, Options};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Order {
    Run(Command),
    Snapshot,
}

#[tokio::main]
async fn main() {
    let folder = PathBuf::from(std::env::args().nth(1).expect("a folder"));
    let secrets = Arc::new(MemorySecrets::default());
    let version = env!("CARGO_PKG_VERSION");
    let options = Options::new(
        folder.join("data"),
        folder.join("received"),
        secrets,
        version,
    );
    let engine = Engine::start(options).expect("the engine starts");
    let (orders, mut next) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if orders.send(line).is_err() {
                return;
            }
        }
    });
    while let Some(line) = next.recv().await {
        let answer = match serde_json::from_str(&line).expect("an order") {
            Order::Snapshot => json!({ "snapshot": engine.snapshot() }),
            Order::Run(command) => match engine.run(command).await {
                Ok(reply) => json!({ "reply": reply }),
                Err(problem) => json!({ "problem": problem }),
            },
        };
        println!("{answer}");
    }
}
