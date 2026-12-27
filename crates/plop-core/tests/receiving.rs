//! Receiving, against a server and senders that don't always behave.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use common::{CHUNK, Desk, Phone, noise, until};
use plop_core::{Command, Direction, Notice, Query, TransferState, Trouble};
use plop_fake::{FakeServer, Policy, Verdict};
use plop_protocol::{FileEntry, Manifest, Statement, StatementKind, Trailer, sha256};
use serde_json::json;

async fn start() -> (FakeServer, Desk) {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    (server, desk)
}

fn read(folder: &Path, name: &str) -> Vec<u8> {
    std::fs::read(folder.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn files_and_message_arrive_in_a_folder_of_their_own() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let photo = noise(3 * CHUNK as usize + 17, 1);
    let text = b"hello ".repeat(100_000);
    let files: [(&str, &[u8]); 4] = [
        ("photo.jpg", &photo),
        ("notes.txt", &text),
        ("empty.bin", b""),
        ("message.txt", b"a file with the message's name"),
    ];
    let id = phone.send(&phone.pack(&desk, Some("Hallo Lu 👋"), &files));

    let done = desk.until_state(&id, TransferState::Delivered).await;
    let folder = done.folder.unwrap();
    assert_eq!(read(&folder, "photo.jpg"), photo);
    assert_eq!(read(&folder, "notes.txt"), text);
    assert_eq!(read(&folder, "empty.bin"), b"");
    assert_eq!(read(&folder, "message.txt"), "Hallo Lu 👋".as_bytes());
    assert_eq!(
        read(&folder, "message (2).txt"),
        b"a file with the message's name"
    );
    assert_eq!(
        read(&folder, "photo.jpg:Zone.Identifier"),
        b"[ZoneTransfer]\r\nZoneId=3\r\n"
    );
    assert_eq!(done.files[3].path, Some(folder.join("message (2).txt")));
    assert_eq!(
        (done.done_bytes, done.direction),
        (done.total_bytes, Direction::Incoming)
    );
    assert_eq!(done.peer_name, "Phone");

    // Documents\Plop\YYYY\MM\DD\HHMMSS-xxxxxx, the end being the ID's first bytes.
    let inside = folder.strip_prefix(desk.received()).unwrap();
    let parts: Vec<&str> = inside.iter().map(|p| p.to_str().unwrap()).collect();
    assert_eq!(
        parts[..3].iter().map(|p| p.len()).collect::<Vec<_>>(),
        [4, 2, 2]
    );
    let (time, end) = parts[3].split_once('-').unwrap();
    assert!(time.len() == 6 && time.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(
        end,
        id.0[..3]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );

    desk.until_notice("a notice", |n| *n == Notice::Received { transfer: id })
        .await;
    until(|| server.transfer(&id).unwrap()["state"] == "delivered").await;
    assert!(desk.has_no_leftovers());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_alone_is_saved_too() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let id = phone.send(&phone.pack(&desk, Some("just this"), &[]));
    let done = desk.until_state(&id, TransferState::Delivered).await;
    assert_eq!(read(&done.folder.unwrap(), "message.txt"), b"just this");
    assert_eq!(done.text.as_deref(), Some("just this"));
}

#[tokio::test(flavor = "multi_thread")]
async fn chunks_are_fetched_while_the_sender_still_uploads() {
    let (server, mut desk) = start().await;
    server.set_policy(Policy::relay());
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(5 * CHUNK as usize, 2);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, [3, 1]);
    let id = parcel.id;
    desk.until_transfer(&id, "two chunks", |t| t.done_bytes == 2 * CHUNK)
        .await;
    until(|| server.transfer(&id).unwrap()["received"] == 2).await;
    assert_eq!(server.stored(&id), [], "Relay deletes what was reported");
    phone.upload(&parcel, [0, 2, 4]);
    desk.until_transfer(&id, "all chunks", |t| t.done_bytes == 5 * CHUNK)
        .await;
    phone.complete(&parcel);
    let done = desk.until_state(&id, TransferState::Delivered).await;
    assert_eq!(read(&done.folder.unwrap(), "a.bin"), content);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_goes_on_where_it_stopped() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(6 * CHUNK as usize, 3);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, 0..4);
    let id = parcel.id;
    until(|| server.transfer(&id).unwrap()["received"] == 4).await;
    desk.stop();
    let fetched = server.count("GET transfers/") as i64;
    assert!(fetched > 0);

    // Someone damaged one of the pieces while Plop was closed.
    let file = desk.partial(&id).join("a.bin");
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[CHUNK as usize + 5] ^= 1;
    std::fs::write(&file, bytes).unwrap();

    let before = |n| server.count(&format!("GET transfers/{id}/chunks/{n}"));
    let counts = [0, 1, 2, 3].map(before);
    phone.upload(&parcel, 4..6);
    phone.complete(&parcel);
    desk.start();
    let done = desk.until_state(&id, TransferState::Delivered).await;
    assert_eq!(read(&done.folder.unwrap(), "a.bin"), content);
    let again = [0, 1, 2, 3].map(before);
    assert_eq!(again, [counts[0], counts[1] + 1, counts[2], counts[3]]);
}

/// Stops halfway through a file with the message's own name, and returns what it's called after.
async fn message_file_after_a_restart(relay: bool, text: Option<&str>) -> Vec<String> {
    let (server, mut desk) = start().await;
    if relay {
        server.set_policy(Policy::relay());
    }
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(3 * CHUNK as usize, 5);
    let parcel = phone.pack(&desk, text, &[("message.txt", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, [0, 1]);
    let id = parcel.id;
    until(|| server.transfer(&id).unwrap()["received"] == 2).await;
    desk.stop();
    phone.upload(&parcel, [2]);
    phone.complete(&parcel);
    desk.start();
    let done = desk
        .until_transfer(&id, "its end", |t| t.state.is_finished())
        .await;
    assert_eq!(done.state, TransferState::Delivered, "{:?}", done.reason);
    let folder = done.folder.unwrap();
    assert_eq!(read(&folder, &done.files[0].name), content);
    assert_eq!(server.count(&format!("GET transfers/{id}/chunks/0")), 1);
    if let Some(text) = text {
        assert_eq!(read(&folder, "message.txt"), text.as_bytes());
    }
    let files = std::fs::read_dir(folder).unwrap();
    let mut names: Vec<String> = files
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_called_like_the_message_survives_a_restart() {
    for relay in [false, true] {
        assert_eq!(
            message_file_after_a_restart(relay, None).await,
            ["message.txt"]
        );
        assert_eq!(
            message_file_after_a_restart(relay, Some("hi")).await,
            ["message (2).txt", "message.txt"]
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_connections_are_tried_again() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let mut asked = 0;
    server.judge(move |request| {
        asked += usize::from(request.contains("/chunks/"));
        match (request.contains("/chunks/"), asked) {
            (true, 1 | 4) => Verdict::Cut,
            (true, 2) => Verdict::Refuse(503, "unavailable"),
            (true, 3) => Verdict::RefuseFor(429, "rate_limited", 0),
            _ => Verdict::Pass,
        }
    });
    let content = noise(4 * CHUNK as usize, 4);
    let id = phone.send(&phone.pack(&desk, None, &[("a.bin", &content)]));
    let done = desk.until_state(&id, TransferState::Delivered).await;
    assert_eq!(read(&done.folder.unwrap(), "a.bin"), content);
    assert_eq!(done.trouble, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_receipt_is_sent_again_but_nothing_is_saved_twice() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.judge(|request| match request.contains("/receipt") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    let id = phone.send(&phone.pack(&desk, None, &[("a.txt", b"once")]));
    let done = desk.until_state(&id, TransferState::Delivered).await;
    until(|| server.count(&format!("POST transfers/{id}/receipt")) >= 2).await;

    // Plop stops between saving and the receipt, and the server offers the transfer again.
    desk.stop();
    assert_eq!(server.transfer(&id).unwrap()["state"], "ready");
    server.stop_judging();
    desk.start();
    until(|| server.transfer(&id).unwrap()["state"] == "delivered").await;

    let day = done.folder.unwrap().parent().unwrap().to_owned();
    assert_eq!(std::fs::read_dir(day).unwrap().count(), 1);
    assert_eq!(desk.snapshot().transfers.len(), 1);

    // Even an offer after everything ended only gets the receipt again.
    let receipts = server.count(&format!("POST transfers/{id}/receipt"));
    server.tell(
        &phone.desk,
        json!({"type": "transfer", "id": id, "state": "ready"}),
    );
    until(|| server.count(&format!("POST transfers/{id}/receipt")) > receipts).await;
    assert_eq!(desk.snapshot().transfers.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_before_the_move_is_finished_later() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    // The year's folder can't be made while a file has its name.
    std::fs::create_dir_all(desk.received()).unwrap();
    let year = jiff_year();
    let in_the_way = desk.received().join(&year);
    std::fs::write(&in_the_way, b"in the way").unwrap();
    let id = phone.send(&phone.pack(&desk, Some("text"), &[("a.txt", b"content")]));
    let waiting = |t: &plop_core::Transfer| t.state == TransferState::Saving && t.trouble.is_some();
    let stuck = desk.until_transfer(&id, "trouble", waiting).await;
    assert_eq!(stuck.folder, None, "nothing is shown before it's there");
    let decline = desk.engine().run(Command::Decline { transfer: id }).await;
    assert!(decline.is_err(), "it's too late for that");
    desk.stop();
    std::fs::remove_file(&in_the_way).unwrap();
    desk.start();
    let done = desk.until_state(&id, TransferState::Delivered).await;
    let folder = done.folder.unwrap();
    assert_eq!(read(&folder, "a.txt"), b"content");
    assert_eq!(read(&folder, "message.txt"), b"text");
    assert!(desk.has_no_leftovers());
}

fn jiff_year() -> String {
    jiff::ZonedDateTime::now().strftime("%Y").to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn duplicate_offers_are_received_once() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let parcel = phone.pack(&desk, None, &[("a.txt", b"once")]);
    phone.create(&parcel);
    let offer = json!({"type": "transfer", "id": parcel.id, "state": "open"});
    for _ in 0..20 {
        server.tell(&phone.desk, offer.clone());
    }
    phone.upload(&parcel, [0]);
    phone.complete(&parcel);
    for _ in 0..20 {
        server.tell(&phone.desk, offer.clone());
    }
    let done = desk.until_state(&parcel.id, TransferState::Delivered).await;
    until(|| server.transfer(&parcel.id).unwrap()["state"] == "delivered").await;
    let day = done.folder.unwrap().parent().unwrap().to_owned();
    assert_eq!(std::fs::read_dir(day).unwrap().count(), 1);
    let chunk = format!("GET transfers/{}/chunks/0", parcel.id);
    assert_eq!(server.count(&chunk), 1);
}

/// Sends a parcel and expects it to fail for a reason, with nothing left behind.
async fn fails(server: &FakeServer, desk: &mut Desk, parcel: &common::Parcel, reason: &str) {
    let failed = desk.until_state(&parcel.id, TransferState::Failed).await;
    assert_eq!(failed.reason.as_deref(), Some(reason));
    until(|| server.transfer(&parcel.id).unwrap()["state"] == "failed").await;
    let record = server.transfer(&parcel.id).unwrap();
    assert_eq!(
        (record["result"].as_str(), record["reason"].as_str()),
        (Some("failed"), Some(reason))
    );
    assert_eq!(failed.folder, None);
    let left: Vec<_> = std::fs::read_dir(desk.received())
        .into_iter()
        .flatten()
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_moved_and_cut_chunks_are_refused() {
    for attack in ["changed", "moved", "cut", "dropped to nothing"] {
        let (server, mut desk) = start().await;
        let phone = Phone::new(&server, &mut desk).await;
        let content = noise(3 * CHUNK as usize, 5);
        let mut parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
        match attack {
            "changed" => parcel.chunks[1][5000] ^= 1,
            "moved" => parcel.chunks.swap(0, 1),
            "cut" => parcel.chunks[2].truncate(1000),
            _ => parcel.chunks[2].clear(),
        }
        phone.send(&parcel);
        fails(&server, &mut desk, &parcel, "invalid_chunk").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_sizes_and_digests_are_refused() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(2 * CHUNK as usize, 6);

    // A file that got shorter while it was sent.
    let mut manifest = phone.pack(&desk, None, &[("a.bin", &content)]).manifest;
    manifest.files[0].size += 10;
    let short = phone.pack_as(&desk, manifest, &[&[&content[..], &[0; 4]].concat()]);
    phone.send(&short);
    fails(&server, &mut desk, &short, "wrong_size").await;

    let mut wrong = phone.pack(&desk, None, &[("a.bin", &content)]);
    let digests = vec![sha256(b"something else")];
    wrong.trailer = Trailer { v: 1, digests }.seal(&wrong.sealer);
    phone.send(&wrong);
    fails(&server, &mut desk, &wrong, "digest_mismatch").await;

    let mut other = phone.pack(&desk, None, &[("a.bin", &content)]);
    other.trailer = Trailer {
        v: 1,
        digests: vec![],
    }
    .seal(&other.sealer);
    phone.send(&other);
    fails(&server, &mut desk, &other, "invalid_trailer").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_that_cant_be_right_is_refused() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let entry = FileEntry {
        name: "a".into(),
        size: 1,
        media_type: None,
        modified_at: None,
    };
    let manifest = Manifest {
        v: 1,
        created_at: 0,
        text: None,
        tags: vec![],
        chunk_size: 12345,
        files: vec![entry],
    };
    let bad = phone.pack_as(&desk, manifest.clone(), &[]);
    phone.create(&bad);
    fails(&server, &mut desk, &bad, "invalid_manifest").await;

    let manifest = Manifest {
        v: 2,
        chunk_size: CHUNK,
        ..manifest
    };
    let newer = phone.pack_as(&desk, manifest, &[]);
    phone.create(&newer);
    fails(&server, &mut desk, &newer, "unsupported_version").await;

    // The server can't say how many chunks there are either.
    let mut miscounted = phone.pack(&desk, None, &[("a.txt", b"abc")]);
    miscounted.new.chunks = 2;
    phone.create(&miscounted);
    fails(&server, &mut desk, &miscounted, "invalid_manifest").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_names_stay_inside_the_folder() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let files: [(&str, &[u8]); 7] = [
        ("..\\..\\..\\evil.exe", b"0"),
        ("C:\\Windows\\System32\\evil.exe", b"1"),
        ("../evil.exe", b"2"),
        ("NUL", b"3"),
        ("a.txt:hidden.exe", b"4"),
        ("..", b"5"),
        ("photo\u{202e}gpj.exe", b"6"),
    ];
    let id = phone.send(&phone.pack(&desk, None, &files));
    let done = desk.until_state(&id, TransferState::Delivered).await;
    let folder = done.folder.unwrap();
    let names = [
        "evil.exe",
        "evil (2).exe",
        "evil (3).exe",
        "_NUL",
        "a.txt_hidden.exe",
        "file",
        "photo_gpj.exe",
    ];
    for (name, (_, content)) in names.iter().zip(files) {
        assert_eq!(read(&folder, name), content);
    }
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), names.len());
    let shown: Vec<&str> = done.files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(shown, names, "what's shown is what's on disk");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_nobody_approved_is_never_opened() {
    let (server, mut desk) = start().await;
    let stranger = Phone::stranger(&server, &mut desk).await;
    let phone = Phone::new(&server, &mut desk).await;
    let held = stranger.send(&stranger.pack(&desk, Some("click here"), &[("a.exe", b"virus")]));
    let fine = phone.send(&phone.pack(&desk, Some("hello"), &[]));
    desk.until_state(&fine, TransferState::Delivered).await;
    assert_eq!(server.count(&format!("GET transfers/{held}/chunks")), 0);
    assert_eq!(server.count(&format!("POST transfers/{held}")), 0);
    assert_eq!(desk.snapshot().transfers.len(), 1);

    // Once it's approved, what it sent arrives after all.
    server.introduce(&stranger.account, &desk.identity(), &stranger.identity);
    desk.until_state(&held, TransferState::Delivered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_elses_signature_is_refused() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    // The stand-in for a hostile server keeps the phone's transfer but swaps what's sealed in it.
    let genuine = phone.pack(&desk, Some("genuine"), &[]);
    let forged = phone.pack(&desk, Some("forged"), &[]);
    desk.stop();
    phone.create(&genuine);
    server.swap_manifest(&genuine.id, forged.new.sealed_manifest);
    desk.start();
    let failed = desk.until_state(&genuine.id, TransferState::Failed).await;
    assert_eq!(failed.reason.as_deref(), Some("invalid_signature"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_revoked_midway_delivers_nothing() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(3 * CHUNK as usize, 7);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, 0..2);
    let id = parcel.id;
    desk.until_transfer(&id, "two chunks", |t| t.done_bytes == 2 * CHUNK)
        .await;
    desk.run(Command::Revoke {
        device: phone.id,
        keep: vec![],
        remove: vec![],
        keep_received: false,
    })
    .await;
    let failed = desk.until_state(&id, TransferState::Failed).await;
    assert_eq!(failed.reason.as_deref(), Some("sender_revoked"));
    assert_eq!(std::fs::read_dir(desk.received()).unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revocation_counts_even_if_the_server_goes_on() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(2 * CHUNK as usize, 8);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, 0..2);
    let id = parcel.id;
    desk.until_transfer(&id, "all chunks", |t| t.done_bytes == 2 * CHUNK)
        .await;
    // The revocation only shows up in the last look at the device list, just before saving.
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
    phone.complete(&parcel);
    let held = desk
        .until_transfer(&id, "holding it", |t| t.trouble.is_some())
        .await;
    assert_eq!(held.trouble, Some(Trouble::UntrustedSender));
    assert_eq!(held.state, TransferState::Receiving);
    let shown = std::fs::read_dir(desk.received()).unwrap().flatten();
    let shown: Vec<_> = shown.map(|f| f.file_name()).collect();
    assert_eq!(shown, [".plop-partial"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_disk_is_shown_and_waited_out() {
    static FREE: AtomicU64 = AtomicU64::new(1000);
    let server = FakeServer::start().await;
    let mut desk = Desk::with(|o| o.free_space = |_| Ok(FREE.load(Ordering::Relaxed)));
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let id = phone.send(&phone.pack(&desk, None, &[("a.txt", &[7; 5000])]));
    let waiting = desk
        .until_transfer(&id, "trouble", |t| t.trouble.is_some())
        .await;
    let full = Trouble::DiskFull {
        needed: 5000,
        free: 1000,
    };
    assert_eq!(waiting.trouble, Some(full));
    assert_eq!(server.count(&format!("GET transfers/{id}/chunks")), 0);
    FREE.store(1 << 30, Ordering::Relaxed);
    let done = desk.until_state(&id, TransferState::Delivered).await;
    assert_eq!(read(&done.folder.unwrap(), "a.txt"), [7; 5000]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_impossible_size_reserves_nothing() {
    let (server, mut desk) = start().await;
    server.set_policy(Policy {
        max_transfer_bytes: u64::MAX,
        pending_bytes: u64::MAX,
        ..Policy::queue()
    });
    let phone = Phone::new(&server, &mut desk).await;
    let mut manifest = phone.pack(&desk, None, &[("a.bin", b"x")]).manifest;
    manifest.files[0].size = 1 << 44;
    let huge = phone.pack_as(&desk, manifest, &[]);
    phone.create(&huge);
    let waiting = desk
        .until_transfer(&huge.id, "trouble", |t| t.trouble.is_some())
        .await;
    assert!(matches!(waiting.trouble, Some(Trouble::DiskFull { needed, .. }) if needed == 1 << 44));
    assert!(desk.has_no_leftovers());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_folder_is_shown_and_waited_out() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    // A file where the folder should be, as good as a drive that isn't there.
    let folder = desk.received().to_owned();
    std::fs::write(&folder, b"").unwrap();
    let id = phone.send(&phone.pack(&desk, None, &[("a.txt", b"content")]));
    let waiting = desk
        .until_transfer(&id, "trouble", |t| t.trouble.is_some())
        .await;
    let folder2 = folder.clone();
    assert_eq!(
        waiting.trouble,
        Some(Trouble::FolderMissing { folder: folder2 })
    );

    // Choosing another folder helps at once.
    let other = desk.folder.0.join("other");
    let choose = Command::SetReceiveFolder {
        folder: other.clone(),
    };
    desk.run(choose).await;
    let done = desk.until_state(&id, TransferState::Delivered).await;
    assert!(done.folder.unwrap().starts_with(&other));
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_clears_every_folder_that_was_ever_used() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let folders = ["gone", "one", "two"].map(|name| desk.folder.0.join(name));
    let content = noise(2 * CHUNK as usize, 6);
    for folder in folders.clone() {
        desk.run(Command::SetReceiveFolder { folder }).await;
        let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
        phone.create(&parcel);
        phone.upload(&parcel, [0]);
        until(|| server.transfer(&parcel.id).unwrap()["received"] == 1).await;
    }
    let [gone, one, two] = folders;
    let partial = |folder: &Path| folder.join(".plop-partial");
    assert!(partial(&one).exists() && partial(&two).exists());
    // As good as a drive that isn't there.
    std::fs::remove_dir_all(&gone).unwrap();
    let anothers = partial(&one).join("another Plop").join("its transfer");
    std::fs::create_dir_all(&anothers).unwrap();

    desk.run(Command::Leave).await;
    until(|| !partial(&two).exists()).await;
    until(|| std::fs::read_dir(partial(&one)).unwrap().count() == 1).await;
    assert!(anothers.exists());
    assert!(!gone.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_plop_may_not_write_in_is_shown_and_waited_out() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let folder = desk.received().to_owned();
    std::fs::create_dir_all(&folder).unwrap();
    // Everyone is denied making files and folders in it.
    let permissions = |arguments: [&str; 2]| {
        let mut change = std::process::Command::new("icacls");
        let change = change.arg(&folder).args(arguments).output().unwrap();
        assert!(change.status.success(), "{change:?}");
    };
    permissions(["/deny", "*S-1-1-0:(WD,AD)"]);
    let id = phone.send(&phone.pack(&desk, None, &[("a.txt", b"content")]));
    let waiting = desk
        .until_transfer(&id, "trouble", |t| t.trouble.is_some())
        .await;
    permissions(["/remove:d", "*S-1-1-0"]);
    let folder = folder.clone();
    assert_eq!(waiting.trouble, Some(Trouble::FolderForbidden { folder }));
    desk.until_state(&id, TransferState::Delivered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn chunks_lost_after_reporting_them_end_the_transfer() {
    let (server, mut desk) = start().await;
    server.set_policy(Policy::relay());
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(3 * CHUNK as usize, 9);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, [0, 1]);
    until(|| server.transfer(&parcel.id).unwrap()["received"] == 2).await;
    desk.stop();
    std::fs::remove_dir_all(desk.received()).unwrap();
    desk.start();
    fails(&server, &mut desk, &parcel, "chunks_lost").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chunk_the_server_lost_ends_the_transfer() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(3 * CHUNK as usize, 9);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    let missed = Arc::new(AtomicBool::new(false));
    let miss = missed.clone();
    server.judge(move |request| {
        if request.starts_with("GET") && request.ends_with("chunks/1") {
            miss.store(true, Ordering::SeqCst);
            return Verdict::RefuseFor(404, "not_found", 1);
        }
        Verdict::Pass
    });
    phone.create(&parcel);
    phone.upload(&parcel, [0, 1, 2]);
    until(|| missed.load(Ordering::SeqCst)).await;
    // Without news of it, only the next request tells.
    server.judge(|request| match request.rsplit('/').nth(1) {
        Some("chunks") => Verdict::Refuse(409, "wrong_state"),
        _ => Verdict::Pass,
    });
    server.end_transfer(&parcel.id, "failed", Some("content_lost"));
    let failed = desk.until_state(&parcel.id, TransferState::Failed).await;
    assert_eq!(failed.reason.as_deref(), Some("content_lost"));
    assert_eq!(failed.trouble, None);
    assert!(desk.has_no_leftovers());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chunk_that_isnt_there_right_away_isnt_asked_for_without_end() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    server.judge(|request| match request.contains("/chunks/") {
        true => Verdict::RefuseFor(404, "not_found", 0),
        false => Verdict::Pass,
    });
    let id = phone.send(&phone.pack(&desk, None, &[("a.txt", b"small")]));
    let asked = || server.count(&format!("GET transfers/{id}/chunks/0"));
    until(|| asked() > 0).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(asked(), 1);
    server.stop_judging();
    desk.until_state(&id, TransferState::Delivered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declined_transfer_ends_for_both() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(3 * CHUNK as usize, 10);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, [0]);
    let id = parcel.id;
    desk.until_transfer(&id, "one chunk", |t| t.done_bytes == CHUNK)
        .await;
    desk.run(Command::Decline { transfer: id }).await;
    desk.until_state(&id, TransferState::Declined).await;
    until(|| server.transfer(&id).unwrap()["state"] == "canceled").await;
    assert_eq!(server.transfer(&id).unwrap()["result"], "declined");
    assert!(desk.has_no_leftovers());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_the_sender_cancels_leaves_nothing() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(3 * CHUNK as usize, 11);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, [0]);
    desk.until_transfer(&parcel.id, "one chunk", |t| t.done_bytes == CHUNK)
        .await;
    server.end_transfer(&parcel.id, "canceled", None);
    desk.until_state(&parcel.id, TransferState::Canceled).await;
    assert!(desk.has_no_leftovers());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_ran_out_of_time_is_only_told_if_some_of_it_came() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(3 * CHUNK as usize, 13);
    let [nothing, some] = [(); 2].map(|()| phone.pack(&desk, None, &[("a.bin", &content)]));
    phone.create(&nothing);
    phone.create(&some);
    phone.upload(&some, [0]);
    desk.until_transfer(&nothing.id, "the offer", |_| true)
        .await;
    desk.until_transfer(&some.id, "one chunk", |t| t.done_bytes == CHUNK)
        .await;
    server.end_transfer(&nothing.id, "expired", None);
    desk.until("only the other one", |s| {
        s.transfers.iter().all(|t| t.id == some.id)
    })
    .await;
    server.end_transfer(&some.id, "expired", None);
    desk.until_state(&some.id, TransferState::Expired).await;
    let told = Notice::Failed { transfer: some.id };
    desk.until_notice("the other one", |n| *n == told).await;
    let is_quiet = |n: &Notice| {
        *n != Notice::Failed {
            transfer: nothing.id,
        }
    };
    assert!(desk.notices.iter().all(is_quiet));
    let left = desk.engine().library_count(Query::default()).await;
    assert_eq!(left.unwrap(), 1);
    assert!(desk.has_no_leftovers());
}

#[tokio::test(flavor = "multi_thread")]
async fn two_deliveries_never_share_a_folder() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let mut folders = vec![];
    for n in 0..5 {
        let content = [n; 10];
        let id = phone.send(&phone.pack(&desk, None, &[("same.txt", &content)]));
        let done = desk.until_state(&id, TransferState::Delivered).await;
        let folder = done.folder.unwrap();
        assert_eq!(read(&folder, "same.txt"), content);
        folders.push(folder);
    }
    folders.sort();
    folders.dedup();
    assert_eq!(folders.len(), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn several_transfers_arrive_at_once() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let contents: Vec<Vec<u8>> = (0..6).map(|n| noise(5 * CHUNK as usize, 20 + n)).collect();
    let ids: Vec<_> = contents
        .iter()
        .map(|content| phone.send(&phone.pack(&desk, None, &[("a.bin", content)])))
        .collect();
    for (id, content) in ids.iter().zip(&contents) {
        let done = desk.until_state(id, TransferState::Delivered).await;
        assert_eq!(read(&done.folder.unwrap(), "a.bin"), *content);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_key_still_opens_what_was_sealed_to_the_old_one() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let old = phone.pack(&desk, Some("sealed to the old key"), &[]);
    phone.create(&old);
    desk.run(Command::ReplaceKey).await;
    assert_eq!(desk.identity().key_no(), 2);
    phone.complete(&old);
    desk.until_state(&old.id, TransferState::Delivered).await;
    let new = phone.pack(&desk, Some("sealed to the new key"), &[]);
    phone.send(&new);
    desk.until_state(&new.id, TransferState::Delivered).await;

    // With nothing unfinished, the next connection retires the old key.
    until(|| server.transfer(&new.id).unwrap()["state"] == "delivered").await;
    server.cut_events();
    let secrets: Arc<dyn plop_core::SecretStore> = desk.options.secrets.clone();
    until(|| secrets.load("keys").unwrap().unwrap().len() == 33 + 40).await;
    assert_eq!(desk.identity().key_no(), 2);
}

/// Sends two files whose names could be one file, with a restart in between, and expects both.
async fn two_files_stay_two(first: &str, second: &str) {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let contents = [noise(2 * CHUNK as usize, 30), noise(2 * CHUNK as usize, 31)];
    let files: [(&str, &[u8]); 2] = [(first, &contents[0]), (second, &contents[1])];
    let parcel = phone.pack(&desk, None, &files);
    phone.create(&parcel);
    phone.upload(&parcel, [0, 2]);
    until(|| server.transfer(&parcel.id).unwrap()["received"] == 2).await;
    desk.stop();
    // One of them has to be made again.
    let begun = std::fs::read_dir(desk.partial(&parcel.id)).unwrap();
    let mut begun: Vec<_> = begun.map(|f| f.unwrap().path()).collect();
    begun.sort();
    assert_eq!(begun.len(), 2, "{begun:?}");
    std::fs::remove_file(&begun[0]).unwrap();
    desk.start();
    phone.upload(&parcel, [1, 3]);
    phone.complete(&parcel);
    let done = desk.until_state(&parcel.id, TransferState::Delivered).await;
    for (file, content) in done.files.iter().zip(&contents) {
        let path = file.path.as_ref().unwrap();
        assert!(path.ends_with(&file.name));
        assert_eq!(std::fs::read(path).unwrap(), *content, "{}", file.name);
    }
    let saved = std::fs::read_dir(done.folder.unwrap()).unwrap();
    assert_eq!(saved.count(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn cut_names_dont_become_one_file() {
    let long = "a".repeat(199);
    two_files_stay_two(&format!("{long}.{}", "b".repeat(50)), &long).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_is_anothers_short_name_gets_its_own_file() {
    two_files_stay_two("long file name.txt", "LONGFI~1.TXT").await;
    two_files_stay_two("LONGFI~1.TXT", "long file name.txt").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_disappears_is_received_again() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(2 * CHUNK as usize, 32);
    let parcel = phone.pack(&desk, Some("text"), &[("a.exe", &content), ("b.txt", b"b")]);
    phone.create(&parcel);
    phone.upload(&parcel, 0..3);
    until(|| server.transfer(&parcel.id).unwrap()["received"] == 3).await;
    std::fs::remove_file(desk.partial(&parcel.id).join("a.exe")).unwrap();
    phone.complete(&parcel);
    let done = desk.until_state(&parcel.id, TransferState::Delivered).await;
    let folder = done.folder.unwrap();
    assert_eq!(read(&folder, "a.exe"), content);
    assert_eq!(read(&folder, "b.txt"), b"b");
    assert_eq!(read(&folder, "message.txt"), b"text");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_keeps_disappearing_ends_the_transfer() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let parcel = phone.pack(&desk, None, &[("a.exe", &noise(CHUNK as usize, 33))]);
    phone.create(&parcel);
    phone.upload(&parcel, [0]);
    until(|| server.transfer(&parcel.id).unwrap()["received"] == 1).await;
    // Gone each time just before the transfer would be moved into place.
    let scanned = desk.partial(&parcel.id).join("a.exe");
    server.judge(move |request| {
        if request == "GET devices" {
            let _ = std::fs::remove_file(&scanned);
        }
        Verdict::Pass
    });
    phone.complete(&parcel);
    let mut explained = 0;
    while let Some(event) = desk.events.next().await {
        let plop_core::Event::Transfer(transfer) = event else {
            continue;
        };
        if let Some(Trouble::Other { message }) = &transfer.trouble {
            explained += usize::from(message.contains("removed \"a.exe\""));
        }
        if transfer.state.is_finished() {
            break;
        }
    }
    assert_eq!(explained, 2, "before each new try");
    fails(&server, &mut desk, &parcel, "chunks_lost").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_that_isnt_flushed_isnt_reported() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let parcel = phone.pack(&desk, None, &[("a.bin", b"content")]);
    phone.create(&parcel);
    phone.upload(&parcel, [0]);
    until(|| server.transfer(&parcel.id).unwrap()["received"] == 1).await;
    // Nothing can flush a file that can't be written.
    let set_read_only = |file: &Path, on: bool| {
        let mut permissions = std::fs::metadata(file).unwrap().permissions();
        permissions.set_readonly(on);
        std::fs::set_permissions(file, permissions).unwrap();
    };
    set_read_only(&desk.partial(&parcel.id).join("a.bin"), true);
    phone.complete(&parcel);
    let in_the_way = |t: &plop_core::Transfer| t.trouble.is_some();
    let waiting = desk.until_transfer(&parcel.id, "trouble", in_the_way).await;
    assert_eq!(waiting.state, TransferState::Saving);
    let Some(Trouble::FileLocked { path }) = waiting.trouble else {
        panic!("{waiting:?}")
    };
    assert_eq!(server.transfer(&parcel.id).unwrap()["state"], "ready");
    set_read_only(&path, false);
    let done = desk.until_state(&parcel.id, TransferState::Delivered).await;
    assert_eq!(read(&done.folder.unwrap(), "a.bin"), b"content");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_plops_can_share_a_receive_folder() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let content = noise(3 * CHUNK as usize, 34);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, [0, 1]);
    let id = parcel.id;
    until(|| server.transfer(&id).unwrap()["received"] == 2).await;

    let shared = desk.received().to_owned();
    let other_server = FakeServer::start().await;
    let mut other = Desk::with(|o| o.receive_folder = shared);
    other.register(&other_server).await;
    phone.upload(&parcel, [2]);
    phone.complete(&parcel);
    let done = desk.until_state(&id, TransferState::Delivered).await;
    assert_eq!(read(&done.folder.unwrap(), "a.bin"), content);
    assert_eq!(server.count(&format!("GET transfers/{id}/chunks/0")), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_report_is_made_again() {
    let (server, mut desk) = start().await;
    server.set_policy(Policy::relay());
    let phone = Phone::new(&server, &mut desk).await;
    let mut lost = false;
    server.judge(
        move |request| match request.ends_with("/received") && !lost {
            true => {
                lost = true;
                Verdict::Refuse(503, "unavailable")
            }
            false => Verdict::Pass,
        },
    );
    let content = noise(2 * CHUNK as usize, 35);
    let parcel = phone.pack(&desk, None, &[("a.bin", &content)]);
    phone.create(&parcel);
    phone.upload(&parcel, [0]);
    until(|| server.transfer(&parcel.id).unwrap()["received"] == 1).await;
    assert_eq!(server.stored(&parcel.id), [], "Relay needs the room");
    phone.upload(&parcel, [1]);
    phone.complete(&parcel);
    desk.until_state(&parcel.id, TransferState::Delivered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_database_error_is_waited_out() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let give_back = desk.take_table("pieces");
    let id = phone.send(&phone.pack(&desk, None, &[("a.txt", b"content")]));
    until(|| server.count(&format!("GET transfers/{id}")) >= 8).await;
    let shown = |t: &plop_core::Transfer| t.trouble.is_some();
    desk.until_transfer(&id, "saying so", shown).await;
    give_back();
    let done = desk.until_state(&id, TransferState::Delivered).await;
    assert_eq!(read(&done.folder.unwrap(), "a.txt"), b"content");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_cant_say_so_itself_is_shown_until_it_works() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let fails = |s: &plop_core::Snapshot| s.database_problem.is_some();
    let works = |s: &plop_core::Snapshot| s.database_problem.is_none();
    // Once while a transfer is running, and once before anyone knows of it.
    for is_running in [true, false] {
        let parcel = phone.pack(&desk, None, &[("a.txt", b"content")]);
        let send = || {
            phone.create(&parcel);
            phone.upload(&parcel, [0]);
        };
        if is_running {
            send();
            until(|| server.transfer(&parcel.id).unwrap()["received"] == 1).await;
        }
        let give_back = desk.take_table("transfers");
        if !is_running {
            send();
        }
        phone.complete(&parcel);
        desk.until("the problem", fails).await;
        // It lasts as long as the trouble does, though other tables work.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(fails(&desk.snapshot()));
        give_back();
        desk.until("the database working", works).await;
        desk.until_state(&parcel.id, TransferState::Delivered).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn news_during_a_database_error_isnt_lost() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let give_back = desk.take_table("transfers");
    let ids = [1, 2].map(|n| phone.send(&phone.pack(&desk, None, &[("a.txt", &[n])])));
    // The desk hears of them while it can't look anything up.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    give_back();
    for id in ids {
        desk.until_state(&id, TransferState::Delivered).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn catching_up_is_tried_until_it_works() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    desk.stop();
    let id = phone.send(&phone.pack(&desk, Some("hello"), &[]));
    let mut asked = 0;
    server.judge(move |request| {
        asked += u32::from(request.starts_with("GET transfers?"));
        match request.starts_with("GET transfers?") && asked <= 6 {
            true => Verdict::Refuse(400, "invalid_request"),
            false => Verdict::Pass,
        }
    });
    desk.start();
    desk.until_state(&id, TransferState::Delivered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn trouble_with_pairing_doesnt_hold_up_transfers() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    desk.stop();
    let id = phone.send(&phone.pack(&desk, Some("hello"), &[]));
    server.judge(|request| match request.starts_with("GET pairings/") {
        true => Verdict::Refuse(400, "invalid_request"),
        false => Verdict::Pass,
    });
    desk.start();
    desk.until_state(&id, TransferState::Delivered).await;
}

/// Secrets where retiring an old key takes a while.
struct SlowToRetire {
    secrets: plop_core::MemorySecrets,
    retiring: AtomicBool,
}

impl plop_core::SecretStore for SlowToRetire {
    fn load(&self, name: &str) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, String> {
        self.secrets.load(name)
    }

    fn save(&self, name: &str, secret: &[u8]) -> Result<(), String> {
        let before = self.load(name)?.map_or(0, |s| s.len());
        if name == "keys" && secret.len() < before {
            self.retiring.store(true, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        self.secrets.save(name, secret)
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        self.secrets.delete(name)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn retiring_a_key_never_takes_a_newer_one_along() {
    let server = FakeServer::start().await;
    let secrets = Arc::new(SlowToRetire {
        secrets: plop_core::MemorySecrets::default(),
        retiring: AtomicBool::new(false),
    });
    let mut desk = Desk::with(|o| o.secrets = secrets.clone());
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    // An open transfer keeps the old key alive until it's canceled.
    let open = phone.pack(&desk, Some("sealed to the old key"), &[]);
    phone.create(&open);
    desk.until_state(&open.id, TransferState::Receiving).await;
    desk.run(Command::ReplaceKey).await;
    server.end_transfer(&open.id, "canceled", None);
    desk.until_state(&open.id, TransferState::Canceled).await;
    server.cut_events();
    // Waiting with Tokio's own timers would stop while a secret is being saved.
    while !secrets.retiring.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    desk.run(Command::ReplaceKey).await;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(desk.identity().key_no(), 3);
    let id = phone.send(&phone.pack(&desk, Some("sealed to the newest key"), &[]));
    desk.until_state(&id, TransferState::Delivered).await;
}
