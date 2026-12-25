//! Sending, against a server and destinations that don't always behave.

mod common;

use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{Desk, Phone, noise, until};
use plop_core::{Command, Id, Notice, ProblemKind, Reply, Snapshot, TransferState, Trouble};
use plop_fake::{FakeServer, Policy, Verdict};
use plop_protocol::{Identity, Outcome, Statement, StatementKind};
use serde_json::json;

const MIB: usize = 1 << 20;

fn say(to: Id, text: &str) -> Command {
    Command::Send {
        to,
        text: Some(text.into()),
        tags: vec![],
        files: vec![],
    }
}

async fn start() -> (FakeServer, Desk) {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    (server, desk)
}

#[tokio::test(flavor = "multi_thread")]
async fn files_and_text_arrive_and_are_signed_for() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let photo = noise(9 * MIB + 5, 1);
    let log = b"the same line again\n".repeat(400_000);
    let files = vec![
        desk.file("photo.jpg", &photo),
        desk.file("empty.txt", b""),
        desk.file("app.log", &log),
    ];
    let id = desk.send(phone.id, Some("look"), files).await;
    let sent = desk.until_state(&id, TransferState::Sent).await;
    assert_eq!(sent.done_bytes, sent.total_bytes);

    let (manifest, contents) = phone.unpack(&id);
    assert_eq!(manifest.text.as_deref(), Some("look"));
    let names: Vec<&str> = manifest.files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["photo.jpg", "empty.txt", "app.log"]);
    assert_eq!(contents, [photo.clone(), vec![], log]);
    let sizes: Vec<usize> = server.stored(&id).iter().map(|(_, c)| c.len()).collect();
    assert!(sizes[..2] == [4 * MIB + 29; 2], "a photo isn't compressed");
    assert!(sizes[3..].iter().all(|s| *s < MIB / 10), "a log is");

    phone.sign_for(&id, Outcome::Delivered);
    desk.until_state(&id, TransferState::Delivered).await;
    desk.until_notice("a notice", |n| *n == Notice::Delivered { transfer: id })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_sends_only_what_is_missing() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(20 * MIB, 2);
    let file = desk.file("a.bin", &content);
    // The third and later chunks never get through before the restart.
    server.judge(|request| {
        let blocked = [2, 3, 4].map(|n| format!("/chunks/{n}"));
        match request.starts_with("PUT") && blocked.iter().any(|b| request.ends_with(b)) {
            true => Verdict::Refuse(503, "unavailable"),
            false => Verdict::Pass,
        }
    });
    let id = desk.send(phone.id, None, vec![file]).await;
    until(|| server.stored(&id).len() == 2).await;
    desk.stop();
    server.stop_judging();
    let uploads = |n| server.count(&format!("PUT transfers/{id}/chunks/{n}"));
    let before = [uploads(0), uploads(1)];
    desk.start();
    desk.until_state(&id, TransferState::Sent).await;
    assert_eq!([uploads(0), uploads(1)], before);
    assert_eq!(phone.unpack(&id).1, [content]);
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_answers_repeat_the_same_transfer() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let mut lost = vec![];
    server.judge(move |request| {
        let kind = match request {
            r if r.starts_with("POST transfers/") => "complete",
            r if r.starts_with("POST transfers") => "create",
            r if r.starts_with("PUT transfers") => "chunk",
            _ => return Verdict::Pass,
        };
        if lost.contains(&kind) {
            return Verdict::Pass;
        }
        lost.push(kind);
        Verdict::LoseAnswer
    });
    let content = noise(5 * MIB, 3);
    let file = desk.file("a.bin", &content);
    let id = desk.send(phone.id, Some("once"), vec![file]).await;
    desk.until_state(&id, TransferState::Sent).await;
    assert_eq!(phone.unpack(&id).1, [content]);
    assert!(server.count("POST transfers") >= 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_busy_server_is_waited_for() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let mut refused = 0;
    server.judge(move |request| {
        if request.starts_with("PUT") && refused < 5 {
            refused += 1;
            return Verdict::RefuseFor(429, "buffer_full", 0);
        }
        Verdict::Pass
    });
    let content = noise(12 * MIB, 4);
    let file = desk.file("a.bin", &content);
    let id = desk.send(phone.id, None, vec![file]).await;
    desk.until_state(&id, TransferState::Sent).await;
    assert_eq!(phone.unpack(&id).1, [content]);

    server.judge(|request| match request {
        "POST transfers" => Verdict::Refuse(429, "quota_full"),
        _ => Verdict::Pass,
    });
    let id = desk.send(phone.id, Some("later"), vec![]).await;
    let waiting = desk
        .until_transfer(&id, "trouble", |t| t.trouble.is_some())
        .await;
    assert_eq!(waiting.trouble, Some(Trouble::QuotaFull));
    server.stop_judging();
    desk.until_state(&id, TransferState::Sent).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn many_transfers_share_the_uploads_the_server_allows() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.judge(|request| match request {
        put if put.starts_with("PUT") => Verdict::Delay(Duration::from_millis(100)),
        _ => Verdict::Pass,
    });
    let files: Vec<_> = (0..8)
        .map(|n| desk.file(&format!("{n}.txt"), b"small"))
        .collect();
    let mut sent = vec![];
    for _ in 0..4 {
        sent.push(desk.send(phone.id, None, files.clone()).await);
    }
    for id in sent {
        desk.until_state(&id, TransferState::Sent).await;
    }
    // One more than needed would have been refused and sent again.
    assert_eq!(server.count("PUT"), 4 * 8);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_limited_rate_is_waited_out_however_often_it_happens() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let mut asked = 0;
    server.judge(move |request| {
        if request.starts_with("GET") {
            return Verdict::Pass;
        }
        asked += 1;
        // Creating is refused first, then the upload, then completing.
        match asked {
            11 | 22 | 33.. => Verdict::Pass,
            _ => Verdict::RefuseFor(429, "rate_limited", 0),
        }
    });
    let file = desk.file("a.txt", b"small");
    let id = desk.send(phone.id, None, vec![file]).await;
    desk.until_state(&id, TransferState::Sent).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_says_right_away_isnt_flooded() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    for refused in ["POST transfers", "PUT"] {
        server.judge(move |request| match request.starts_with(refused) {
            true => Verdict::RefuseFor(429, "rate_limited", 0),
            false => Verdict::Pass,
        });
        let before = server.count(refused);
        let file = desk.file("a.txt", b"small");
        let id = desk.send(phone.id, None, vec![file]).await;
        until(|| server.count(refused) >= before + 2).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let asked = server.count(refused) - before;
        assert!(asked < 12, "{refused}: {asked}");
        server.stop_judging();
        desk.until_state(&id, TransferState::Sent).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delivery_without_the_destinations_signature_isnt_believed() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let id = desk.send(phone.id, Some("hello"), vec![]).await;
    desk.until_state(&id, TransferState::Sent).await;
    server.end_transfer(&id, "delivered", None);
    let doubted = desk
        .until_transfer(&id, "doubt", |t| t.trouble.is_some())
        .await;
    assert_eq!(doubted.trouble, Some(Trouble::UnverifiedReceipt));
    assert_eq!(doubted.state, TransferState::Sent);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delivery_with_the_wrong_signature_isnt_believed() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let stranger = Identity::generate();
    let mut sent = vec![];
    for _ in 0..3 {
        let id = desk.send(phone.id, Some("hello"), vec![]).await;
        desk.until_state(&id, TransferState::Sent).await;
        sent.push(id);
    }
    let (delivered, declined) = (Outcome::Delivered, Outcome::Declined);
    let wrong = [
        (
            "someone else's",
            phone.receipt_by(&stranger, &sent[0], delivered),
        ),
        (
            "for a no",
            phone.receipt_by(&phone.identity, &sent[1], declined),
        ),
        (
            "for another one",
            phone.receipt_by(&phone.identity, &sent[0], delivered),
        ),
    ];
    for (id, (whose, receipt)) in sent.iter().zip(wrong) {
        server.claim_delivery(id, receipt);
        let doubted = desk
            .until_transfer(id, whose, |t| t.trouble.is_some() || t.state.is_finished())
            .await;
        assert_eq!(doubted.trouble, Some(Trouble::UnverifiedReceipt), "{whose}");
        assert_eq!(doubted.state, TransferState::Sent, "{whose}");
    }
    assert!(
        !desk
            .notices
            .iter()
            .any(|n| matches!(n, Notice::Delivered { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_or_missing_file_isnt_sent_as_if_nothing_happened() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let blocked = |request: &str| match request.starts_with("PUT") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    };
    server.judge(blocked);
    let file = desk.file("a.txt", b"before");
    let id = desk.send(phone.id, None, vec![file.clone()]).await;
    until(|| server.count("PUT") > 0).await;
    std::fs::write(&file, b"afterwards").unwrap();
    let failed = desk.until_state(&id, TransferState::Failed).await;
    assert_eq!(failed.reason.as_deref(), Some("file_changed"));
    until(|| server.transfer(&id).unwrap()["state"] == "canceled").await;

    let file = desk.file("b.txt", b"content");
    let id = desk.send(phone.id, None, vec![file.clone()]).await;
    until(|| server.count(&format!("PUT transfers/{id}")) > 0).await;
    let away = desk.folder.0.join("away.txt");
    std::fs::rename(&file, &away).unwrap();
    let missing = Trouble::FileMissing { path: file.clone() };
    desk.until_transfer(&id, "trouble", |t| t.trouble.as_ref() == Some(&missing))
        .await;
    std::fs::rename(&away, &file).unwrap();
    server.stop_judging();
    desk.until_state(&id, TransferState::Sent).await;
    assert_eq!(phone.unpack(&id).1, [b"content"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_keeps_the_size_is_noticed() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    // Blocked before anything was read, only the time tells. Afterwards, the content does.
    for (blocked, keeps_time) in [("POST transfers", false), ("PUT", true)] {
        server.judge(move |request| match request.starts_with(blocked) {
            true => Verdict::Refuse(503, "unavailable"),
            false => Verdict::Pass,
        });
        let file = desk.file("a.txt", b"before");
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        let before = server.count(blocked);
        let id = desk.send(phone.id, None, vec![file.clone()]).await;
        until(|| server.count(blocked) > before).await;
        std::fs::write(&file, b"behind").unwrap();
        let time = match keeps_time {
            true => time,
            false => time + Duration::from_secs(10),
        };
        let changed = std::fs::File::options().write(true).open(&file).unwrap();
        changed.set_modified(time).unwrap();
        drop(changed);
        server.stop_judging();
        let failed = desk
            .until_transfer(&id, "its end", |t| t.state != TransferState::Sending)
            .await;
        assert_eq!(failed.state, TransferState::Failed, "{blocked}");
        assert_eq!(failed.reason.as_deref(), Some("file_changed"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chunk_the_server_claims_to_have_is_sent_unless_it_was_read_here() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.judge(|request| match request.starts_with("GET transfers/") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    let file = desk.file("a.bin", &noise(5 * MIB, 11));
    let id = desk.send(phone.id, None, vec![file]).await;
    until(|| server.count("GET transfers/") > 0).await;
    server.put_chunk(&id, 0, vec![0; 100]);
    server.stop_judging();
    desk.until_state(&id, TransferState::Sent).await;
    assert_eq!(server.count(&format!("PUT transfers/{id}/chunks/0")), 1);
}

/// Five chunks at once would each take longer than the server allows, and start over forever.
#[tokio::test(flavor = "multi_thread")]
async fn a_send_gets_through_on_a_slow_line() {
    for size in [24 * MIB, 8 * MIB] {
        let (server, mut desk) = start().await;
        let phone = Phone::new(&server, &mut desk).await;
        let content = noise(size, 12);
        // A second for each chunk that comes alone, of which it has three and a half. Small sends
        // of the same person share the line.
        server.slow_down(4 * MIB as u64, Duration::from_millis(3500));
        let mut ids = vec![];
        for n in 0..(24 * MIB / size) {
            let file = desk.file(&format!("{n}.bin"), &content);
            ids.push(desk.send(phone.id, None, vec![file]).await);
        }
        for id in ids {
            let sent = desk.until_state(&id, TransferState::Sent).await;
            assert_eq!(phone.unpack(&id).1[0], content);
            // Those five were all cut off.
            assert!(size < 24 * MIB || sent.retries > 0);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_destination_revoked_midway_gets_nothing_more() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.judge(|request| match request.starts_with("PUT") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    let file = desk.file("a.txt", b"private");
    let id = desk.send(phone.id, None, vec![file]).await;
    until(|| server.count("PUT") > 0).await;
    desk.run(Command::Revoke {
        device: phone.id,
        keep: vec![],
        remove: vec![],
        keep_received: false,
    })
    .await;
    let failed = desk.until_state(&id, TransferState::Failed).await;
    assert_eq!(failed.reason.as_deref(), Some("destination_revoked"));
    server.stop_judging();
    assert_eq!(server.stored(&id), []);

    let again = desk.engine().run(Command::SendAgain { transfer: id }).await;
    assert_eq!(again.unwrap_err().kind, ProblemKind::Refused);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_stops_when_its_destination_isnt_trusted_any_more() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.judge(|request| match request.starts_with("PUT") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    let file = desk.file("a.txt", b"private");
    let id = desk.send(phone.id, None, vec![file]).await;
    until(|| server.count("PUT") > 0).await;
    // The server passes the revocation on, but would still take everything.
    let revocation = Statement::sign(
        &desk.identity(),
        StatementKind::Revocation,
        &phone.account,
        phone.id,
        2,
    );
    server.alter_devices(move |answer| {
        let statements = answer["statements"].as_array_mut().unwrap();
        statements.push(serde_json::to_value(&revocation).unwrap());
    });
    server.tell(&phone.desk, json!({"type": "devices"}));
    let trusted = |s: &Snapshot| s.devices.iter().any(|d| d.id == phone.id && d.trusted);
    desk.until("the revocation", |s| !trusted(s)).await;
    server.stop_judging();
    let failed = desk
        .until_transfer(&id, "its end", |t| t.state != TransferState::Sending)
        .await;
    assert_eq!(failed.state, TransferState::Failed);
    assert_eq!(failed.reason.as_deref(), Some("destination_revoked"));
    assert_eq!(server.stored(&id), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_sent_to_a_device_that_cant_receive() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.alter_devices(|answer| {
        for device in answer["devices"].as_array_mut().unwrap() {
            device["capabilities"]["receive"] = json!(false);
        }
    });
    server.tell(&phone.desk, json!({"type": "devices"}));
    let able = |s: &Snapshot| s.devices.iter().any(|d| d.id == phone.id && d.can_receive);
    desk.until("the change", |s| !able(s)).await;
    let refused = desk.engine().run(say(phone.id, "hello")).await.unwrap_err();
    assert!(refused.message.contains("can't receive"), "{refused}");
    assert_eq!(server.count("POST transfers"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_key_seals_the_transfer_again() {
    let (server, mut desk) = start().await;
    let mut phone = Phone::new(&server, &mut desk).await;
    // The phone replaces its key, and the desk hasn't heard yet.
    let signing = *phone.identity.signing_secret();
    phone.identity = Identity::from_secrets(&signing, &[9; 32], 2).unwrap();
    let keys = phone.identity.statement(&phone.account);
    server.replace_keys(&phone.account, &phone.id, keys);
    let id = desk.send(phone.id, Some("to the new key"), vec![]).await;
    desk.until_state(&id, TransferState::Sent).await;
    assert_eq!(server.transfer(&id).unwrap()["key_no"], 2);
    let (manifest, _) = phone.unpack(&id);
    assert_eq!(manifest.text.as_deref(), Some("to the new key"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_swapped_key_is_noticed_and_nothing_is_sent() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    // Another key under the same number: only someone in between would do that.
    let signing = *phone.identity.signing_secret();
    let other = Identity::from_secrets(&signing, &[9; 32], 1).unwrap();
    server.replace_keys(&phone.account, &phone.id, other.statement(&phone.account));
    server.tell(&phone.desk, json!({"type": "devices"}));
    desk.until("the mark", |s| {
        s.devices.iter().any(|d| d.id == phone.id && d.keys_refused)
    })
    .await;
    let send = Command::Send {
        to: phone.id,
        text: Some("secret".into()),
        tags: vec![],
        files: vec![],
    };
    let refused = desk.engine().run(send).await.unwrap_err();
    assert_eq!(refused.kind, ProblemKind::Refused);
}

#[tokio::test(flavor = "multi_thread")]
async fn canceling_and_declining_end_a_transfer() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let id = desk.send(phone.id, Some("never mind"), vec![]).await;
    desk.until_state(&id, TransferState::Sent).await;
    desk.run(Command::Cancel { transfer: id }).await;
    desk.until_state(&id, TransferState::Canceled).await;
    until(|| server.transfer(&id).unwrap()["state"] == "canceled").await;

    // It had been saved before it was canceled: the signature decides.
    phone.sign_for(&id, Outcome::Delivered);
    desk.until_state(&id, TransferState::Delivered).await;

    let id = desk.send(phone.id, Some("no thanks"), vec![]).await;
    desk.until_state(&id, TransferState::Sent).await;
    phone.sign_for(&id, Outcome::Declined);
    desk.until_state(&id, TransferState::Declined).await;

    let Reply::Sending(again) = desk.run(Command::SendAgain { transfer: id }).await else {
        panic!("it wasn't sent again");
    };
    desk.until_state(&again, TransferState::Sent).await;
    assert_eq!(phone.unpack(&again).0.text.as_deref(), Some("no thanks"));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_what_can_be_sent_is_accepted() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let stranger = Phone::stranger(&server, &mut desk).await;
    server.tell(&phone.desk, json!({"type": "devices"}));
    desk.until("the stranger", |s| s.devices.len() == 3).await;
    let file = desk.file("a.txt", b"a");
    let folder = desk.folder.0.clone();
    let nowhere = folder.join("missing.txt");
    let me = desk.account().1;
    for (to, text, files) in [
        (stranger.id, Some("hello"), vec![]),
        (me, Some("hello"), vec![]),
        (phone.id, None, vec![]),
        (phone.id, Some(""), vec![]),
        (phone.id, None, vec![folder]),
        (phone.id, None, vec![file.clone(), nowhere]),
        (phone.id, None, vec![file; 1001]),
        (phone.id, Some(&*"x".repeat((256 << 10) + 1)), vec![]),
    ] {
        let send = Command::Send {
            to,
            text: text.map(str::to_owned),
            tags: vec![],
            files,
        };
        assert!(desk.engine().run(send).await.is_err());
    }
    assert_eq!(desk.snapshot().transfers, []);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_desks_send_to_each_other() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    common::join_by_link(&mut one, &mut two).await;
    let content = noise(30 * MIB, 5);
    let file = one.file("big.bin", &content);
    let to = two.account().1;
    let id = one.send(to, Some("from one to two"), vec![file]).await;
    let received = two.until_state(&id, TransferState::Delivered).await;
    let folder = received.folder.unwrap();
    assert!(std::fs::read(folder.join("big.bin")).unwrap() == content);
    one.until_state(&id, TransferState::Delivered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delivery_nobody_heard_of_is_found_out() {
    let server = FakeServer::start().await;
    let mut desk = Desk::with(|o| o.timing.ask_again = Duration::from_millis(200));
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let id = desk.send(phone.id, Some("hello"), vec![]).await;
    desk.until_state(&id, TransferState::Sent).await;
    // Once it's asked right after sending, nothing but time makes it ask again.
    until(|| server.count(&format!("GET transfers/{id}")) >= 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    server.go_silent(true);
    phone.sign_for(&id, Outcome::Delivered);
    desk.until_state(&id, TransferState::Delivered).await;

    // With nothing waiting, nothing is asked, once what was on its way is over.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let asked = server.log().len();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(server.log().len(), asked);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_big_send_goes_on_after_both_ends_were_interrupted() {
    let server = FakeServer::start().await;
    // Everything goes through the server here.
    server.connect_devices(false);
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    common::join_by_link(&mut one, &mut two).await;
    let content = noise(105 * MIB, 6);
    let file = one.file("big.bin", &content);
    let to = two.account().1;
    // Slow enough to be caught in the middle.
    server.judge(|request| match request.contains("/chunks/") {
        true => Verdict::Delay(Duration::from_millis(40)),
        false => Verdict::Pass,
    });
    let id = one.send(to, None, vec![file]).await;
    let halfway = |s: &plop_core::Transfer| s.done_bytes > s.total_bytes / 3;
    one.until_transfer(&id, "a third", halfway).await;
    one.stop();
    two.stop();
    server.cut_events();
    let first = server.count("PUT");
    assert!(first < 27, "it was over already");
    one.start();
    two.start();
    let received = two.until_state(&id, TransferState::Delivered).await;
    let folder = received.folder.unwrap();
    assert!(std::fs::read(folder.join("big.bin")).unwrap() == content);
    let sent = one.until_state(&id, TransferState::Delivered).await;
    assert_eq!(sent.done_bytes, sent.total_bytes);
    let sent_twice = server.count("PUT") - 27;
    assert!(sent_twice <= 8, "{sent_twice} chunks were sent twice");

    // The smallest one goes through as well.
    let file = one.file("tiny.txt", b"x");
    let id = one.send(to, None, vec![file]).await;
    let received = two.until_state(&id, TransferState::Delivered).await;
    let folder = received.folder.unwrap();
    assert_eq!(std::fs::read(folder.join("tiny.txt")).unwrap(), b"x");
    one.until_state(&id, TransferState::Delivered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_says_until_when() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let id = desk.send(phone.id, Some("hello"), vec![]).await;
    let day = 24 * 3600;
    let waiting = desk
        .until_transfer(&id, "a time", |t| t.expires_at.is_some())
        .await;
    assert_eq!(waiting.state, TransferState::Sent);
    let left = waiting.expires_at.unwrap() - waiting.added_at;
    assert!((day - 1..day + 60).contains(&left), "{left}");

    server.set_policy(Policy::vault());
    let id = desk.send(phone.id, Some("hello"), vec![]).await;
    let waiting = desk.until_state(&id, TransferState::Sent).await;
    assert_eq!(waiting.expires_at, None, "until it's delivered");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_keeps_nothing_needs_the_destination_online() {
    let server = FakeServer::start().await;
    server.set_policy(Policy::relay());
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    common::join_by_link(&mut one, &mut two).await;
    let to = two.account().1;
    one.until("the policy", |s| s.sending.needs_online).await;
    let online = move |online| {
        move |s: &plop_core::Snapshot| s.devices.iter().any(|d| d.id == to && d.online == online)
    };
    one.until("the other PC", online(true)).await;
    let id = one.send(to, Some("hello"), vec![]).await;
    one.until_state(&id, TransferState::Delivered).await;

    two.stop();
    one.until("its going", online(false)).await;
    let send = Command::Send {
        to,
        text: Some("hello".into()),
        tags: vec![],
        files: vec![],
    };
    let refused = one.engine().run(send).await.unwrap_err();
    assert!(refused.message.contains("offline"), "{refused}");
    assert_eq!(one.snapshot().transfers.len(), 1, "nothing was recorded");
}

#[tokio::test(flavor = "multi_thread")]
async fn more_than_the_account_allows_is_refused_before_sending() {
    let server = FakeServer::start().await;
    server.set_policy(Policy {
        max_transfer_bytes: 2 << 20,
        ..Policy::queue()
    });
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    desk.until("the limit", |s| s.sending.most_bytes == Some(2 << 20))
        .await;
    // It fits by itself, but not with what sealing adds.
    let file = desk.file("exact.bin", &noise(2 * MIB, 7));
    let send = Command::Send {
        to: phone.id,
        text: None,
        tags: vec![],
        files: vec![file],
    };
    let refused = desk.engine().run(send).await.unwrap_err();
    assert_eq!(refused.kind, ProblemKind::Refused);
    assert!(refused.message.contains("2 MB"), "{refused}");
    assert_eq!(server.count("POST transfers"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_can_never_wait_on_the_server_is_refused_before_sending() {
    let server = FakeServer::start().await;
    let little = |policy| Policy {
        pending_bytes: 2 << 20,
        ..policy
    };
    server.set_policy(little(Policy::queue()));
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    desk.until("the limit", |s| s.sending.most_bytes == Some(2 << 20))
        .await;
    let large = desk.file("large.bin", &noise(2 * MIB, 7));
    let small = desk.file("small.bin", &noise(3 * MIB / 2, 8));
    let send = |file: &PathBuf| Command::Send {
        to: phone.id,
        text: None,
        tags: vec![],
        files: vec![file.clone()],
    };
    let refused = desk.engine().run(send(&large)).await.unwrap_err();
    assert_eq!(refused.kind, ProblemKind::Refused);
    assert!(refused.message.contains("allows 2 MB"), "{refused}");
    assert_eq!(server.count("POST transfers"), 0);

    // Each of these fits, but they don't fit together.
    let first = desk.send(phone.id, None, vec![small.clone()]).await;
    desk.until_state(&first, TransferState::Sent).await;
    let second = desk.send(phone.id, None, vec![small]).await;
    let waiting = desk
        .until_transfer(&second, "room", |t| t.trouble.is_some())
        .await;
    assert_eq!(waiting.trouble, Some(Trouble::QuotaFull));
    phone.sign_for(&first, Outcome::Delivered);
    desk.until_state(&second, TransferState::Sent).await;

    // Nothing waits on a server that only passes things on.
    server.set_policy(little(Policy::relay()));
    server.tell(&phone.desk, json!({"type": "account"}));
    desk.until("the other limit", |s| {
        s.sending.most_bytes == Some(10 << 30)
    })
    .await;
}

/// Lets the server give up unfinished uploads quickly.
fn impatient(open_idle: Duration) -> Policy {
    Policy {
        open_idle,
        ..Policy::queue()
    }
}

fn is_expired(server: &FakeServer, id: &Id) -> bool {
    let transfer = server.transfer(id);
    transfer.is_some_and(|t| t["state"] == "expired")
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_that_ran_out_of_time_starts_again_by_itself() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.judge(|request| match request.ends_with("/chunks/1") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    let content = noise(5 * MIB, 12);
    let file = desk.file("a.bin", &content);
    let old = desk.send(phone.id, Some("look"), vec![file]).await;
    until(|| server.stored(&old).len() == 1).await;
    let added_at = desk.snapshot().transfers[0].added_at;
    desk.stop();
    server.end_transfer(&old, "expired", None);
    server.stop_judging();
    desk.start();

    let sent = |s: &Snapshot| s.transfers.iter().all(|t| t.state == TransferState::Sent);
    let snapshot = desk.until("sending it again", sent).await;
    let [new] = &snapshot.transfers[..] else {
        panic!("it's in the list once: {:#?}", snapshot.transfers);
    };
    assert_ne!(new.id, old);
    assert_eq!(new.added_at, added_at);
    let (manifest, contents) = phone.unpack(&new.id);
    assert_eq!(manifest.text.as_deref(), Some("look"));
    assert_eq!(contents, [content]);
    let trailer = &server.transfer(&old).unwrap()["sealed_trailer"];
    assert!(trailer.is_null(), "nobody can finish receiving the old one");

    let new = new.id;
    phone.sign_for(&new, Outcome::Delivered);
    desk.until_state(&new, TransferState::Delivered).await;
    desk.until_notice("a notice", |n| *n == Notice::Delivered { transfer: new })
        .await;
    assert!(
        !desk
            .notices
            .iter()
            .any(|n| matches!(n, Notice::Failed { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_destination_could_have_received_never_starts_again() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.set_policy(Policy {
        hold_seconds: Some(1),
        ..Policy::queue()
    });
    let mut is_complete = false;
    server.judge(move |request| {
        if request.ends_with("/complete") && !is_complete {
            is_complete = true;
            return Verdict::LoseAnswer;
        }
        match is_complete {
            true => Verdict::Refuse(503, "unavailable"),
            false => Verdict::Pass,
        }
    });
    let id = desk.send(phone.id, Some("once"), vec![]).await;
    until(|| is_expired(&server, &id)).await;
    assert_eq!(desk.snapshot().transfers[0].state, TransferState::Sending);
    server.stop_judging();
    let ended = desk.until_state(&id, TransferState::Expired).await;
    assert_eq!(ended.reason, None);
    assert_eq!(desk.snapshot().transfers.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_starts_again_only_once_its_file_can_be_read() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let file = desk.file("a.txt", b"content");
    let away = desk.folder.0.join("away.txt");
    for is_missing in [true, false] {
        server.judge(|request| match request.starts_with("PUT") {
            true => Verdict::Refuse(503, "unavailable"),
            false => Verdict::Pass,
        });
        let lock = std::fs::File::open(&file).unwrap();
        if !is_missing {
            // It can still be opened, but not read.
            lock.lock().unwrap();
        }
        let old = desk.send(phone.id, None, vec![file.clone()]).await;
        let (trouble, give_back): (_, Box<dyn FnOnce()>) = match is_missing {
            true => {
                drop(lock);
                until(|| server.count("PUT") > 0).await;
                std::fs::rename(&file, &away).unwrap();
                let back = || std::fs::rename(&away, &file).unwrap();
                (Trouble::FileMissing { path: file.clone() }, Box::new(back))
            }
            false => {
                let locked = Trouble::FileLocked { path: file.clone() };
                (locked, Box::new(move || lock.unlock().unwrap()))
            }
        };
        until(|| server.transfer(&old).is_some()).await;
        server.end_transfer(&old, "expired", None);
        server.stop_judging();
        desk.until("the trouble", |s| {
            s.transfers[0].trouble.as_ref() == Some(&trouble)
        })
        .await;
        // Several times as long as Plop waits between two tries.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let waiting = desk.snapshot().transfers.remove(0);
        assert_eq!((waiting.id, waiting.state), (old, TransferState::Sending));
        assert_eq!(waiting.trouble, Some(trouble));

        give_back();
        let sent = |s: &Snapshot| s.transfers[0].state == TransferState::Sent;
        let new = desk.until("sending it", sent).await.transfers.remove(0);
        assert_ne!(new.id, old);
        assert_eq!(phone.unpack(&new.id).1, [b"content"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_that_never_gets_through_is_given_up_in_the_end() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.set_policy(impatient(Duration::from_millis(100)));
    server.judge(|request| match request.starts_with("PUT") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    let file = desk.file("a.txt", b"content");
    desk.send(phone.id, None, vec![file]).await;
    let over = |s: &Snapshot| s.transfers[0].state.is_finished();
    let ended = desk.until("its end", over).await.transfers.remove(0);
    assert_eq!(ended.state, TransferState::Expired);
    assert_eq!(ended.reason.as_deref(), Some("never_uploaded"));
    assert_eq!(desk.snapshot().transfers.len(), 1);
}

/// Takes away, or gives back, everyone's right to read a file.
fn forbid(file: &Path, forbidden: bool) {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let everyone = "*S-1-1-0";
    let mut change = std::process::Command::new("icacls");
    change.arg(file).creation_flags(CREATE_NO_WINDOW);
    match forbidden {
        true => change.args(["/deny", &format!("{everyone}:(RD)")]),
        false => change.args(["/remove:d", everyone]),
    };
    assert!(change.output().unwrap().status.success());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_windows_keeps_from_plop_is_named_before_and_while_sending() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let file = desk.file("secret.txt", b"secret");
    let send = Command::Send {
        to: phone.id,
        text: None,
        tags: vec![],
        files: vec![file.clone()],
    };
    forbid(&file, true);
    let refused = desk.engine().run(send).await.unwrap_err();
    assert!(refused.message.contains("doesn't let Plop"), "{refused}");
    assert_eq!(desk.snapshot().transfers, []);

    // One that another program has open is waited for instead.
    forbid(&file, false);
    let open = std::fs::File::options()
        .read(true)
        .share_mode(0)
        .open(&file)
        .unwrap();
    let id = desk.send(phone.id, None, vec![file.clone()]).await;
    let locked = Trouble::FileLocked { path: file.clone() };
    desk.until_transfer(&id, "the lock", |t| t.trouble.as_ref() == Some(&locked))
        .await;
    forbid(&file, true);
    drop(open);
    let forbidden = Trouble::FileForbidden { path: file.clone() };
    desk.until_transfer(&id, "the ban", |t| t.trouble.as_ref() == Some(&forbidden))
        .await;
    forbid(&file, false);
    desk.until_state(&id, TransferState::Sent).await;
    assert_eq!(phone.unpack(&id).1, [b"secret"]);
}
