//! What the person does with the library, and above all what never happens to their files.

mod common;

use std::fs;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::{CHUNK, Desk, Phone, noise, until};
use plop_core::{
    Command, Event, Id, Item, Kind, LeftAlone, LibraryChange, Notice, ProblemKind, Query, Reply,
    TransferState,
};
use plop_fake::{FakeServer, Verdict};
use plop_protocol::Outcome;
use serde_json::{Value, json};

/// Stands in for the Recycle Bin: a folder beside the test's others.
fn bin(files: &[PathBuf]) -> Vec<io::Result<PathBuf>> {
    let recycle = |file: &PathBuf| {
        let is_test = |f: &&Path| {
            let name = f.file_name().and_then(|name| name.to_str());
            name.is_some_and(|name| name.starts_with("plop-core-test-"))
        };
        let folder = file.ancestors().find(is_test).unwrap().join("bin");
        fs::create_dir_all(&folder)?;
        // One that's open can't be moved, as with the real one.
        fs::File::options().write(true).share_mode(0).open(file)?;
        let place = folder.join(file.file_name().unwrap());
        fs::rename(file, &place)?;
        Ok(place)
    };
    files.iter().map(recycle).collect()
}

fn no_bin(files: &[PathBuf]) -> Vec<io::Result<PathBuf>> {
    let refuse = |_: &PathBuf| Err(io::ErrorKind::Unsupported.into());
    files.iter().map(refuse).collect()
}

async fn start() -> (FakeServer, Desk) {
    let server = FakeServer::start().await;
    let mut desk = Desk::with(|options| options.recycle = bin);
    desk.register(&server).await;
    (server, desk)
}

/// Receives something, and returns its ID and folder.
async fn receive(
    phone: &Phone<'_>,
    desk: &mut Desk,
    text: Option<&str>,
    files: &[(&str, &[u8])],
) -> (Id, PathBuf) {
    let id = phone.send(&phone.pack(desk, text, files));
    let done = desk.until_state(&id, TransferState::Delivered).await;
    until(|| phone.server.transfer(&id).unwrap()["state"] == "delivered").await;
    (id, done.folder.unwrap())
}

async fn all(desk: &Desk) -> Vec<Item> {
    let page = desk.engine().library(Query::default(), None, 500).await;
    page.unwrap().items
}

async fn delete(desk: &Desk, item: Id) -> Vec<LeftAlone> {
    let items = vec![item];
    match desk.run(Command::DeleteFiles { items }).await {
        Reply::LeftAlone(left) => left,
        other => panic!("{other:?}"),
    }
}

/// Expects that an item can't be deleted, for a reason with these words, and keeps its record.
async fn stays(desk: &Desk, item: Id, file: Option<&str>, words: &str) {
    let left = delete(desk, item).await;
    assert_eq!(left.len(), 1, "{words}");
    assert_eq!((left[0].item, left[0].file.as_deref()), (item, file));
    assert!(left[0].why.contains(words), "{}", left[0].why);
    assert!(desk.engine().item(item).await.unwrap().is_some());
}

/// What's in the stand-in for the Recycle Bin.
fn recycled(desk: &Desk) -> Vec<String> {
    names(&desk.folder.0.join("bin"))
}

fn names(folder: &Path) -> Vec<String> {
    let files = fs::read_dir(folder).into_iter().flatten();
    let mut names: Vec<String> = files
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn link(link: &Path, to: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([link, to])
        .output()
        .unwrap();
    assert!(made.status.success());
}

/// Changes what's recorded, as an earlier version or an import would have left it.
fn record(desk: &mut Desk, sql: &str, values: &[&dyn rusqlite::ToSql]) {
    desk.stop();
    let db = rusqlite::Connection::open(desk.options.data_folder.join("plop.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    // As Plop itself does.
    db.execute_batch("PRAGMA secure_delete = ON").unwrap();
    db.execute(sql, values).unwrap();
    drop(db);
    desk.start();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_arrives_and_what_was_sent_is_in_the_library() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let mut events = desk.engine().events();
    let files: [(&str, &[u8]); 2] = [("photo.jpg", b"jpg"), ("photo.jpg.exe", b"exe")];
    let text = "see https://example.com";
    let (got, folder) = receive(&phone, &mut desk, Some(text), &files).await;
    let sent = desk.send(phone.id, Some("hello"), vec![]).await;
    desk.until_state(&sent, TransferState::Sent).await;
    assert_eq!(all(&desk).await.len(), 1, "one is still on its way");
    phone.sign_for(&sent, Outcome::Delivered);
    desk.until_state(&sent, TransferState::Delivered).await;

    let items = all(&desk).await;
    let item = items.iter().find(|item| item.id == got).unwrap();
    let kinds = [Kind::Text, Kind::Link, Kind::Image, Kind::Program];
    assert_eq!(item.kinds, kinds);
    assert!(!item.read && item.files[0].may_open && !item.files[1].may_open);
    assert_eq!(item.folder.as_ref(), Some(&folder));
    assert!(items.iter().find(|item| item.id == sent).unwrap().read);
    let days = desk.engine().library_days(Query::default()).await;
    assert_eq!(days.unwrap().iter().map(|day| day.count).sum::<u64>(), 2);
    let details = desk.engine().item(got).await.unwrap().unwrap();
    let states: Vec<TransferState> = details.history.iter().map(|entry| entry.state).collect();
    assert_eq!(states, [TransferState::Receiving, TransferState::Delivered]);

    // Each was told of once, when it was over.
    let mut added = vec![];
    while added.len() < 2 {
        if let Event::Library(change) = events.next().await.unwrap() {
            added.extend(change.added);
        }
    }
    assert_eq!(added, [got, sent]);
}

#[tokio::test(flavor = "multi_thread")]
async fn marks_change_only_what_they_are_put_on() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let (one, _) = receive(&phone, &mut desk, Some("one"), &[]).await;
    let (two, _) = receive(&phone, &mut desk, Some("two"), &[]).await;
    let mut events = desk.engine().events();
    let items = vec![one, Id::random()];
    desk.run(Command::SetFavorite { items, on: true }).await;
    let items = vec![one, two];
    desk.run(Command::SetRead { items, on: true }).await;
    let items = vec![two];
    desk.run(Command::SetRead { items, on: false }).await;
    let marks = |item: &Item| (item.id, item.favorite, item.read);
    let mut found: Vec<_> = all(&desk).await.iter().map(marks).collect();
    found.sort();
    let mut wanted = [(one, true, true), (two, false, false)];
    wanted.sort();
    assert_eq!(found, wanted);
    let mut told = vec![];
    while told.len() < 3 {
        if let Event::Library(LibraryChange { changed, .. }) = events.next().await.unwrap() {
            told.push(changed);
        }
    }
    assert_eq!(told, [vec![one], vec![one, two], vec![two]]);
    // Marks survive a restart.
    desk.stop();
    desk.start();
    let favorites = Query {
        favorites: true,
        ..Query::default()
    };
    assert_eq!(desk.engine().library_count(favorites).await.unwrap(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forgotten_item_is_never_received_again() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    // The server doesn't hear that it arrived, so it goes on offering it.
    server.judge(|request| match request.contains("/receipt") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    let id = phone.send(&phone.pack(&desk, Some("once"), &[("a.txt", b"once")]));
    let done = desk.until_state(&id, TransferState::Delivered).await;
    let items = vec![id];
    let forgotten = desk.run(Command::Forget { items }).await;
    assert_eq!(forgotten, Reply::LeftAlone(vec![]));
    desk.until("it's gone", |s| s.transfers.is_empty()).await;
    assert!(all(&desk).await.is_empty());
    let folder = done.folder.unwrap();
    assert_eq!(names(&folder), ["a.txt", "message.txt"], "its files stay");

    desk.stop();
    server.stop_judging();
    desk.start();
    until(|| server.transfer(&id).unwrap()["state"] == "delivered").await;
    let receipts = server.count(&format!("POST transfers/{id}/receipt"));
    let offer = json!({"type": "transfer", "id": id, "state": "ready"});
    server.tell(&phone.desk, offer);
    until(|| server.count(&format!("POST transfers/{id}/receipt")) > receipts).await;
    assert_eq!(server.count(&format!("GET transfers/{id}/chunks/0")), 1);
    assert_eq!(names(folder.parent().unwrap()).len(), 1);
    assert!(all(&desk).await.is_empty() && desk.snapshot().transfers.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_still_hears_that_a_forgotten_send_was_canceled() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let id = desk.send(phone.id, Some("no"), vec![]).await;
    desk.until_state(&id, TransferState::Sent).await;
    server.judge(|request| match request.contains("/cancel") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    desk.run(Command::Cancel { transfer: id }).await;
    desk.run(Command::Forget { items: vec![id] }).await;
    desk.stop();
    assert_eq!(server.transfer(&id).unwrap()["state"], "ready");
    server.stop_judging();
    desk.start();
    until(|| server.transfer(&id).unwrap()["state"] == "canceled").await;
    // One that was delivered meanwhile isn't told of any more.
    phone.sign_for(&id, Outcome::Delivered);
    desk.until_online().await;
    assert!(all(&desk).await.is_empty() && desk.snapshot().transfers.is_empty());
    let told = |n: &Notice| matches!(n, Notice::Delivered { .. });
    assert!(!desk.notices.iter().any(told));
}

#[tokio::test(flavor = "multi_thread")]
async fn whats_under_way_isnt_touched() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let parcel = phone.pack(&desk, None, &[("a.bin", &noise(2 * CHUNK as usize, 1))]);
    phone.create(&parcel);
    phone.upload(&parcel, [0]);
    let half = |t: &plop_core::Transfer| t.done_bytes == CHUNK;
    desk.until_transfer(&parcel.id, "half of it", half).await;
    let sent = desk.send(phone.id, Some("on its way"), vec![]).await;
    desk.until_state(&sent, TransferState::Sent).await;
    let items = vec![parcel.id, sent];
    for command in [
        Command::Forget {
            items: items.clone(),
        },
        Command::DeleteFiles {
            items: items.clone(),
        },
    ] {
        let Reply::LeftAlone(left) = desk.run(command).await else {
            panic!("no answer");
        };
        assert_eq!(left.iter().map(|l| l.item).collect::<Vec<_>>(), items);
        assert!(left.iter().all(|l| l.why.contains("still on its way")));
    }
    phone.upload(&parcel, [1]);
    phone.complete(&parcel);
    desk.until_state(&parcel.id, TransferState::Delivered).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_transfer_holds_up_no_other() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let parcel = phone.pack(&desk, None, &[("a.bin", &noise(2 * CHUNK as usize, 1))]);
    phone.create(&parcel);
    phone.upload(&parcel, [0]);
    let half = |t: &plop_core::Transfer| t.done_bytes == CHUNK;
    desk.until_transfer(&parcel.id, "half of it", half).await;
    let after = phone.pack(&desk, Some("after it"), &[]);
    // As the upgrade marks one from an earlier version. The other arrives while Plop is closed.
    desk.stop();
    phone.send(&after);
    let sql = "UPDATE transfers SET peer_name = X'00', damaged = 1 WHERE id = ?1";
    record(&mut desk, sql, &[&parcel.id.0.as_slice()]);
    desk.until_state(&after.id, TransferState::Delivered).await;
    let transfers = desk.snapshot().transfers;
    assert_eq!(
        transfers.iter().map(|t| t.id).collect::<Vec<_>>(),
        [after.id]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_moves_what_plop_saved_and_nothing_else() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let files: [(&str, &[u8]); 2] = [("a.txt", b"a"), ("b.txt", b"b")];
    let (id, folder) = receive(&phone, &mut desk, Some("text"), &files).await;
    let (other, beside) = receive(&phone, &mut desk, Some("text"), &files).await;
    assert_eq!(delete(&desk, id).await, []);
    assert_eq!(recycled(&desk), ["a.txt", "b.txt", "message.txt"]);
    assert!(!folder.exists(), "its own folder goes once it's empty");
    assert_eq!(names(&beside), ["a.txt", "b.txt", "message.txt"]);
    let left: Vec<Id> = all(&desk).await.iter().map(|item| item.id).collect();
    assert_eq!(left, [other]);
    assert_eq!(delete(&desk, id).await, [], "once more does no harm");

    // What the person put there stays, and so does the folder.
    fs::write(beside.join("mine.txt"), "mine").unwrap();
    fs::create_dir(beside.join("a folder")).unwrap();
    fs::remove_file(beside.join("a.txt")).unwrap();
    assert_eq!(
        delete(&desk, other).await,
        [],
        "one that's gone already is fine"
    );
    assert_eq!(names(&beside), ["a folder", "mine.txt"]);
}

/// Windows' own Recycle Bin, with the folder held as it is while an item is deleted.
#[tokio::test(flavor = "multi_thread")]
async fn the_real_recycle_bin_takes_them_too() {
    fn real(files: &[PathBuf]) -> Vec<io::Result<PathBuf>> {
        let recycled = plop_os::recycle::recycle(files);
        let done = recycled.iter().flatten();
        done.for_each(|file| plop_os::recycle::remove_from_bin(file));
        recycled
    }
    let server = FakeServer::start().await;
    let mut desk = Desk::with(|options| options.recycle = real);
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let (id, folder) = receive(&phone, &mut desk, Some("text"), &[("a.txt", b"a")]).await;
    assert_eq!(delete(&desk, id).await, []);
    assert!(!folder.exists() && folder.parent().unwrap().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_files_of_a_send_are_never_deleted() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let folder = desk.folder.0.join("2025-05-01_0a1b2c3d");
    fs::create_dir(&folder).unwrap();
    let mine = folder.join("mine.txt");
    fs::write(&mine, "mine").unwrap();
    let sent = desk.send(phone.id, None, vec![mine.clone()]).await;
    desk.until_state(&sent, TransferState::Sent).await;
    phone.sign_for(&sent, Outcome::Delivered);
    desk.until_state(&sent, TransferState::Delivered).await;
    // Even if the record had a folder, as only something received has.
    let sql = "UPDATE transfers SET folder = ?1 WHERE id = ?2";
    record(&mut desk, sql, &[&folder.to_str(), &sent.0.as_slice()]);
    assert_eq!(delete(&desk, sent).await, []);
    assert!(mine.exists() && recycled(&desk).is_empty());
    assert!(all(&desk).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_cant_be_moved_keeps_its_record() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let files: [(&str, &[u8]); 2] = [("a.txt", b"a"), ("b.txt", b"b")];
    let (id, folder) = receive(&phone, &mut desk, None, &files).await;
    let open = fs::File::options()
        .read(true)
        .share_mode(0)
        .open(folder.join("a.txt"))
        .unwrap();
    stays(&desk, id, Some("a.txt"), "another program has it open").await;
    drop(open);
    assert_eq!(delete(&desk, id).await, []);

    let (id, folder) = receive(&phone, &mut desk, None, &files).await;
    desk.stop();
    desk.options.recycle = no_bin;
    desk.start();
    stays(&desk, id, Some("a.txt"), "no Recycle Bin").await;
    assert_eq!(names(&folder), ["a.txt", "b.txt"], "never deleted for good");
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_behind_a_link_is_moved() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let precious = desk.folder.0.join("precious");
    fs::create_dir(&precious).unwrap();
    fs::write(precious.join("a.txt"), "precious").unwrap();
    let is_safe = || fs::read(precious.join("a.txt")).unwrap() == b"precious";

    // The item's folder was replaced by a link.
    let (id, folder) = receive(&phone, &mut desk, None, &[("a.txt", b"a")]).await;
    fs::remove_dir_all(&folder).unwrap();
    link(&folder, &precious);
    stays(&desk, id, None, "Something else is in its place").await;
    assert!(is_safe() && recycled(&desk).is_empty());
    fs::remove_dir(&folder).unwrap();
    assert_eq!(delete(&desk, id).await, [], "now it's simply gone");

    // One of the files was moved into a link inside the folder.
    let (id, folder) = receive(&phone, &mut desk, None, &[("a.txt", b"a")]).await;
    link(&folder.join("inside"), &precious);
    let path = folder.join("inside").join("a.txt");
    let locate = Command::Locate {
        item: id,
        position: 0,
        path,
    };
    desk.run(locate).await;
    stays(&desk, id, Some("a.txt"), "Something else is in its place").await;
    assert!(is_safe() && recycled(&desk).is_empty());
    fs::remove_dir(folder.join("inside")).unwrap();

    // A folder took the place of a file.
    let (id, folder) = receive(&phone, &mut desk, None, &[("a.txt", b"a")]).await;
    fs::remove_file(folder.join("a.txt")).unwrap();
    link(&folder.join("a.txt"), &precious);
    stays(&desk, id, Some("a.txt"), "Something else is in its place").await;
    assert!(is_safe() && recycled(&desk).is_empty());
    fs::remove_dir(folder.join("a.txt")).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_outside_the_items_folder_is_left_alone() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let (id, folder) = receive(&phone, &mut desk, Some("t"), &[("a.txt", b"a")]).await;
    let moved = desk.folder.0.join("moved.txt");
    fs::rename(folder.join("a.txt"), &moved).unwrap();
    desk.run(Command::Locate {
        item: id,
        position: 0,
        path: moved.clone(),
    })
    .await;
    stays(&desk, id, Some("moved.txt"), "isn't in the folder").await;
    assert!(moved.exists() && folder.join("message.txt").exists());

    // Nor does a path lead out of the folder on its way.
    let (id, folder) = receive(&phone, &mut desk, None, &[("a.txt", b"a")]).await;
    let out = format!(r"{}\..\..\{}", folder.display(), "a.txt");
    let sql = "UPDATE files SET path = ?1 WHERE transfer = ?2";
    record(&mut desk, sql, &[&out, &id.0.as_slice()]);
    stays(&desk, id, Some("a.txt"), "isn't in the folder").await;
    assert!(recycled(&desk).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_isnt_the_items_own_loses_only_its_file() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let shared = desk.folder.0.join("recipes");
    fs::create_dir(&shared).unwrap();
    let old = "2025-05-01_0a1b2c3d_soup.jpg";
    for name in [
        old,
        "2025-05-01_0a1b2c3e_cake.jpg",
        "message.txt",
        "mine.jpg",
    ] {
        fs::write(shared.join(name), name).unwrap();
    }
    let (id, _) = receive(&phone, &mut desk, Some("t"), &[("a.jpg", b"a")]).await;
    let (folder, path) = (shared.to_str().unwrap(), shared.join(old));
    let as_imported = "UPDATE transfers SET folder = ?1 WHERE id = ?2";
    record(&mut desk, as_imported, &[&folder, &id.0.as_slice()]);
    let sql = "UPDATE files SET path = ?1 WHERE transfer = ?2";
    let mine = shared.join("mine.jpg");
    record(&mut desk, sql, &[&mine.to_str(), &id.0.as_slice()]);
    stays(&desk, id, Some("a.jpg"), "isn't in the folder").await;
    record(&mut desk, sql, &[&path.to_str(), &id.0.as_slice()]);
    assert_eq!(delete(&desk, id).await, []);
    assert_eq!(recycled(&desk), [old]);
    let left = ["2025-05-01_0a1b2c3e_cake.jpg", "message.txt", "mine.jpg"];
    assert_eq!(names(&shared), left);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_note_whose_file_isnt_known_isnt_said_to_be_deleted() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let shared = desk.folder.0.join("recipes");
    fs::create_dir(&shared).unwrap();
    let note = shared.join("2025-05-01_0a1b2c3d.txt");
    for name in ["2025-05-01_0a1b2c3e_cake.jpg", "2025-05-01_0a1b2c3d.txt"] {
        fs::write(shared.join(name), "soup").unwrap();
    }
    let id = phone.send(&phone.pack(&desk, Some("soup"), &[]));
    desk.until_state(&id, TransferState::Delivered).await;
    let folder = shared.to_str().unwrap();
    let as_imported = "UPDATE transfers SET folder = ?1 WHERE id = ?2";
    record(&mut desk, as_imported, &[&folder, &id.0.as_slice()]);
    stays(&desk, id, None, "its file isn't known").await;
    assert!(note.exists() && recycled(&desk).is_empty());
    // Once the person deleted it, there's nothing left to do.
    fs::remove_file(&note).unwrap();
    assert_eq!(delete(&desk, id).await, []);
    assert_eq!(names(&shared), ["2025-05-01_0a1b2c3e_cake.jpg"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_goes_into_plops_own_folder_however_its_written() {
    let (_server, desk) = start().await;
    let own = desk.options.data_folder.clone();
    let mirror = desk.folder.0.join("mirror");
    link(&mirror, &own);
    let shouted = PathBuf::from(own.to_str().unwrap().to_uppercase());
    let around = desk.folder.0.join("nothing").join("..").join("MIRROR");
    let before = names(&own);
    for folder in [own, shouted, mirror, around] {
        let (path, new) = (folder.join("library.json"), folder.join("a").join("b"));
        for refused in [
            Command::ExportLibrary { path },
            Command::SetReceiveFolder { folder: new },
            Command::SetReceiveFolder { folder },
        ] {
            let problem = desk.engine().run(refused.clone()).await.unwrap_err();
            assert!(problem.message.contains("own data"), "{refused:?}");
        }
    }
    assert_eq!(names(&desk.options.data_folder), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drive_that_is_away_isnt_an_empty_one() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let (id, folder) = receive(&phone, &mut desk, None, &[("a.txt", b"a")]).await;
    let free = ('D'..='Z').rev().map(|letter| format!(r"{letter}:\"));
    let away = free.into_iter().find(|drive| !Path::new(drive).exists());
    let name = folder.file_name().unwrap().to_str().unwrap();
    let elsewhere = format!(r"{}Plop\{name}", away.expect("a letter is free"));
    let sql = "UPDATE transfers SET folder = ?1 WHERE id = ?2";
    record(&mut desk, sql, &[&elsewhere, &id.0.as_slice()]);
    stays(&desk, id, None, "isn't connected").await;

    // On a drive that's there, a folder that's gone is what deleting is for.
    record(&mut desk, sql, &[&folder.to_str(), &id.0.as_slice()]);
    fs::remove_dir_all(&folder).unwrap();
    assert_eq!(delete(&desk, id).await, []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_thats_being_sent_on_waits() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let (id, folder) = receive(&phone, &mut desk, None, &[("a.txt", b"a")]).await;
    server.judge(|request| match request.starts_with("PUT transfers/") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    // The same file, written another way.
    let path = folder.to_str().unwrap().to_uppercase();
    let sent = desk.send(phone.id, None, vec![Path::new(&path).join("A.TXT")]);
    let sent = sent.await;
    stays(&desk, id, Some("a.txt"), "still sending it").await;
    server.stop_judging();
    desk.until_state(&sent, TransferState::Sent).await;
    assert_eq!(delete(&desk, id).await, []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_waits_too_when_its_sent_on_while_others_are_deleted() {
    static HAS_BEGUN: AtomicBool = AtomicBool::new(false);
    static MAY_GO_ON: AtomicBool = AtomicBool::new(false);
    fn slow_bin(files: &[PathBuf]) -> Vec<io::Result<PathBuf>> {
        HAS_BEGUN.store(true, Ordering::SeqCst);
        while !MAY_GO_ON.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        bin(files)
    }
    let server = FakeServer::start().await;
    let mut desk = Desk::with(|options| options.recycle = slow_bin);
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let (first, _) = receive(&phone, &mut desk, None, &[("a.txt", b"a")]).await;
    let (second, folder) = receive(&phone, &mut desk, None, &[("b.txt", b"b")]).await;
    server.judge(|request| match request.starts_with("PUT transfers/") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
    let items = vec![first, second];
    let deleting = desk.run(Command::DeleteFiles { items });
    let sending = async {
        until(|| HAS_BEGUN.load(Ordering::SeqCst)).await;
        let (to, files) = (phone.id, vec![folder.join("b.txt")]);
        let send = Command::Send {
            to,
            text: None,
            tags: vec![],
            files,
        };
        desk.run(send).await;
        MAY_GO_ON.store(true, Ordering::SeqCst);
    };
    let (left, ()) = tokio::join!(deleting, sending);
    let Reply::LeftAlone(left) = left else {
        panic!("{left:?}")
    };
    assert_eq!(left.iter().map(|l| l.item).collect::<Vec<_>>(), [second]);
    assert!(left[0].why.contains("still sending it"), "{}", left[0].why);
    assert!(folder.join("b.txt").exists());
    assert_eq!(recycled(&desk), ["a.txt"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moved_file_can_be_shown_where_it_is_now() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let files: [(&str, &[u8]); 2] = [("a.txt", b"a"), ("b.txt", b"b")];
    let (id, folder) = receive(&phone, &mut desk, None, &files).await;
    let missing = async |desk: &Desk| {
        let missing = desk.engine().look_for_files(vec![id]).await.unwrap();
        missing.iter().map(|file| file.position).collect::<Vec<_>>()
    };
    assert!(missing(&desk).await.is_empty());
    let moved = desk.folder.0.join("song.mp3");
    fs::rename(folder.join("b.txt"), &moved).unwrap();
    assert_eq!(missing(&desk).await, [1]);
    fs::write(folder.join("a.txt:hidden"), "hidden").unwrap();
    let locate = |position, path: &Path| Command::Locate {
        item: id,
        position,
        path: path.to_owned(),
    };
    for bad in [
        locate(1, Path::new("song.mp3")),
        locate(1, &folder),
        locate(1, &desk.folder.0.join("nothing.mp3")),
        locate(1, &folder.join("a.txt:hidden")),
        locate(2, &moved),
    ] {
        assert!(desk.engine().run(bad.clone()).await.is_err(), "{bad:?}");
    }
    desk.run(locate(1, &moved)).await;
    assert!(missing(&desk).await.is_empty());
    let item = desk.engine().item(id).await.unwrap().unwrap();
    assert_eq!(item.files[1].path.as_ref(), Some(&moved));
    assert_eq!(item.files[1].name, "song.mp3");
    assert_eq!(item.item.kinds, [Kind::Audio, Kind::Document]);
}

#[tokio::test(flavor = "multi_thread")]
async fn old_items_are_forgotten_if_the_person_wants_that() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let (old, folder) = receive(&phone, &mut desk, None, &[("a.txt", b"a")]).await;
    let (dear, _) = receive(&phone, &mut desk, Some("dear"), &[]).await;
    let (new, _) = receive(&phone, &mut desk, Some("new"), &[]).await;
    let items = vec![dear];
    desk.run(Command::SetFavorite { items, on: true }).await;
    let sql =
        "UPDATE transfers SET added_at = added_at - 864000, finished_at = finished_at - 864000
         WHERE id <> ?1";
    record(&mut desk, sql, &[&new.0.as_slice()]);
    desk.until_online().await;
    assert_eq!(all(&desk).await.len(), 3, "off unless it's wanted");
    let keeps = |days| Command::SetLibraryKeeps { days };
    let never = desk.engine().run(keeps(Some(0))).await.unwrap_err();
    assert_eq!(never.kind, ProblemKind::Refused);
    desk.run(keeps(Some(11))).await;
    assert_eq!(all(&desk).await.len(), 3);
    desk.run(keeps(Some(9))).await;
    let left: Vec<Id> = all(&desk).await.iter().map(|item| item.id).collect();
    assert_eq!(left, [new, dear]);
    assert!(desk.engine().item(old).await.unwrap().is_none());
    assert!(folder.join("a.txt").exists(), "files stay");
    assert_eq!(desk.snapshot().settings.library_keeps, Some(9));

    // Also what got old while Plop was closed.
    let sql = "UPDATE transfers SET added_at = 1, finished_at = 1 WHERE id = ?1";
    record(&mut desk, sql, &[&new.0.as_slice()]);
    for _ in 0..4_800 {
        if all(&desk).await.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(all(&desk).await[0].id, dear);
    desk.run(keeps(None)).await;
    assert_eq!(desk.snapshot().settings.library_keeps, None);
}

/// Which of these words are in the database's files, just as they are on the disk.
fn on_disk<'a>(desk: &Desk, words: &[&'a str]) -> Vec<&'a str> {
    let files = names(&desk.options.data_folder).into_iter();
    let files = files.filter(|name| !name.ends_with("-shm"));
    let read = |name| fs::read(desk.options.data_folder.join(name)).unwrap();
    let files: Vec<Vec<u8>> = files.map(|name| read(name).to_ascii_lowercase()).collect();
    let is_there = |word: &&str| {
        let has = |file: &Vec<u8>| file.windows(word.len()).any(|w| w == word.as_bytes());
        files.iter().any(has)
    };
    words.iter().copied().filter(is_there).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn no_file_of_the_database_keeps_forgotten_words() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let words = ["zanzibarquokka", "wombatplatypus", "axolotlnarwhal"];
    let mut items = vec![];
    for word in words {
        items.push(receive(&phone, &mut desk, Some(word), &[]).await.0);
    }
    assert_eq!(on_disk(&desk, &words), words);
    let items: [Id; 3] = items.try_into().unwrap();
    let forget = vec![items[0]];
    desk.run(Command::Forget { items: forget }).await;
    assert_eq!(on_disk(&desk, &words), words[1..]);
    assert_eq!(delete(&desk, items[1]).await, []);
    assert_eq!(on_disk(&desk, &words), words[2..]);
    let sql = "UPDATE transfers SET added_at = 1, finished_at = 1";
    record(&mut desk, sql, &[]);
    desk.until_online().await;
    desk.run(Command::SetLibraryKeeps { days: Some(9) }).await;
    assert!(all(&desk).await.is_empty());
    assert_eq!(on_disk(&desk, &words), [""; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn forgotten_words_go_once_nobody_reads_the_database() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let words = ["zanzibarquokka"];
    let (id, _) = receive(&phone, &mut desk, Some(words[0]), &[]).await;
    let reader = rusqlite::Connection::open(desk.options.data_folder.join("plop.db")).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let count = "SELECT count(*) FROM transfers";
    let count = || reader.query_row(count, [], |row| row.get::<_, i64>(0));
    assert_eq!(count().unwrap(), 1);
    let started = std::time::Instant::now();
    desk.run(Command::Forget { items: vec![id] }).await;
    assert!(started.elapsed().as_secs() < 3, "nobody waits for a reader");
    assert_eq!(count().unwrap(), 1, "it still sees the database as it was");
    assert_eq!(on_disk(&desk, &words), words);
    drop(reader);
    until(|| on_disk(&desk, &words).is_empty()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_forgotten_by_age_while_the_clock_may_be_wrong() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    receive(&phone, &mut desk, Some("old"), &[]).await;
    let sql =
        "UPDATE transfers SET added_at = added_at - 864000, finished_at = finished_at - 864000";
    let day = 24 * 3600;
    let copy = desk.options.data_folder.join("plop.v2.db");
    server.set_clock(None);
    record(&mut desk, sql, &[]);
    desk.until_online().await;
    let file = fs::File::create(&copy).unwrap();
    file.set_modified(std::time::UNIX_EPOCH).unwrap();
    let is_all_there = async |desk: &Desk| all(desk).await.len() == 1 && copy.exists();
    // The server doesn't say what time it is, or this PC's clock is far ahead of it or behind.
    for ahead in [None, Some(-400 * day), Some(-2 * day), Some(2 * day)] {
        server.set_clock(ahead);
        desk.run(Command::SetLibraryKeeps { days: Some(9) }).await;
        assert!(is_all_there(&desk).await, "{ahead:?}");
    }
    // Without a connection nobody can tell.
    server.set_clock(Some(0));
    server.judge(|_| Verdict::Refuse(503, "unavailable"));
    desk.stop();
    desk.start();
    desk.run(Command::SetLibraryKeeps { days: Some(8) }).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(is_all_there(&desk).await, "offline");
    // Then it's done without being asked.
    server.stop_judging();
    for _ in 0..4_800 {
        if all(&desk).await.is_empty() && !copy.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("it's still there");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_from_before_an_upgrade_goes_once_something_is_forgotten() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let copy = desk.options.data_folder.join("plop.v2.db");
    let is_there = |copy: &Path| copy.exists();
    let mut items = vec![];
    for _ in 0..4 {
        items.push(receive(&phone, &mut desk, Some("words"), &[]).await.0);
    }
    let items: [Id; 4] = items.try_into().unwrap();

    fs::write(&copy, "a copy").unwrap();
    let (forget, unknown) = (vec![items[0]], vec![Id::random()]);
    desk.run(Command::Forget { items: unknown }).await;
    assert!(is_there(&copy), "nothing was forgotten");
    desk.run(Command::Forget { items: forget }).await;
    assert!(!is_there(&copy));

    fs::write(&copy, "a copy").unwrap();
    assert_eq!(delete(&desk, items[1]).await, []);
    assert!(!is_there(&copy));

    // One that's open goes later.
    fs::write(&copy, "a copy").unwrap();
    let open = fs::File::options().read(true).share_mode(1).open(&copy);
    let forget = vec![items[2]];
    desk.run(Command::Forget { items: forget }).await;
    assert!(is_there(&copy));
    drop(open);
    until(|| !is_there(&copy)).await;

    // Also if Plop was closed before that.
    desk.stop();
    let hour = Duration::from_secs(3600);
    let made = |ago| {
        let file = fs::File::create(&copy).unwrap();
        file.set_modified(std::time::SystemTime::now() - ago)
            .unwrap();
    };
    made(hour);
    desk.start();
    until(|| !is_there(&copy)).await;

    // By age, whether or not old items are forgotten.
    let day = 24 * hour;
    for (ago, stays) in [(13 * day, true), (15 * day, false)] {
        record(&mut desk, "DELETE FROM forgotten", &[]);
        made(ago);
        desk.until_online().await;
        desk.run(Command::SetLibraryKeeps { days: None }).await;
        assert_eq!(is_there(&copy), stays);
    }

    // And with the account.
    made(hour);
    desk.run(Command::Leave).await;
    assert!(!is_there(&copy));
    made(hour);
    let options = desk.options.clone();
    desk.stop();
    plop_core::remove_for_good(options, hour).await.unwrap();
    assert!(!is_there(&copy));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_library_can_be_exported() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    let text = format!("\"quoted\" {}", "long ".repeat(500));
    let (id, folder) = receive(&phone, &mut desk, Some(&text), &[("ä.txt", b"a")]).await;
    for n in 0..3 {
        receive(&phone, &mut desk, Some(&format!("{n}")), &[]).await;
    }
    let create = Command::CreateTag {
        name: "Work".into(),
        color: None,
    };
    let Reply::Tag(tag) = desk.run(create).await else {
        panic!("no tag");
    };
    let (items, add, remove) = (vec![id], vec![tag], vec![]);
    desk.run(Command::SetTags { items, add, remove }).await;
    let path = desk.folder.0.join("library.json");
    fs::write(&path, "an older one").unwrap();
    let export = |path: PathBuf| Command::ExportLibrary { path };
    let done = desk.run(export(path.clone())).await;
    assert_eq!(done, Reply::Exported { items: 4 });
    let exported: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(exported["version"], 1);
    assert_eq!(exported["tags"][0]["name"], "Work");
    let items = exported["items"].as_array().unwrap();
    let item = items.iter().find(|item| item["id"] == json!(id)).unwrap();
    assert_eq!(item["text"], text);
    assert_eq!(item["tags"], json!(["Work"]));
    assert_eq!(item["files"][0]["path"], json!(folder.join("ä.txt")));
    assert!(item["at"].as_str().unwrap().ends_with('Z'));

    let folder = desk.folder.0.join("a folder");
    fs::create_dir(&folder).unwrap();
    for bad in [
        folder,
        PathBuf::from("library.json"),
        desk.options.data_folder.join("library.json"),
        desk.options.data_folder.join("plop.db"),
        desk.folder.0.join("nowhere").join("library.json"),
    ] {
        assert!(desk.engine().run(export(bad)).await.is_err());
    }
    let parts = names(&desk.folder.0);
    assert!(!parts.iter().any(|name| name.ends_with(".part")));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_event_never_brings_back_what_was_forgotten() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await;
    for _ in 0..20 {
        let parcel = phone.pack(&desk, Some("here and gone"), &[]);
        let id = phone.send(&parcel);
        // As soon as it's there, while the engine still answers the server.
        desk.until_state(&id, TransferState::Delivered).await;
        desk.run(Command::Forget { items: vec![id] }).await;
        until(|| server.transfer(&id).unwrap()["state"] == "delivered").await;
    }
    desk.until("nothing", |s| s.transfers.is_empty()).await;
    assert!(all(&desk).await.is_empty());
}
