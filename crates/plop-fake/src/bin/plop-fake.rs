//! Runs the fake server on this PC, for trying the engine out.

use plop_fake::{FakeServer, INVITE};

#[tokio::main]
async fn main() {
    let port = std::env::args().nth(1);
    let port = port.map_or(Ok(8787), |p| p.parse());
    let Ok(port) = port else {
        eprintln!("Usage: plop-fake [port]");
        std::process::exit(2);
    };
    let server = FakeServer::start_on(port).await;
    eprintln!(
        "The fake server is at {}. The invite code is \"{INVITE}\".",
        server.url
    );
    eprintln!("It forgets everything when it stops. Press Ctrl+C to stop it.");
    server.wait().await;
}
