//! Direct connections between two devices.

mod common;

use std::time::{Duration, Instant};

use common::road::Road;
use common::{Desk, Phone, join_by_link, noise, until};
use plop_core::{
    Command, Event, Id, Snapshot, Stage, Transfer, TransferRoute, TransferState, Trouble,
};
use plop_fake::{FakeServer, Policy, Verdict};
use serde_json::json;
use tokio::sync::{Semaphore, SemaphorePermit};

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

const MIB: usize = 1 << 20;
/// Longer than any test takes.
const FOREVER: Verdict = Verdict::Delay(Duration::from_secs(3600));

/// Two PCs of one account, whose direct connections go over a road of their own.
struct Pair {
    server: FakeServer,
    road: Road,
    one: Desk,
    two: Desk,
    /// The second one.
    to: Id,
    _place: SemaphorePermit<'static>,
}

impl Pair {
    async fn new() -> Self {
        // They move a lot, so only a few at once.
        static FEW: Semaphore = Semaphore::const_new(4);
        let place = FEW.acquire().await.unwrap();
        let server = FakeServer::start().await;
        let road = Road::of(&server);
        let (mut one, mut two) = (Desk::new(), Desk::new());
        one.register(&server).await;
        join_by_link(&mut one, &mut two).await;
        let pair = Self {
            _place: place,
            to: two.account().1,
            server,
            road,
            one,
            two,
        };
        pair.know_each_other().await;
        pair
    }

    async fn know_each_other(&self) {
        let sees = |desk: &Desk| {
            let known = desk.snapshot().devices;
            known.iter().filter(|d| d.online && d.trusted).count() >= 2
        };
        until(|| sees(&self.one) && sees(&self.two)).await;
    }

    /// Lets so many chunks through to the server. The others stay on their way, and are refused once
    /// some went directly.
    fn hold_uploads(&self, most: usize) {
        let mut passed = 0;
        let road = self.road.clone();
        self.server.judge(move |request| {
            if !is_upload(request) {
                return Verdict::Pass;
            }
            passed += 1;
            match passed <= most {
                true => Verdict::Pass,
                false if road.moved() < 10 * MIB as u64 => FOREVER,
                false => Verdict::Refuse(503, "unavailable"),
            }
        });
    }

    async fn send(&self, name: &str, content: &[u8]) -> Id {
        let file = self.one.file(name, content);
        self.one.send(self.to, None, vec![file]).await
    }

    /// Sends something that can only go directly, and waits until some of it arrived.
    async fn halfway(&mut self, content: &[u8]) -> Id {
        self.server.judge(|request| match is_upload(request) {
            true => Verdict::Refuse(503, "unavailable"),
            false => Verdict::Pass,
        });
        // It isn't over before anything happens, however long that takes.
        self.road.slow_after(10 * MIB as u64);
        let id = self.send("a.bin", content).await;
        let some = |t: &Transfer| t.done_bytes >= 2 * PIECE;
        self.one.until_transfer(&id, "some of it", some).await;
        self.two.until_transfer(&id, "some of it", some).await;
        id
    }

    /// Leaves room on the server for 10 MiB, so that anything larger can only go directly.
    async fn keep_little(&self, policy: Policy) {
        let pending_bytes = 10 * MIB as u64;
        self.server.set_policy(Policy {
            pending_bytes,
            ..policy
        });
        let me = self.one.account().1;
        self.server.tell(&me, json!({"type": "account"}));
        let knows = |desk: &Desk| {
            let sending = desk.snapshot().sending;
            let waits_for = policy.hold_seconds.map(i64::cast_unsigned);
            (sending.most_bytes, sending.waits_for) == (Some(pending_bytes), waits_for)
        };
        until(|| knows(&self.one)).await;
    }

    async fn until_the_other_is(&mut self, online: bool) {
        let to = self.to;
        let is_so = |s: &Snapshot| s.devices.iter().any(|d| d.id == to && d.online == online);
        self.one.until("the other device", is_so).await;
    }

    /// The only transfer there is, however often it started over, once it waits for a connection.
    async fn until_it_waits(&mut self) -> Transfer {
        let waits = |s: &Snapshot| s.transfers[0].trouble == Some(Trouble::NoDirect);
        self.one.until("waiting for a connection", waits).await;
        self.one.snapshot().transfers.remove(0)
    }

    /// Lets everything through again, and checks that it arrives whole.
    async fn arrives(&mut self, id: &Id, content: &[u8]) -> (Transfer, Transfer) {
        self.server.stop_judging();
        self.road.set_speed(0);
        let got = self.two.until_state(id, TransferState::Delivered).await;
        let sent = self.one.until_state(id, TransferState::Delivered).await;
        assert!(content_of(&got) == content);
        for transfer in [&sent, &got] {
            let (direct, server) = by_route(transfer);
            assert_eq!(direct + server, content.len() as u64, "each piece once");
        }
        (sent, got)
    }
}

const PIECE: u64 = 4 << 20;

/// How many chunks were sent to the server, whether or not it took them.
fn uploads(server: &FakeServer) -> usize {
    server.log().iter().filter(|r| is_upload(r)).count()
}

fn is_upload(request: &str) -> bool {
    request.starts_with("PUT") && request.contains("/chunks/")
}

/// The bytes that went directly, and through the server.
fn by_route(transfer: &Transfer) -> (u64, u64) {
    match transfer.route.as_ref().unwrap() {
        TransferRoute::Direct => (transfer.total_bytes, 0),
        TransferRoute::Server => (0, transfer.total_bytes),
        TransferRoute::Both {
            direct_bytes,
            server_bytes,
        } => (*direct_bytes, *server_bytes),
    }
}

fn content_of(received: &Transfer) -> Vec<u8> {
    std::fs::read(received.files[0].path.as_ref().unwrap()).unwrap()
}

/// How many connections were offered.
fn offers(server: &FakeServer) -> usize {
    let signals = server.signals();
    signals.iter().filter(|s| s["kind"] == "offer").count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_begins_through_the_server_and_goes_on_directly() {
    let mut pair = Pair::new().await;
    pair.hold_uploads(2);
    let content = noise(48 * MIB, 1);
    let id = pair.send("a.bin", &content).await;
    // The server holds the others back for good, so the rest went directly.
    let sent = pair.one.until_state(&id, TransferState::Delivered).await;
    let got = pair.two.until_state(&id, TransferState::Delivered).await;
    assert!(content_of(&got) == content);
    let both = TransferRoute::Both {
        direct_bytes: 40 * MIB as u64,
        server_bytes: 8 * MIB as u64,
    };
    assert_eq!((sent.route, got.route), (Some(both), Some(both)));
    assert_eq!(pair.server.transfer(&id).unwrap()["direct"], true);
    assert!(pair.two.has_no_leftovers());

    // Nothing moves, so nothing is asked or offered, and there's no connection.
    let done = |server: &FakeServer| (server.log().len(), server.signals().len());
    let before = done(&pair.server);
    pair.road.until_still().await;
    assert_eq!(done(&pair.server), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_small_transfer_asks_for_no_connection() {
    let mut pair = Pair::new().await;
    let id = pair.send("a.bin", &noise(8 * MIB, 1)).await;
    let sent = pair.one.until_state(&id, TransferState::Delivered).await;
    assert_eq!(sent.route, Some(TransferRoute::Server));
    let message = pair.one.send(pair.two.account().1, Some("hi"), vec![]);
    let message = message.await;
    let delivered = TransferState::Delivered;
    pair.one.until_state(&message, delivered).await;
    assert!(pair.server.signals().is_empty());
    assert_eq!(pair.server.transfer(&id).unwrap()["direct"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_server_has_no_room_for_goes_directly() {
    let mut pair = Pair::new().await;
    // Not for now, and never.
    for pending_bytes in [30 * MIB as u64, 10 * MIB as u64] {
        pair.server.set_policy(Policy {
            pending_bytes,
            ..Policy::queue()
        });
        let file = pair.one.file("waits.bin", &noise(8 * MIB, 9));
        let away = Phone::new(&pair.server, &mut pair.one).await.id;
        let waits = pair.one.send(away, None, vec![file]).await;
        pair.one.until_state(&waits, TransferState::Sent).await;
        let content = noise(25 * MIB, pending_bytes);
        let id = pair.send("a.bin", &content).await;
        let (sent, _) = pair.arrives(&id, &content).await;
        assert_eq!(sent.route, Some(TransferRoute::Direct));
        pair.one.run(Command::Cancel { transfer: waits }).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn when_the_road_breaks_the_rest_goes_through_the_server() {
    let mut pair = Pair::new().await;
    let content = noise(40 * MIB, 2);
    let id = pair.halfway(&content).await;
    pair.road.cut();
    let (sent, got) = pair.arrives(&id, &content).await;
    for transfer in [sent, got] {
        let (direct, server) = by_route(&transfer);
        assert!(direct >= 2 * PIECE && server > 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_that_broke_is_made_again_also_for_the_last_pieces() {
    for pieces in [10, 4] {
        let mut pair = Pair::new().await;
        let content = noise(pieces * PIECE as usize, 3);
        let id = pair.halfway(&content).await;
        // The server still takes nothing.
        pair.road.cut();
        let before = offers(&pair.server);
        until(|| offers(&pair.server) > before).await;
        pair.road.mend();
        pair.road.set_speed(0);
        let sent = pair.one.until_state(&id, TransferState::Delivered).await;
        assert_eq!(sent.route, Some(TransferRoute::Direct));
        pair.arrives(&id, &content).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_road_slower_than_the_server_is_left() {
    let mut pair = Pair::new().await;
    pair.road.set_speed(500_000);
    // It's several times as fast, but there's enough to compare the two on any computer.
    pair.server.judge(|request| match is_upload(request) {
        true => Verdict::Delay(Duration::from_secs(4)),
        false => Verdict::Pass,
    });
    let content = noise(16 * MIB, 4).repeat(50);
    let id = pair.send("a.bin", &content).await;
    let is_both = |t: &Transfer| matches!(t.route, Some(TransferRoute::Both { .. }));
    pair.one.until_transfer(&id, "both ways", is_both).await;
    pair.road.until_still().await;
    let before = pair.one.snapshot().transfers[0].done_bytes;
    let goes_on = |t: &Transfer| t.state == TransferState::Sending && t.done_bytes > before;
    pair.one.until_transfer(&id, "the rest", goes_on).await;
    pair.one.run(Command::Cancel { transfer: id }).await;

    // It isn't used again, unless the server takes nothing.
    pair.server.stop_judging();
    let content = noise(16 * MIB, 5);
    let before = offers(&pair.server);
    let id = pair.send("b.bin", &content).await;
    let sent = pair.one.until_state(&id, TransferState::Delivered).await;
    assert_eq!(sent.route, Some(TransferRoute::Server));
    assert_eq!(offers(&pair.server), before);
    pair.server.judge(|request| match is_upload(request) {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    pair.road.set_speed(0);
    let id = pair.send("c.bin", &content).await;
    let sent = pair.one.until_state(&id, TransferState::Delivered).await;
    assert_eq!(sent.route, Some(TransferRoute::Direct));
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_never_goes_back() {
    let mut pair = Pair::new().await;
    let content = noise(48 * MIB, 5);
    let (sending, receiving) = (pair.one.engine().events(), pair.two.engine().events());
    let id = pair.halfway(&content).await;
    pair.road.cut();
    pair.arrives(&id, &content).await;
    for (whose, mut events) in [("the sender's", sending), ("the receiver's", receiving)] {
        let mut most = 0;
        while most < content.len() as u64 {
            let Some(Event::Progress(now)) = events.next().await else {
                continue;
            };
            if now.transfer == id {
                assert!(now.done_bytes >= most, "{whose} fell to {}", now.done_bytes);
                most = now.done_bytes;
            }
        }
    }
}

/// Does something halfway through a direct connection, after which it has to be closed.
async fn close_by(act: impl AsyncFnOnce(&mut Pair, Id)) -> (Pair, Id, Vec<u8>) {
    let mut pair = Pair::new().await;
    let content = noise(40 * MIB, 6);
    let id = pair.halfway(&content).await;
    act(&mut pair, id).await;
    pair.road.until_still().await;
    (pair, id, content)
}

/// The same, and then it goes on with what already went directly.
async fn pause_by(act: impl AsyncFnOnce(&mut Pair, Id), undo: impl AsyncFnOnce(&mut Pair, Id)) {
    let (mut pair, id, content) = close_by(act).await;
    undo(&mut pair, id).await;
    let (sent, got) = pair.arrives(&id, &content).await;
    for transfer in [sent, got] {
        assert!(by_route(&transfer).0 >= 2 * PIECE);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_on_either_side_closes_it_and_resuming_goes_on() {
    let pause = |transfer| Command::Pause { transfer };
    let resume = |transfer| Command::Resume { transfer };
    tokio::join!(
        pause_by(
            async |pair, id| _ = pair.one.run(pause(id)).await,
            async |pair, id| _ = pair.one.run(resume(id)).await,
        ),
        pause_by(
            async |pair, id| _ = pair.two.run(pause(id)).await,
            async |pair, id| _ = pair.two.run(resume(id)).await,
        ),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_ends_a_transfer_closes_its_connection() {
    close_by(async |pair, transfer| {
        pair.one.run(Command::Cancel { transfer }).await;
        let canceled = TransferState::Canceled;
        pair.two.until_state(&transfer, canceled).await;
    })
    .await;
    close_by(async |pair, transfer| {
        pair.two.run(Command::Decline { transfer }).await;
        let declined = TransferState::Declined;
        pair.one.until_state(&transfer, declined).await;
    })
    .await;
    close_by(async |pair, transfer| {
        let to = Phone::new(&pair.server, &mut pair.one).await.id;
        pair.one.run(Command::Redirect { transfer, to }).await;
        let canceled = TransferState::Canceled;
        pair.two.until_state(&transfer, canceled).await;
        pair.server.stop_judging();
        let is_there = |s: &Snapshot| s.transfers[0].state == TransferState::Sent;
        pair.one.until("the other one", is_there).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_out_or_removing_a_device_closes_it() {
    let removes = |device| Command::Revoke {
        device,
        keep: vec![],
        remove: vec![],
        keep_received: true,
    };
    close_by(async |pair, _| _ = pair.one.run(Command::SignOut).await).await;
    close_by(async |pair, _| _ = pair.two.run(Command::SignOut).await).await;
    close_by(async |pair, _| {
        let sender = pair.one.account().1;
        pair.two.run(removes(sender)).await;
    })
    .await;
    close_by(async |pair, transfer| {
        pair.one.run(removes(pair.to)).await;
        pair.one.until_state(&transfer, TransferState::Failed).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_it_off_closes_it_and_the_server_takes_the_rest() {
    let off = || Command::SetDirect { on: false };
    let nothing = async |_: &mut Pair, _| {};
    tokio::join!(
        pause_by(async |pair, _| _ = pair.one.run(off()).await, nothing),
        pause_by(async |pair, _| _ = pair.two.run(off()).await, nothing),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_low_limit_closes_it() {
    let limit = |up, down| Command::SetLimits { up, down };
    let low = Some(999_999);
    tokio::join!(
        pause_by(
            async |pair, _| _ = pair.one.run(limit(low, None)).await,
            async |pair, _| _ = pair.one.run(limit(None, None)).await,
        ),
        pause_by(
            async |pair, _| _ = pair.two.run(limit(None, low)).await,
            async |pair, _| _ = pair.two.run(limit(None, None)).await,
        ),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn it_goes_on_after_either_side_was_closed() {
    tokio::join!(
        pause_by(
            async |pair, _| pair.one.stop(),
            async |pair, _| pair.one.start(),
        ),
        pause_by(
            async |pair, _| pair.two.stop(),
            async |pair, _| pair.two.start(),
        ),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_or_server_that_cannot_works_as_before() {
    for server_can in [true, false] {
        let mut pair = Pair::new().await;
        let (account, two) = pair.two.account();
        if server_can {
            // As a phone's app or an earlier Plop.
            pair.two.stop();
            let no_direct =
                |c: &mut serde_json::Value| _ = c.as_object_mut().unwrap().remove("direct");
            pair.server.change_capabilities(&account, &two, no_direct);
        } else {
            pair.server.connect_devices(false);
            for desk in [&mut pair.one, &mut pair.two] {
                desk.stop();
                desk.start();
                desk.until_online().await;
            }
        }
        let sees = |desk: &Desk| desk.snapshot().devices.len() == 2;
        until(|| sees(&pair.one)).await;
        let id = pair.send("a.bin", &noise(20 * MIB, 7)).await;
        let sent = pair.one.until_state(&id, TransferState::Sent).await;
        assert_eq!(sent.route, Some(TransferRoute::Server));
        assert_eq!(pair.server.transfer(&id).unwrap()["direct"], false);
        assert!(pair.server.signals().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offer_played_back_gets_no_answer_even_after_a_restart() {
    let mut pair = Pair::new().await;
    let content = noise(40 * MIB, 8);
    let id = pair.halfway(&content).await;
    let signals = pair.server.signals();
    let offer = signals.iter().find(|s| s["kind"] == "offer").unwrap();
    let answers = |server: &FakeServer, session: &serde_json::Value| {
        let signals = server.signals();
        let mut answers = signals.iter().filter(|s| s["kind"] == "answer");
        answers.any(|s| s["session"] == *session)
    };
    assert!(answers(&pair.server, &offer["session"]));
    pair.one.stop();
    pair.two.stop();
    pair.two.start();
    pair.two.until_online().await;
    let heard = pair.server.signals().len();
    let two = pair.two.account().1;
    let is_waiting = |t: &Transfer| t.stage == Some(Stage::WaitingForDevice);
    pair.two.until_transfer(&id, "the sender", is_waiting).await;
    pair.server.tell(&two, offer.clone());
    // The next one is answered, so it heard this one too.
    pair.one.start();
    let is_new = |s: &serde_json::Value| s["kind"] == "offer" && s["session"] != offer["session"];
    let next = || {
        pair.server.signals()[heard..]
            .iter()
            .find(|s| is_new(s))
            .cloned()
    };
    until(|| next().is_some_and(|next| answers(&pair.server, &next["session"]))).await;
    let signals = pair.server.signals();
    let again = signals[heard..].iter();
    let again = again.filter(|s| s["session"] == offer["session"]);
    assert_eq!(again.count(), 0);
    pair.arrives(&id, &content).await;
}

/// The kinds of the signals a device sent about a transfer, or about one of its attempts.
fn said(server: &FakeServer, from: &Id, about: impl Fn(&serde_json::Value) -> bool) -> Vec<String> {
    let from = serde_json::to_value(from).unwrap();
    let signals = server.signals();
    let own = signals.iter().filter(|s| s["from"] == from && about(s));
    own.map(|s| s["kind"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_destination_that_wants_no_connection_says_so() {
    let mut pair = Pair::new().await;
    let down = Some(999_999);
    pair.two.run(Command::SetLimits { up: None, down }).await;
    pair.hold_uploads(0);
    let content = noise(20 * MIB, 14);
    let id = pair.send("a.bin", &content).await;
    until(|| !said(&pair.server, &pair.to, |_| true).is_empty()).await;
    assert_eq!(said(&pair.server, &pair.to, |_| true), ["end"]);

    // It's asked again after a rest, and may want one by then.
    let down = None;
    pair.two.run(Command::SetLimits { up: None, down }).await;
    let is_direct = |t: &Transfer| t.route == Some(TransferRoute::Direct);
    pair.one
        .until_transfer(&id, "a connection", is_direct)
        .await;
    pair.arrives(&id, &content).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_offer_takes_the_place_of_an_older_attempt() {
    let mut pair = Pair::new().await;
    let content = noise(40 * MIB, 15);
    let id = pair.halfway(&content).await;
    // The sender is gone without a word, and the destination doesn't know yet.
    pair.road.cut();
    pair.one.stop();
    pair.road.mend();
    pair.road.set_speed(0);
    let before = pair.server.signals().len();
    pair.one.start();
    let offered = || {
        let signals = pair.server.signals();
        let offer = signals[before..].iter().find(|s| s["kind"] == "offer");
        offer.map(|offer| offer["session"].clone())
    };
    until(|| offered().is_some()).await;
    let session = offered().unwrap();
    let answers = || said(&pair.server, &pair.to, |s| s["session"] == session);
    until(|| answers().contains(&"answer".to_owned())).await;
    pair.arrives(&id, &content).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_connection_sends_at_a_time() {
    let mut pair = Pair::new().await;
    let content = noise(40 * MIB, 10);
    let first = pair.halfway(&content).await;
    let second = pair.send("b.bin", &noise(20 * MIB, 11)).await;
    let waits = |t: &Transfer| t.stage.is_some() && t.trouble.is_some();
    pair.one.until_transfer(&second, "the server", waits).await;
    let about = |id: &Id| {
        let id = serde_json::to_value(id).unwrap();
        let signals = pair.server.signals();
        signals.iter().filter(|s| s["transfer_id"] == id).count()
    };
    assert!(about(&first) > 0);
    assert_eq!(about(&second), 0);
    pair.road.set_speed(0);
    pair.one.until_state(&first, TransferState::Delivered).await;
    let sent = pair
        .one
        .until_state(&second, TransferState::Delivered)
        .await;
    assert_eq!(sent.route, Some(TransferRoute::Direct));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_limit_holds_for_both_ways_together() {
    let mut pair = Pair::new().await;
    let limit = 6 * MIB as u64;
    let (up, down) = (Some(limit), None);
    pair.one.run(Command::SetLimits { up, down }).await;
    let content = noise(48 * MIB, 12);
    let begun = Instant::now();
    let id = pair.send("a.bin", &content).await;
    let sent = pair.one.until_state(&id, TransferState::Delivered).await;
    let took = begun.elapsed().as_secs_f64();
    let (direct, server) = by_route(&sent);
    assert!(direct > 0 && server > 0, "{direct} and {server}");
    assert!(took > 7.5, "it took {took} seconds");
}

#[tokio::test(flavor = "multi_thread")]
async fn it_goes_on_without_the_server_and_nothing_is_sent_twice() {
    let mut pair = Pair::new().await;
    let content = noise(40 * MIB, 13);
    let id = pair.halfway(&content).await;
    pair.server.judge(|_| Verdict::Cut);
    pair.server.cut_events();
    pair.road.set_speed(0);
    let all = |t: &Transfer| t.done_bytes == t.total_bytes;
    pair.one.until_transfer(&id, "all of it", all).await;
    pair.two.until_transfer(&id, "all of it", all).await;
    let before = uploads(&pair.server);
    let (sent, _) = pair.arrives(&id, &content).await;
    assert_eq!(sent.route, Some(TransferRoute::Direct));
    assert_eq!(uploads(&pair.server), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_road_holds_up_nothing() {
    // With the larger one, some is left to begin when the road turns out to be slow.
    for size in [24, 80] {
        let mut pair = Pair::new().await;
        let content = noise(size * MIB, 16);
        // What the road is given takes it longer than this test may take.
        pair.road.set_speed(100_000);
        pair.server.judge(|request| match is_upload(request) {
            true => Verdict::Delay(Duration::from_secs(4)),
            false => Verdict::Pass,
        });
        let id = pair.send("a.bin", &content).await;
        let got = pair.two.until_state(&id, TransferState::Delivered).await;
        assert!(content_of(&got) == content);
        let sent = pair.one.until_state(&id, TransferState::Delivered).await;
        let (direct, server) = by_route(&sent);
        assert_eq!(direct + server, content.len() as u64, "each piece once");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_destination_that_cant_tell_the_server_what_it_has_isnt_the_servers_fault() {
    let mut pair = Pair::new().await;
    pair.hold_uploads(0);
    let content = noise(20 * MIB, 24);
    let id = pair.send("a.bin", &content).await;
    pair.server
        .judge(|request| match request.contains("/received") {
            true => Verdict::Refuse(503, "unavailable"),
            false => Verdict::Pass,
        });
    let has_all = |t: &Transfer| t.stage == Some(Stage::Finishing);
    pair.one.until_transfer(&id, "all of it", has_all).await;
    // After a while the server gets everything too.
    let is_sent = |t: &Transfer| {
        assert_eq!(t.trouble, None);
        t.state == TransferState::Sent
    };
    pair.one.until_transfer(&id, "the server", is_sent).await;
    pair.arrives(&id, &content).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_server_is_left_alone_while_the_road_is_open() {
    let mut pair = Pair::new().await;
    let content = noise(120 * MIB, 17);
    let id = pair.halfway(&content).await;
    let before = uploads(&pair.server);
    // Its own news about the transfer is no reason to ask it again.
    let news = json!({"type": "transfer", "id": id, "state": "open"});
    pair.server.tell(&pair.one.account().1, news);
    pair.road.set_speed(4 * MIB as u64);
    let much = |t: &Transfer| t.done_bytes >= 60 * MIB as u64;
    let sending = pair.one.until_transfer(&id, "half of it", much).await;
    assert_eq!(sending.route, Some(TransferRoute::Direct));
    assert_eq!(uploads(&pair.server), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_destination_that_pauses_is_still_told_that_something_may_go_directly() {
    let mut pair = Pair::new().await;
    let id = pair.halfway(&noise(200 * MIB, 18)).await;
    for _ in 0..3 {
        pair.two.run(Command::Pause { transfer: id }).await;
        pair.road.until_still().await;
        pair.two.run(Command::Resume { transfer: id }).await;
        let before = pair.road.moved();
        until(|| pair.road.moved() > before + MIB as u64).await;
    }
    let next = pair.send("b.bin", &noise(20 * MIB, 19)).await;
    until(|| pair.server.transfer(&next).is_some()).await;
    assert_eq!(pair.server.transfer(&next).unwrap()["direct"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn more_than_the_server_keeps_goes_once_both_devices_are_there() {
    let mut pair = Pair::new().await;
    pair.keep_little(Policy::queue()).await;
    let content = noise(25 * MIB, 20);
    let phone = Phone::new(&pair.server, &mut pair.one).await.id;
    let file = pair.one.file("b.bin", &content);
    let send = |to| Command::Send {
        to,
        text: None,
        tags: vec![],
        files: vec![file.clone()],
    };
    let refused = pair.one.engine().run(send(phone)).await.unwrap_err();
    assert!(refused.message.contains("allows 10 MB"), "{refused}");

    pair.two.stop();
    pair.until_the_other_is(false).await;
    let id = pair.send("a.bin", &content).await;
    pair.until_it_waits().await;
    let to_phone = Command::Redirect {
        transfer: id,
        to: phone,
    };
    let refused = pair.one.engine().run(to_phone).await.unwrap_err();
    assert!(refused.message.contains("10 MB"), "{refused}");
    // It asks for nothing while there's nobody.
    let asked = |server: &FakeServer| {
        let log = server.log();
        log.iter().filter(|r| r.contains("transfers")).count()
    };
    let before = asked(&pair.server);
    pair.road.until_still().await;
    assert_eq!(asked(&pair.server), before, "{:?}", pair.server.log());

    pair.two.start();
    let (sent, _) = pair.arrives(&id, &content).await;
    assert_eq!(sent.route, Some(TransferRoute::Direct));
    assert_eq!(uploads(&pair.server), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_only_goes_directly_waits_while_the_other_device_wants_no_connection() {
    let mut pair = Pair::new().await;
    // The server gives it up again and again, more often than anything else is started over.
    let impatient = Policy {
        open_idle: Duration::from_millis(500),
        ..Policy::queue()
    };
    pair.keep_little(impatient).await;
    let limit = |down| Command::SetLimits { up: None, down };
    pair.two.run(limit(Some(999_999))).await;
    let content = noise(25 * MIB, 21);
    pair.send("a.bin", &content).await;
    let created = |server: &FakeServer| server.count("POST transfers");
    until(|| created(&pair.server) > 8).await;
    pair.keep_little(Policy::queue()).await;
    pair.until_it_waits().await;
    pair.two.run(limit(None)).await;
    let is_over = |s: &Snapshot| s.transfers[0].state == TransferState::Delivered;
    pair.one.until("its end", is_over).await;
    let sent = pair.one.snapshot().transfers.remove(0);
    assert_eq!(sent.route, Some(TransferRoute::Direct));
    let got = pair.two.until_state(&sent.id, TransferState::Delivered);
    assert!(content_of(&got.await) == content);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_only_goes_directly_waits_until_its_allowed_here_again() {
    let mut pair = Pair::new().await;
    pair.keep_little(Policy::queue()).await;
    let content = noise(40 * MIB, 22);
    pair.road.slow_after(10 * MIB as u64);
    let id = pair.send("a.bin", &content).await;
    let some = |t: &Transfer| t.done_bytes >= 2 * PIECE;
    let moving = pair.one.until_transfer(&id, "some of it", some).await;
    assert_eq!(moving.trouble, None);
    pair.one.run(Command::SetDirect { on: false }).await;
    let waiting = pair.until_it_waits().await;
    assert_eq!(waiting.id, id);
    pair.one.run(Command::SetDirect { on: true }).await;
    let (sent, _) = pair.arrives(&id, &content).await;
    assert_eq!(sent.route, Some(TransferRoute::Direct));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_only_goes_directly_fails_once_that_cant_happen_any_more() {
    let mut pair = Pair::new().await;
    let hold = |hold_seconds| Policy {
        hold_seconds,
        ..Policy::queue()
    };
    // Until it's delivered, however long that takes.
    pair.keep_little(hold(None)).await;
    pair.two.stop();
    pair.until_the_other_is(false).await;
    let content = noise(12 * MIB, 23);
    let first = pair.send("a.bin", &content).await;
    pair.until_it_waits().await;
    pair.keep_little(hold(Some(1))).await;
    pair.server.cut_events();
    let failed = TransferState::Failed;
    let ended = pair.one.until_state(&first, failed).await;
    assert_eq!(ended.reason.as_deref(), Some("no_direct"));
    until(|| pair.server.transfer(&first).unwrap()["state"] == "canceled").await;

    pair.keep_little(hold(None)).await;
    let second = pair.send("b.bin", &content).await;
    pair.until_it_waits().await;
    pair.two.start();
    pair.two.run(Command::SetDirect { on: false }).await;
    let ended = pair.one.until_state(&second, failed).await;
    assert_eq!(ended.reason.as_deref(), Some("direct_off"));
}
