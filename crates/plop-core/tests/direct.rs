//! Direct connections between two devices.

mod common;

use common::{Desk, until};
use plop_core::Command;
use plop_fake::FakeServer;

#[tokio::test(flavor = "multi_thread")]
async fn the_server_hears_whether_direct_connections_are_wanted() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let (account, me) = desk.account();
    let says_so = |on: bool| server.capabilities(&account, &me)["direct"] == on;
    assert!(says_so(true));
    desk.run(Command::SetDirect { on: false }).await;
    until(|| says_so(false)).await;
    desk.stop();
    desk.start();
    desk.run(Command::SetDirect { on: true }).await;
    until(|| says_so(true)).await;

    // As an earlier version registered itself.
    desk.stop();
    server.change_capabilities(&account, &me, |c| c["direct"] = false.into());
    desk.start();
    until(|| says_so(true)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_direct_connections_hears_nothing_of_them() {
    let server = FakeServer::start().await;
    server.connect_devices(false);
    let mut desk = Desk::new();
    desk.register(&server).await;
    let asked = || server.count("GET server");
    // The second time the first one is done with.
    for on in [false, true] {
        let before = asked();
        desk.run(Command::SetDirect { on }).await;
        until(|| asked() > before).await;
    }
    let (account, me) = desk.account();
    assert_eq!(server.count("PUT devices/self/capabilities"), 0);
    assert_eq!(server.capabilities(&account, &me)["direct"], true);
}
