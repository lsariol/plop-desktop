//! Where new sends go unless the person chooses.

mod common;

use common::{Desk, Phone, join_by_link};
use plop_core::{Command, Id, Sending, Snapshot};
use plop_fake::FakeServer;

fn own_default(s: &Snapshot) -> Option<Id> {
    s.devices
        .iter()
        .find(|d| d.this_device)?
        .default_destination
}

#[tokio::test(flavor = "multi_thread")]
async fn defaults_are_shared_between_devices_and_go_with_their_device() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    join_by_link(&mut one, &mut two).await;
    let phone = Phone::new(&server, &mut one).await.id;
    let (me, other) = (one.account().1, two.account().1);
    let is_trusted = |s: &Snapshot| s.devices.iter().any(|d| d.id == phone && d.trusted);
    two.until("trusting the phone", is_trusted).await;
    one.until("support", |s| s.sending.has_defaults).await;
    assert_eq!(
        one.snapshot().default_destination(),
        None,
        "two to choose from"
    );

    one.run(Command::SetAccountDefault { to: Some(other) })
        .await;
    assert_eq!(one.snapshot().default_destination(), Some(other));
    let known = |s: &Snapshot| s.sending.default_destination == Some(other);
    two.until("the account's default", known).await;
    assert_ne!(two.snapshot().default_destination(), Some(other), "itself");

    two.run(Command::SetDeviceDefault {
        device: me,
        to: Some(phone),
    })
    .await;
    one.until("its own default", |s| own_default(s) == Some(phone))
        .await;
    assert_eq!(one.snapshot().default_destination(), Some(phone));

    // They're still known without a connection.
    one.stop();
    drop(server);
    one.start();
    assert_eq!(one.snapshot().default_destination(), Some(phone));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_is_nobodys_default() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let me = desk.account().1;
    desk.until("support", |s| s.sending.has_defaults).await;
    let to = Some(phone.id);
    desk.run(Command::SetAccountDefault { to }).await;
    desk.run(Command::SetDeviceDefault { device: me, to }).await;
    // A new name leaves the default as it is.
    desk.run(Command::Rename {
        device: me,
        name: "Study".into(),
    })
    .await;
    assert_eq!(own_default(&desk.snapshot()), to);

    desk.run(Command::Revoke {
        device: phone.id,
        keep: vec![],
        remove: vec![],
        keep_received: false,
    })
    .await;
    desk.until("no defaults", |s| {
        s.sending.default_destination.is_none() && own_default(s).is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_default_must_be_another_trusted_device() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let stranger = Phone::stranger(&server, &mut desk).await;
    desk.until("support", |s| s.sending.has_defaults).await;
    let refused = [
        (phone.id, Some(phone.id)),
        (phone.id, Some(stranger.id)),
        (phone.id, Some(Id::random())),
    ];
    for (device, to) in refused {
        let set = Command::SetDeviceDefault { device, to };
        assert!(desk.engine().run(set).await.is_err());
    }
    assert_eq!(server.count("PATCH"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_server_has_no_defaults_and_wakes_nobody() {
    let server = FakeServer::start().await;
    server.be_older();
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let snapshot = desk
        .until("the account", |s| s.sending.most_bytes.is_some())
        .await;
    assert!(!snapshot.sending.has_defaults);
    assert!(snapshot.devices.iter().all(|d| !d.push));
    assert_eq!(
        snapshot.default_destination(),
        Some(phone.id),
        "the only one"
    );
    let set = Command::SetAccountDefault { to: Some(phone.id) };
    assert!(desk.engine().run(set).await.is_err());
    assert_eq!(server.count("PATCH"), 0);

    desk.run(Command::Leave).await;
    assert_eq!(desk.snapshot().sending, Sending::default());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_can_be_woken_says_so() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let push = |s: &Snapshot| s.devices.iter().any(|d| d.id == phone.id && d.push);
    assert!(!push(&desk.snapshot()));
    server.wake(&phone.account, &phone.id);
    desk.until("the bell", push).await;
}
