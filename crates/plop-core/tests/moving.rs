//! Pausing, resuming, redirecting and limiting what's on its way, and what's shown of it.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{CHUNK, Desk, Phone, noise, until};
use plop_core::{
    Command, Connection, Event, Id, ProblemKind, Reply, Stage, TransferRoute, TransferState,
    Trouble,
};
use plop_fake::{FakeServer, Verdict};
use plop_protocol::Outcome;
use serde_json::json;

const MIB: usize = 1 << 20;
/// Longer than any test waits.
const FOREVER: Verdict = Verdict::Delay(Duration::from_secs(3600));

async fn start() -> (FakeServer, Desk) {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    (server, desk)
}

/// Lets only the first chunks of a transfer through.
fn hold_chunks_from(server: &FakeServer, first: u64) {
    server.judge(move |request| {
        let is_chunk = request.starts_with("PUT") || request.starts_with("GET");
        let chunk = request.rsplit_once("/chunks/");
        let chunk = chunk.and_then(|(_, chunk)| chunk.parse::<u64>().ok());
        match chunk.is_some_and(|chunk| is_chunk && chunk >= first) {
            true => FOREVER,
            false => Verdict::Pass,
        }
    });
}

fn state_on(server: &FakeServer, id: &Id) -> String {
    let transfer = server.transfer(id).expect("it's on the server");
    transfer["state"].as_str().unwrap().to_owned()
}

fn chunk_requests(server: &FakeServer, id: &Id) -> usize {
    let is_one = |line: &&String| {
        line.contains(&format!("transfers/{id}/chunks/")) && !line.starts_with("POST")
    };
    server.log().iter().filter(is_one).count()
}

/// How often the desk or a phone asked how a transfer is.
fn asked(server: &FakeServer, id: &Id) -> usize {
    let line = format!("GET transfers/{id}");
    server
        .log()
        .iter()
        .filter(|request| **request == line)
        .count()
}

/// Pauses a transfer and waits until its work stopped: only then the desk asks how it is.
async fn pause(server: &FakeServer, desk: &mut Desk, id: &Id) {
    let before = asked(server, id);
    desk.run(Command::Pause { transfer: *id }).await;
    desk.until_transfer(id, "a pause", |t| t.stage == Some(Stage::Paused))
        .await;
    until(|| asked(server, id) > before).await;
}

/// Asks the server about a paused transfer again, and waits until that was answered.
async fn reconnect(server: &FakeServer, desk: &mut Desk, id: &Id) {
    let before = asked(server, id);
    server.cut_events();
    until(|| asked(server, id) > before).await;
    desk.until_online().await;
}

async fn redirect(desk: &Desk, transfer: Id, to: Id) -> Result<Reply, ProblemKind> {
    let command = Command::Redirect { transfer, to };
    let answer = desk.engine().run(command).await;
    answer.map_err(|problem| problem.kind)
}

/// Sends 20 MiB, of which only two of five chunks get to the server.
async fn send_some(server: &FakeServer, desk: &mut Desk, to: Id) -> (Id, Vec<u8>) {
    let content = noise(20 * MIB, 7);
    let file = desk.file("a.bin", &content);
    hold_chunks_from(server, 2);
    let id = desk.send(to, Some("look"), vec![file]).await;
    until(|| server.stored(&id).len() == 2 && chunk_requests(server, &id) == 5).await;
    server.stop_judging();
    (id, content)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_send_rests_also_over_a_restart_and_then_goes_on() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let (id, content) = send_some(&server, &mut desk, phone.id).await;
    pause(&server, &mut desk, &id).await;
    let before = chunk_requests(&server, &id);
    desk.stop();
    desk.start();
    desk.until_online().await;
    reconnect(&server, &mut desk, &id).await;
    // Another one isn't held up.
    let other = desk.send(phone.id, Some("hello"), vec![]).await;
    desk.until_state(&other, TransferState::Sent).await;
    let paused = desk.until_transfer(&id, "it", |_| true).await;
    assert_eq!(paused.state, TransferState::Sending);
    assert_eq!(paused.stage, Some(Stage::Paused));
    assert_eq!(paused.done_bytes, 8 * MIB as u64);
    assert_eq!((paused.bytes_per_second, paused.trouble), (None, None));
    assert_eq!(chunk_requests(&server, &id), before);

    desk.run(Command::Resume { transfer: id }).await;
    desk.until_state(&id, TransferState::Sent).await;
    for chunk in 0..2 {
        let uploads = format!("PUT transfers/{id}/chunks/{chunk}");
        assert_eq!(server.count(&uploads), 1, "it was there already");
    }
    assert_eq!(phone.unpack(&id).1, [content]);
    let too_late = desk.engine().run(Command::Pause { transfer: id }).await;
    assert_eq!(too_late.unwrap_err().kind, ProblemKind::Refused);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_receive_keeps_what_it_has_and_appears_only_once_resumed() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(8 * CHUNK as usize, 8);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, 0..4);
    desk.until_transfer(&parcel.id, "half of it", |t| t.done_bytes == 4 * CHUNK)
        .await;
    desk.until_transfer(&parcel.id, "waiting", |t| {
        t.stage == Some(Stage::WaitingForDevice)
    })
    .await;
    pause(&server, &mut desk, &parcel.id).await;
    // The sender isn't held up.
    phone.upload(&parcel, 4..8);
    phone.complete(&parcel);
    reconnect(&server, &mut desk, &parcel.id).await;
    desk.stop();
    desk.start();
    desk.until_online().await;
    reconnect(&server, &mut desk, &parcel.id).await;
    let paused = desk.until_transfer(&parcel.id, "it", |_| true).await;
    assert_eq!(paused.stage, Some(Stage::Paused));
    assert_eq!(paused.files[0].done_bytes, 4 * CHUNK);
    assert_eq!(chunk_requests(&server, &parcel.id), 4);

    desk.run(Command::Resume {
        transfer: parcel.id,
    })
    .await;
    let done = desk.until_state(&parcel.id, TransferState::Delivered).await;
    assert_eq!(chunk_requests(&server, &parcel.id), 8);
    let path = done.files[0].path.clone().unwrap();
    assert_eq!(std::fs::read(path).unwrap(), content);
    assert_eq!(done.route, Some(TransferRoute::Server));
}

#[tokio::test(flavor = "multi_thread")]
async fn whats_paused_can_still_end() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let (sent, _) = send_some(&server, &mut desk, phone.id).await;
    let parcel = phone.pack(&desk, None, &[("b.bin", &noise(1000, 1))]);
    phone.create(&parcel);
    desk.until_state(&parcel.id, TransferState::Receiving).await;
    for id in [sent, parcel.id] {
        pause(&server, &mut desk, &id).await;
        server.end_transfer(&id, "canceled", None);
        let ended = desk.until_state(&id, TransferState::Canceled).await;
        assert_eq!(ended.stage, None);
        let resumed = desk.engine().run(Command::Resume { transfer: id }).await;
        assert!(resumed.is_ok(), "nothing happens");
        let paused = desk.engine().run(Command::Pause { transfer: id }).await;
        let problem = paused.unwrap_err();
        assert_eq!(problem.kind, ProblemKind::Refused);
        assert!(problem.message.contains("already over"), "{problem:?}");
    }

    // The person can cancel and decline it too.
    let (sent, _) = send_some(&server, &mut desk, phone.id).await;
    pause(&server, &mut desk, &sent).await;
    desk.run(Command::Cancel { transfer: sent }).await;
    until(|| state_on(&server, &sent) == "canceled").await;
    let parcel = phone.pack(&desk, None, &[("c.bin", &noise(1000, 1))]);
    phone.create(&parcel);
    desk.until_state(&parcel.id, TransferState::Receiving).await;
    pause(&server, &mut desk, &parcel.id).await;
    desk.run(Command::Decline {
        transfer: parcel.id,
    })
    .await;
    until(|| state_on(&server, &parcel.id) == "canceled").await;
    assert!(desk.has_no_leftovers());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_send_that_ran_out_of_time_starts_over_only_when_resumed() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let (old, content) = send_some(&server, &mut desk, phone.id).await;
    pause(&server, &mut desk, &old).await;
    server.end_transfer(&old, "expired", None);
    reconnect(&server, &mut desk, &old).await;
    let paused = desk.until_transfer(&old, "it", |_| true).await;
    assert_eq!(paused.stage, Some(Stage::Paused));
    assert_eq!(server.count("POST transfers"), 1);

    desk.run(Command::Resume { transfer: old }).await;
    let sent = desk
        .until("sending it again", |s| {
            s.transfers.iter().all(|t| t.state == TransferState::Sent)
        })
        .await;
    assert_eq!(sent.transfers.len(), 1);
    assert_ne!(sent.transfers[0].id, old);
    assert_eq!(phone.unpack(&sent.transfers[0].id).1, [content]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_that_comes_as_the_last_byte_arrives_changes_nothing() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    // The server has everything, but its answer is late.
    server.judge(|request| match request.ends_with("/complete") {
        true => Verdict::AnswerLate(Duration::from_secs(1)),
        false => Verdict::Pass,
    });
    let file = desk.file("a.txt", b"small");
    let id = desk.send(phone.id, None, vec![file.clone()]).await;
    until(|| server.transfer(&id).is_some_and(|t| t["state"] == "ready")).await;
    // Refused only if that second is over already.
    let _ = desk.engine().run(Command::Pause { transfer: id }).await;
    let sent = desk.until_state(&id, TransferState::Sent).await;
    assert_eq!(sent.stage, Some(Stage::WaitingForDevice));

    // The answer never came, and Plop finds out while it's paused.
    let mut completed = false;
    server.judge(move |request| {
        let complete = request.ends_with("/complete");
        match (completed, complete) {
            (false, true) => {
                completed = true;
                Verdict::LoseAnswer
            }
            (true, _) => Verdict::Refuse(503, "unavailable"),
            _ => Verdict::Pass,
        }
    });
    let id = desk.send(phone.id, None, vec![file]).await;
    desk.until_transfer(&id, "trouble", |t| t.trouble.is_some())
        .await;
    pause(&server, &mut desk, &id).await;
    server.stop_judging();
    reconnect(&server, &mut desk, &id).await;
    let sent = desk.until_state(&id, TransferState::Sent).await;
    assert_eq!(sent.stage, Some(Stage::WaitingForDevice));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_goes_to_another_device_and_keeps_its_place() {
    let (server, mut desk) = start().await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    // Once while it's being uploaded, and once when all of it is there.
    for is_sent in [false, true] {
        let (old, content) = send_some(&server, &mut desk, first.id).await;
        if is_sent {
            // What was held up is only tried again after a new start.
            desk.stop();
            desk.start();
            desk.until_state(&old, TransferState::Sent).await;
        }
        let before = desk.until_transfer(&old, "it", |_| true).await;
        let later = desk.send(first.id, Some("later"), vec![]).await;
        let places = |desk: &Desk| {
            let ids: Vec<_> = desk.snapshot().transfers.iter().map(|t| t.id).collect();
            ids
        };
        let mut wanted = places(&desk);
        let answer = redirect(&desk, old, second.id).await.unwrap();
        let Reply::Sending(new) = answer else {
            panic!("{answer:?}");
        };
        assert_eq!(state_on(&server, &old), "canceled");
        let sent = desk.until_state(&new, TransferState::Sent).await;
        assert_eq!(sent.peer, second.id);
        assert_eq!(sent.added_at, before.added_at);
        assert_eq!(sent.text.as_deref(), Some("look"));
        let place = wanted.iter().position(|id| *id == old).unwrap();
        wanted[place] = new;
        assert_eq!(places(&desk), wanted);
        assert_eq!(second.unpack(&new).1, [content]);
        second.sign_for(&new, Outcome::Delivered);
        desk.until_state(&new, TransferState::Delivered).await;
        desk.until_state(&later, TransferState::Sent).await;
        desk.stop();
        desk.start();
        assert_eq!(places(&desk), wanted, "also after a restart");
    }
}

/// Lets the desk believe that a phone is connected.
async fn come_online(server: &FakeServer, desk: &mut Desk, phone: &Phone<'_>) {
    let presence = json!({"type": "presence", "device_id": phone.id, "online": true});
    server.tell(&phone.desk, presence);
    let id = phone.id;
    desk.until("the phone's connection", |s| {
        s.devices.iter().any(|d| d.id == id && d.online)
    })
    .await;
}

/// The names of the devices that received an item besides the one it went to last, as the snapshot
/// and the library have them.
async fn also_received_by(desk: &Desk, item: Id) -> Vec<String> {
    let snapshot = desk.snapshot();
    let shown = snapshot.transfers.iter().find(|t| t.id == item).unwrap();
    let details = desk.engine().item(item).await.unwrap().unwrap();
    assert_eq!(shown.also_received_by, details.also_received_by);
    let names = shown.also_received_by.iter().map(|d| d.name.clone());
    names.collect()
}

/// A device that was offline when it was taken back from it may have received it before that, and
/// says so once it's connected again.
#[tokio::test(flavor = "multi_thread")]
async fn a_receipt_that_comes_after_a_redirect_is_shown_on_the_item() {
    let (server, mut desk) = start().await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    let third = Phone::new(&server, &mut desk).await;
    let old = desk.send(first.id, Some("hello"), vec![]).await;
    let mut item = old;
    let mut taken_back = vec![];
    for phone in [&second, &third] {
        desk.until_state(&item, TransferState::Sent).await;
        taken_back.push(item);
        let answer = redirect(&desk, item, phone.id).await;
        let Ok(Reply::Sending(new)) = answer else {
            panic!("{answer:?}");
        };
        item = new;
    }
    desk.until_state(&item, TransferState::Sent).await;
    third.sign_for(&item, Outcome::Delivered);
    desk.until_state(&item, TransferState::Delivered).await;
    assert!(also_received_by(&desk, item).await.is_empty());

    // The first one's comes while this PC listens.
    let mut events = desk.engine().events();
    first.sign_for(&taken_back[0], Outcome::Delivered);
    let received = |t: &plop_core::Transfer| t.also_received_by.iter().any(|d| d.id == first.id);
    desk.until_transfer(&item, "the late receipt", received)
        .await;
    loop {
        match events.next().await.expect("the engine runs") {
            Event::Library(change) if change.changed == [item] => break,
            _ => {}
        }
    }
    // The second one's while Plop is closed.
    desk.stop();
    second.sign_for(&taken_back[1], Outcome::Delivered);
    desk.start();
    desk.until_transfer(&item, "both", |t| t.also_received_by.len() == 2)
        .await;
    desk.stop();
    desk.start();
    assert_eq!(also_received_by(&desk, item).await.len(), 2);
    let shown = desk.snapshot().transfers;
    assert_eq!(shown.len(), 1);
    assert_eq!((shown[0].id, shown[0].peer), (item, third.id));
}

/// The server's word alone isn't enough: only the device's signature is.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_delivery_without_a_valid_receipt_isnt_shown() {
    let (server, mut desk) = start().await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    let old = desk.send(first.id, Some("hello"), vec![]).await;
    desk.until_state(&old, TransferState::Sent).await;
    let answer = redirect(&desk, old, second.id).await;
    let Ok(Reply::Sending(new)) = answer else {
        panic!("{answer:?}");
    };
    let forged = second.receipt_by(&second.identity, &old, Outcome::Delivered);
    server.claim_delivery(&old, forged);
    let looks = asked(&server, &old);
    server.cut_events();
    until(|| asked(&server, &old) > looks).await;
    desk.until_state(&new, TransferState::Sent).await;
    second.sign_for(&new, Outcome::Delivered);
    desk.until_state(&new, TransferState::Delivered).await;
    assert!(also_received_by(&desk, new).await.is_empty());
    assert_eq!(desk.snapshot().transfers.len(), 1);
}

/// The server had everything, but its answer got lost. So this PC calls it "sending" while the
/// first device puts it in its place.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_doesnt_make_a_redirect_send_it_twice() {
    let server = FakeServer::start().await;
    // So there's time for a receipt that's on its way.
    let mut desk = Desk::with(|o| o.timing.first_retry = Duration::from_secs(20));
    desk.register(&server).await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    come_online(&server, &mut desk, &first).await;
    server.judge(|request| match request.ends_with("/complete") {
        true => Verdict::LoseAnswer,
        false => Verdict::Pass,
    });
    let id = desk.send(first.id, Some("hello"), vec![]).await;
    desk.until_transfer(&id, "trouble", |t| t.trouble.is_some())
        .await;
    assert_eq!(state_on(&server, &id), "ready");
    let known = desk.until_transfer(&id, "it", |_| true).await;
    assert_eq!(known.state, TransferState::Sending);
    let signing = async {
        until(|| state_on(&server, &id) == "canceled").await;
        first.sign_for(&id, Outcome::Delivered);
    };
    let (answer, ()) = tokio::join!(redirect(&desk, id, second.id), signing);
    assert_eq!(answer, Err(ProblemKind::Delivered));
}

#[tokio::test(flavor = "multi_thread")]
async fn whats_declined_meanwhile_isnt_sent_there_again() {
    let (server, mut desk) = start().await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    let id = desk.send(first.id, Some("hello"), vec![]).await;
    desk.until_state(&id, TransferState::Sent).await;
    cut_off(&server);
    desk.until("being offline", |s| s.connection != Connection::Online)
        .await;
    for to in [second.id, first.id] {
        assert_eq!(redirect(&desk, id, to).await, Ok(Reply::Done));
    }
    first.sign_for(&id, Outcome::Declined);
    server.stop_judging();
    desk.until_state(&id, TransferState::Declined).await;
    assert_eq!(desk.snapshot().transfers.len(), 1);
}

/// Its new device was removed before it could go there. Then it's over, under that device's name.
#[tokio::test(flavor = "multi_thread")]
async fn whats_meant_for_a_device_that_was_removed_goes_nowhere() {
    let (server, mut desk) = start().await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    let id = desk.send(first.id, Some("hello"), vec![]).await;
    desk.until_state(&id, TransferState::Sent).await;
    // This PC can't take anything back yet, but hears of the removal.
    server.judge(|request| match request.contains("transfers/") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    assert_eq!(redirect(&desk, id, second.id).await, Ok(Reply::Done));
    desk.run(Command::Revoke {
        device: second.id,
        keep: vec![],
        remove: vec![],
        keep_received: false,
    })
    .await;
    server.stop_judging();
    let failed = desk.until_state(&id, TransferState::Failed).await;
    assert_eq!(failed.reason.as_deref(), Some("destination_revoked"));
    assert_eq!(failed.peer, second.id);
    first.sign_for(&id, Outcome::Delivered);
    let received = |t: &plop_core::Transfer| t.also_received_by.iter().any(|d| d.id == first.id);
    let known = desk.until_transfer(&id, "the late receipt", received).await;
    assert_eq!(known.state, TransferState::Failed);
}

#[tokio::test(flavor = "multi_thread")]
async fn whats_delivered_isnt_sent_to_another_device_too() {
    let server = FakeServer::start().await;
    // So there's time for a receipt that's on its way.
    let mut desk = Desk::with(|o| o.timing.first_retry = Duration::from_secs(20));
    desk.register(&server).await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    let created = || {
        let log = server.log();
        log.iter().filter(|r| *r == "POST transfers").count()
    };
    let id = desk.send(first.id, Some("hello"), vec![]).await;
    desk.until_state(&id, TransferState::Sent).await;
    let presence = json!({"type": "presence", "device_id": first.id, "online": true});
    server.tell(&first.desk, presence);
    desk.until("the phone's connection", |s| {
        s.devices.iter().any(|d| d.id == first.id && d.online)
    })
    .await;
    let signing = async {
        // The phone was just putting it in its place, and signs once it's done.
        until(|| state_on(&server, &id) == "canceled").await;
        first.sign_for(&id, Outcome::Delivered);
    };
    let (answer, ()) = tokio::join!(redirect(&desk, id, second.id), signing);
    assert_eq!(answer, Err(ProblemKind::Delivered));
    desk.until_state(&id, TransferState::Delivered).await;

    // Delivered, but Plop hasn't heard of it.
    let id = desk.send(first.id, Some("again"), vec![]).await;
    desk.until_state(&id, TransferState::Sent).await;
    server.go_silent(true);
    first.sign_for(&id, Outcome::Delivered);
    let answer = redirect(&desk, id, second.id).await;
    assert_eq!(answer, Err(ProblemKind::Delivered));
    let delivered = desk.until_state(&id, TransferState::Delivered).await;
    assert_eq!(delivered.peer, first.id);
    let answer = redirect(&desk, id, second.id).await;
    assert_eq!(answer, Err(ProblemKind::Delivered));
    assert_eq!(created(), 2, "nothing went to the other device");
}

fn cut_off(server: &FakeServer) {
    server.judge(|_| Verdict::Cut);
    server.cut_events();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_without_a_connection_happens_later() {
    let (server, mut desk) = start().await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    let id = desk.send(first.id, Some("hello"), vec![]).await;
    let kept = desk.send(first.id, Some("canceled"), vec![]).await;
    for id in [id, kept] {
        desk.until_state(&id, TransferState::Sent).await;
    }
    cut_off(&server);
    for id in [id, kept] {
        assert_eq!(redirect(&desk, id, second.id).await, Ok(Reply::Done));
    }
    // Whoever changes their mind meanwhile gets that.
    desk.run(Command::Cancel { transfer: kept }).await;
    desk.stop();
    server.stop_judging();
    desk.start();
    let done = desk
        .until("the other device", |s| {
            s.transfers
                .iter()
                .any(|t| t.peer == second.id && t.state == TransferState::Sent)
        })
        .await;
    until(|| state_on(&server, &kept) == "canceled").await;
    assert_eq!(done.transfers.len(), 2);
    let moved = done.transfers.iter().find(|t| t.peer == second.id).unwrap();
    assert_eq!(moved.text.as_deref(), Some("hello"));
    assert_eq!(state_on(&server, &id), "canceled");
}

fn going_to(desk: &Desk, id: &Id) -> Option<Id> {
    let snapshot = desk.snapshot();
    let transfer = snapshot.transfers.iter().find(|t| t.id == *id);
    transfer.expect("it's there").redirect_to
}

#[tokio::test(flavor = "multi_thread")]
async fn the_last_choice_made_without_a_connection_counts() {
    let (server, mut desk) = start().await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    let third = Phone::new(&server, &mut desk).await;
    let moved = desk.send(first.id, Some("moved"), vec![]).await;
    let kept = desk.send(first.id, Some("kept"), vec![]).await;
    for id in [moved, kept] {
        desk.until_state(&id, TransferState::Sent).await;
        assert_eq!(going_to(&desk, &id), None);
    }
    cut_off(&server);
    desk.until("being offline", |s| s.connection != Connection::Online)
        .await;
    for id in [moved, kept] {
        assert_eq!(redirect(&desk, id, second.id).await, Ok(Reply::Done));
        assert_eq!(going_to(&desk, &id), Some(second.id));
    }
    assert_eq!(redirect(&desk, moved, third.id).await, Ok(Reply::Done));
    assert_eq!(redirect(&desk, kept, first.id).await, Ok(Reply::Done));
    desk.stop();
    desk.start();
    desk.until("the transfers", |s| s.transfers.len() == 2)
        .await;
    assert_eq!(going_to(&desk, &moved), Some(third.id));
    assert_eq!(going_to(&desk, &kept), None);
    // It's still the same send, so choosing its device again changes nothing.
    assert_eq!(
        redirect(&desk, kept, first.id).await,
        Err(ProblemKind::Refused)
    );

    server.stop_judging();
    let done = desk
        .until("the third device", |s| {
            s.transfers
                .iter()
                .any(|t| t.peer == third.id && t.state == TransferState::Sent)
        })
        .await;
    assert!(done.transfers.iter().all(|t| t.peer != second.id));
    assert!(done.transfers.iter().all(|t| t.redirect_to.is_none()));
    assert_eq!(state_on(&server, &moved), "canceled");
    first.sign_for(&kept, Outcome::Delivered);
    desk.until_state(&kept, TransferState::Delivered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_mind_while_its_taken_back_counts() {
    let (server, mut desk) = start().await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    let third = Phone::new(&server, &mut desk).await;
    for wanted in [&third, &first] {
        let id = desk.send(first.id, Some("hello"), vec![]).await;
        desk.until_state(&id, TransferState::Sent).await;
        // The server took it back, but its answer is late.
        let line = format!("POST transfers/{id}/cancel");
        let late = line.clone();
        let mut is_first = true;
        server.judge(move |request| match request == late && is_first {
            true => {
                is_first = false;
                Verdict::AnswerLate(Duration::from_millis(500))
            }
            false => Verdict::Pass,
        });
        let choosing_again = async {
            until(|| state_on(&server, &id) == "canceled").await;
            redirect(&desk, id, wanted.id).await
        };
        let (_, answer) = tokio::join!(redirect(&desk, id, second.id), choosing_again);
        let Ok(Reply::Sending(new)) = answer else {
            panic!("{answer:?}");
        };
        let sent = desk.until_state(&new, TransferState::Sent).await;
        assert_eq!((sent.peer, sent.redirect_to), (wanted.id, None));
        assert_eq!(wanted.unpack(&new).0.text.as_deref(), Some("hello"));
        let all = desk.snapshot().transfers;
        assert!(all.iter().all(|t| t.id != id && t.peer != second.id));
    }
}

/// How many folders there are this many levels down.
fn folders_below(folder: &Path, levels: u32) -> usize {
    let inside = std::fs::read_dir(folder).into_iter().flatten();
    let folders = inside.map(|f| f.unwrap().path()).filter(|f| f.is_dir());
    match levels {
        1 => folders.count(),
        _ => folders.map(|f| folders_below(&f, levels - 1)).sum(),
    }
}

/// Whatever moment it's declined at, the server hears what's true of this PC's disk.
#[tokio::test(flavor = "multi_thread")]
async fn what_arrived_is_saved_whole_or_declined_and_gone() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(3000, 9);
    let (mut declined, mut delivered) = (0, 0);
    for round in 0..40 {
        let parcel = phone.pack(
            &desk,
            Some("look"),
            &[("a.bin", &content), ("b.bin", &content)],
        );
        phone.create(&parcel);
        phone.upload(&parcel, 0..2);
        desk.until_transfer(&parcel.id, "all of it", |t| t.done_bytes == t.total_bytes)
            .await;
        phone.complete(&parcel);
        // From just before the end until after it, in turn. A sleep would take much longer.
        let at = Instant::now() + Duration::from_micros(1500) * round;
        while Instant::now() < at {
            tokio::task::yield_now().await;
        }
        let command = Command::Decline {
            transfer: parcel.id,
        };
        match desk.engine().run(command).await {
            Ok(_) => {
                declined += 1;
                until(|| state_on(&server, &parcel.id) == "canceled").await;
                let known = desk.until_state(&parcel.id, TransferState::Declined).await;
                assert_eq!(known.folder, None);
            }
            Err(problem) => {
                assert_eq!(problem.kind, ProblemKind::Refused);
                delivered += 1;
                let known = desk.until_state(&parcel.id, TransferState::Delivered).await;
                for file in &known.files {
                    let saved = std::fs::read(file.path.as_ref().unwrap()).unwrap();
                    assert_eq!(saved, content);
                }
                until(|| state_on(&server, &parcel.id) == "delivered").await;
            }
        }
        assert!(desk.has_no_leftovers());
        let saved = folders_below(desk.received(), 4);
        assert_eq!(saved, delivered, "{declined} were declined");
    }
    println!("{declined} declined, {delivered} delivered");

    // Everything is here and in order, and the last look at who is trusted takes a while.
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, 0..1);
    server.judge(|request| match request == "GET devices" {
        true => Verdict::Delay(Duration::from_millis(300)),
        false => Verdict::Pass,
    });
    phone.complete(&parcel);
    desk.until_transfer(&parcel.id, "the end", |t| t.stage == Some(Stage::Finishing))
        .await;
    desk.run(Command::Decline {
        transfer: parcel.id,
    })
    .await;
    until(|| state_on(&server, &parcel.id) == "canceled").await;
    assert!(desk.has_no_leftovers());
    assert_eq!(folders_below(desk.received(), 4), delivered);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_send_stays_paused_for_its_new_device() {
    let (server, mut desk) = start().await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    let (old, content) = send_some(&server, &mut desk, first.id).await;
    pause(&server, &mut desk, &old).await;
    let answer = redirect(&desk, old, second.id).await.unwrap();
    let Reply::Sending(new) = answer else {
        panic!("{answer:?}");
    };
    let paused = desk.until_transfer(&new, "it", |_| true).await;
    assert_eq!(paused.stage, Some(Stage::Paused));
    reconnect(&server, &mut desk, &new).await;
    assert!(server.transfer(&new).is_none(), "nothing was sent yet");
    desk.run(Command::Resume { transfer: new }).await;
    desk.until_state(&new, TransferState::Sent).await;
    assert_eq!(second.unpack(&new).1, [content]);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_what_can_go_elsewhere_is_taken_back() {
    let (server, mut desk) = start().await;
    let first = Phone::new(&server, &mut desk).await;
    let second = Phone::new(&server, &mut desk).await;
    let file = desk.file("a.txt", b"before");
    let id = desk.send(first.id, None, vec![file.clone()]).await;
    desk.until_state(&id, TransferState::Sent).await;
    let refused = Err(ProblemKind::Refused);
    assert_eq!(
        redirect(&desk, id, first.id).await,
        refused,
        "it goes there"
    );
    assert_eq!(redirect(&desk, id, Id::random()).await, refused);
    assert_eq!(redirect(&desk, Id::random(), second.id).await, refused);
    std::fs::write(&file, b"it changed").unwrap();
    assert_eq!(redirect(&desk, id, second.id).await, refused, "changed");
    std::fs::remove_file(&file).unwrap();
    assert_eq!(redirect(&desk, id, second.id).await, refused, "missing");
    assert_eq!(
        state_on(&server, &id),
        "ready",
        "the first may still get it"
    );
    desk.run(Command::Cancel { transfer: id }).await;
    assert_eq!(redirect(&desk, id, second.id).await, refused, "over");
}

async fn limit(desk: &Desk, up: Option<u64>, down: Option<u64>) {
    desk.run(Command::SetLimits { up, down }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_hold_for_everything_together_and_can_change_anytime() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    const LIMIT: u64 = MIB as u64;
    limit(&desk, Some(LIMIT), Some(LIMIT)).await;
    let started = Instant::now();
    let files: Vec<PathBuf> = (0..3)
        .map(|n| desk.file(&format!("{n}.bin"), &noise(MIB, n)))
        .collect();
    let mut ids = vec![];
    for file in files {
        ids.push(desk.send(phone.id, None, vec![file]).await);
    }
    for id in &ids {
        desk.until_state(id, TransferState::Sent).await;
    }
    let took = started.elapsed().as_secs_f64();
    assert!(took > 2.5, "3 MiB went up in {took} s");

    let started = Instant::now();
    let parcel = phone.pack(&desk, None, &[("a.bin", &noise(3 * MIB, 4))]);
    phone.send(&parcel);
    desk.until_state(&parcel.id, TransferState::Delivered).await;
    let took = started.elapsed().as_secs_f64();
    assert!(took > 2.5, "3 MiB came down in {took} s");

    // Far more than it takes to see how fast it goes.
    let parcel = phone.pack(&desk, None, &[("b.bin", &noise(20 * MIB, 5))]);
    phone.send(&parcel);
    let moving = desk
        .until_transfer(&parcel.id, "how fast it goes", |t| {
            t.bytes_per_second.is_some() && t.seconds_left.is_some()
        })
        .await;
    assert_eq!(moving.stage, Some(Stage::Moving));
    assert!(moving.bytes_per_second < Some(LIMIT * 3 / 2), "{moving:#?}");

    // As it was this would take twenty minutes.
    limit(&desk, Some(plop_core::LOWEST_LIMIT), None).await;
    desk.until_state(&parcel.id, TransferState::Delivered).await;
    let file = desk.file("b.bin", &noise(40 * MIB, 5));
    let id = desk.send(phone.id, None, vec![file]).await;
    desk.until_transfer(&id, "moving", |t| t.done_bytes > 0)
        .await;
    limit(&desk, None, None).await;
    desk.until_state(&id, TransferState::Sent).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_small_send_overtakes_a_large_one() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    // Nothing of the large one gets through, and all its places are taken.
    hold_chunks_from(&server, 0);
    let large = desk.file("large.bin", &noise(24 * MIB, 6));
    let large = desk.send(phone.id, None, vec![large]).await;
    until(|| chunk_requests(&server, &large) == 5).await;
    let held = format!("PUT transfers/{large}/");
    server.judge(move |request| match request.starts_with(&held) {
        true => FOREVER,
        false => Verdict::Pass,
    });
    let small = desk.file("small.bin", &noise(MIB / 2, 7));
    let small = desk.send(phone.id, None, vec![small]).await;
    desk.until_state(&small, TransferState::Sent).await;
    assert!(server.stored(&large).is_empty());
}

/// The server may ask to wait for an hour. Whoever doesn't want to can try again at once.
#[tokio::test(flavor = "multi_thread")]
async fn trying_again_ends_a_wait_the_server_asked_for() {
    for code in ["rate_limited", "buffer_full"] {
        let (server, mut desk) = start().await;
        let phone = Phone::new(&server, &mut desk).await;
        let mut is_first = true;
        server.judge(move |request| {
            match request.starts_with("PUT") && std::mem::take(&mut is_first) {
                true => Verdict::RefuseFor(429, code, 3600),
                false => Verdict::Pass,
            }
        });
        let file = desk.file("a.txt", b"small");
        let id = desk.send(phone.id, None, vec![file]).await;
        until(|| server.count("PUT") == 1).await;
        // The refusal may still be on its way when it's tried again first.
        loop {
            desk.run(Command::Retry { transfer: id }).await;
            let sent = desk.until_state(&id, TransferState::Sent);
            if tokio::time::timeout(Duration::from_millis(100), sent)
                .await
                .is_ok()
            {
                break;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_file_says_how_far_it_is_and_what_compression_saved() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let text = b"the same again and again. ".repeat(120_000);
    let files = vec![
        desk.file("notes.txt", &text),
        // Compressed already, says its name, so nobody tries.
        desk.file("photo.jpg", &text),
        desk.file("last.bin", &noise(5 * MIB, 8)),
    ];
    let mut failed = false;
    server.judge(move |request| {
        if request.ends_with("/chunks/3") {
            return FOREVER;
        }
        if request.ends_with("/chunks/1") && !failed {
            failed = true;
            return Verdict::RefuseFor(429, "buffer_full", 0);
        }
        Verdict::Pass
    });
    let id = desk.send(phone.id, None, files).await;
    let size = text.len() as u64;
    until(|| server.stored(&id).len() == 3).await;
    // The last chunk may count too, as far as this PC's own buffers took it.
    let moving = desk
        .until_transfer(&id, "most of it", |t| {
            t.done_bytes >= 2 * size + 4 * MIB as u64 && t.saved_bytes > 0
        })
        .await;
    assert_eq!(moving.files[0].done_bytes, size);
    assert_eq!(moving.files[1].done_bytes, size);
    let sum: u64 = moving.files.iter().map(|f| f.done_bytes).sum();
    assert_eq!(moving.done_bytes, sum);
    // It was only asked to wait for one of them.
    assert_eq!(moving.retries, 0);
    assert_eq!(moving.route, Some(TransferRoute::Server));
    let stored = server.stored(&id);
    assert!((stored[0].1.len() as u64) < size / 10);
    assert_eq!(stored[1].1.len() as u64, size + 29);
    assert_eq!(moving.saved_bytes, size + 29 - stored[0].1.len() as u64);

    // What Plop knew of it is still there after a restart, and once it's over.
    pause(&server, &mut desk, &id).await;
    server.stop_judging();
    desk.stop();
    desk.start();
    desk.run(Command::Resume { transfer: id }).await;
    desk.until_state(&id, TransferState::Sent).await;
    phone.sign_for(&id, Outcome::Delivered);
    let done = desk.until_state(&id, TransferState::Delivered).await;
    assert!(done.files.iter().all(|f| f.done_bytes == f.size));
    let details = desk.engine().item(id).await.unwrap().unwrap();
    assert_eq!(details.route, Some(TransferRoute::Server));
    assert!(details.saved_bytes >= moving.saved_bytes);
}

#[tokio::test(flavor = "multi_thread")]
async fn trouble_is_shown_as_waiting() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.judge(|request| match request.starts_with("PUT") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    let file = desk.file("a.txt", b"small");
    let id = desk.send(phone.id, None, vec![file]).await;
    let waiting = desk
        .until_transfer(&id, "trouble", |t| t.trouble.is_some())
        .await;
    assert_eq!(waiting.trouble, Some(Trouble::ServerBusy));
    assert_eq!(waiting.stage, Some(Stage::Waiting));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_without_room_on_the_server_holds_up_no_other() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let mut full = None;
    server.judge(move |request| {
        let Some((transfer, _)) = request.split_once("/chunks/") else {
            return Verdict::Pass;
        };
        if !request.starts_with("PUT") {
            return Verdict::Pass;
        }
        match full.get_or_insert(transfer.to_owned()) == transfer {
            true => Verdict::RefuseFor(429, "buffer_full", 3600),
            false => Verdict::Pass,
        }
    });
    let large = desk.file("large.bin", &noise(24 * MIB, 9));
    let stuck = desk.send(phone.id, None, vec![large.clone()]).await;
    until(|| chunk_requests(&server, &stuck) == 6).await;
    let waiting = desk
        .until_transfer(&stuck, "waiting", |t| t.stage == Some(Stage::Waiting))
        .await;
    assert_eq!(waiting.trouble, None);
    let other = desk.send(phone.id, None, vec![large]).await;
    desk.until_state(&other, TransferState::Sent).await;
}
