//! Finding things, and an index that stays right whatever happens.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use plop_protocol::FileEntry;

use super::*;
use crate::tags::rules::Change;
use crate::view::{Cursor, DeviceChoice, Item, Kind, Order, Query};

const DATABASE: &str = "PLOP_TEST_INDEX";

fn new() -> Store {
    Store::prepare(Connection::open_in_memory().unwrap()).unwrap()
}

fn receive(store: &Store, text: Option<&str>, tags: &[&str], files: &[&str]) -> Id {
    let entries = files.iter().map(|name| FileEntry {
        name: (*name).into(),
        size: 1,
        media_type: None,
        modified_at: None,
    });
    let manifest = Manifest {
        v: 1,
        created_at: 1,
        text: text.map(str::to_owned),
        tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        chunk_size: 1 << 20,
        files: entries.collect(),
    };
    let id = Id::random();
    let new = NewTransfer {
        id,
        account: Id::random(),
        peer: Fixed([7; 16]),
        peer_name: "Küche",
        key_no: 1,
        manifest: &manifest,
        manifest_hash: Fixed([0; 32]),
        outgoing: None,
    };
    store.add_transfer(&new).unwrap();
    assert!(store.finish(&id, TransferState::Delivered, None).unwrap());
    store.settle(&id).unwrap();
    id
}

/// A send that's still on its way.
fn send(store: &Store, text: &str, tags: &[&str]) -> Id {
    let manifest = Manifest {
        v: 1,
        created_at: 1,
        text: Some(text.into()),
        tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        chunk_size: 1 << 20,
        files: vec![],
    };
    let sealed = Outgoing {
        key: ContentKey([0; 32]),
        sealed_key: vec![],
        sealed_manifest: vec![],
        signature: Fixed([0; 64]),
    };
    let id = Id::random();
    let new = NewTransfer {
        id,
        account: Id::random(),
        peer: Fixed([7; 16]),
        peer_name: "Küche",
        key_no: 1,
        manifest: &manifest,
        manifest_hash: Fixed([0; 32]),
        outgoing: Some((&sealed, &[])),
    };
    store.add_transfer(&new).unwrap();
    id
}

fn set_time(store: &Store, id: &Id, at: i64) {
    let sql = "UPDATE transfers SET added_at = ?2, finished_at = ?2 WHERE id = ?1";
    store.db().execute(sql, params![blob(id), at]).unwrap();
}

fn find(store: &Store, query: &Query) -> Vec<Item> {
    let (items, next) = store.find_items(query, None, 100).unwrap();
    assert_eq!(next, None);
    assert_eq!(store.count_items(query).unwrap(), items.len() as u64);
    assert_eq!(store.item_times(query).unwrap().len(), items.len());
    items
}

fn search(store: &Store, text: &str) -> usize {
    let query = Query {
        text: text.into(),
        ..Query::default()
    };
    find(store, &query).len()
}

#[test]
fn every_word_has_to_be_there_and_the_last_may_be_unfinished() {
    let store = new();
    let text = "Café-Besuch am Straßenrand, see https://example.com/Menu?id=7";
    receive(&store, Some(text), &["Trip to Rome"], &["Résumé_final.PDF"]);
    receive(&store, Some("nothing alike"), &[], &[]);
    for wanted in [
        "cafe",
        "CAFÉ besuch",
        "cafe\u{301}",
        "besu",
        "example.com/menu",
        "https://example.com/Menu?id=7",
        "resume_final.pdf",
        "resume pdf",
        "trip rome",
        "ro",
        "kuche cafe",
        "cafe   \t trip\nresume",
        "am cafe",
    ] {
        assert_eq!(search(&store, wanted), 1, "{wanted}");
    }
    for unwanted in ["caf besuch", "cafe alike", "xcafe", "rom trip", "afé"] {
        assert_eq!(search(&store, unwanted), 0, "{unwanted}");
    }
    assert_eq!(search(&store, "kuche"), 2, "the device both came from");
}

#[test]
fn odd_input_finds_little_but_never_fails() {
    let store = new();
    receive(
        &store,
        Some("one AND two \"three\" 日本語 text"),
        &[],
        &["a*b"],
    );
    let long = "x".repeat(100_000);
    let many = "word ".repeat(10_000);
    for odd in [
        "\"",
        "\"\"\"",
        "'",
        "*",
        "a*",
        "* *",
        "(",
        ")",
        "one OR",
        "NOT",
        "one NOT two",
        "NEAR(one two)",
        "words:one",
        "search : one",
        "-one",
        "^one",
        "+",
        "one + two",
        "\\",
        "%",
        "_",
        ";--",
        "\0",
        "one\0two",
        "\u{202e}",
        "\u{feff}",
        "👋",
        "👩‍👩‍👧",
        "\u{301}",
        "𝔘𝔫𝔦",
        "日本",
        "{one two}",
        "one\"two",
        "ﬁ",
        "İ",
        "ß",
        "\u{0}\u{1}\u{2}",
        &long,
        &many,
    ] {
        let query = Query {
            text: odd.into(),
            ..Query::default()
        };
        let found = store.find_items(&query, None, 10);
        assert!(found.is_ok(), "{odd:?}: {:?}", found.err());
        store.count_items(&query).unwrap();
        store.item_times(&query).unwrap();
    }
    assert_eq!(search(&store, "\"three\""), 1);
    assert_eq!(
        search(&store, "one AND two"),
        1,
        "and is a word like others"
    );
    assert_eq!(search(&store, "one OR two"), 0);
    assert_eq!(search(&store, "日本"), 1);
    assert_eq!(
        search(&store, "👋"),
        1,
        "nothing to search for finds everything"
    );
}

#[test]
fn filters_work_alone_and_together() {
    let store = new();
    let photo = receive(&store, Some("sea"), &["Trip", "Home"], &["a.JPG", "b.zip"]);
    let page = receive(&store, Some("https://example.com"), &["Trip"], &[]);
    let plain = receive(&store, Some("sea"), &[], &["photo.jpg.exe"]);
    let unfinished = Manifest {
        v: 1,
        created_at: 1,
        text: Some("sea".into()),
        tags: vec![],
        chunk_size: 1 << 20,
        files: vec![],
    };
    store
        .add_transfer(&NewTransfer {
            id: Id::random(),
            account: Id::random(),
            peer: Id::random(),
            peer_name: "Other",
            key_no: 1,
            manifest: &unfinished,
            manifest_hash: Fixed([0; 32]),
            outgoing: None,
        })
        .unwrap();
    for (n, id) in [photo, page, plain].iter().enumerate() {
        set_time(&store, id, 100 * (n as i64 + 1));
    }
    let list = store.tag_list().unwrap();
    let (trip, home) = (list.named("trip").unwrap(), list.named("HOME").unwrap());
    store.set_favorite(&[page], true).unwrap();
    store.set_read(&[page, plain], true).unwrap();
    let found = |change: &dyn Fn(&mut Query)| {
        let mut query = Query::default();
        change(&mut query);
        let items = find(&store, &query);
        items.iter().map(|item| item.id).collect::<Vec<_>>()
    };
    assert_eq!(found(&|_| {}), [plain, page, photo], "newest first");
    let oldest = |q: &mut Query| q.order = Order::OldestFirst;
    assert_eq!(found(&oldest), [photo, page, plain]);
    assert_eq!(found(&|q| q.kinds = vec![Kind::Image]), [photo]);
    let either = |q: &mut Query| q.kinds = vec![Kind::Link, Kind::Program];
    assert_eq!(found(&either), [plain, page]);
    assert_eq!(found(&|q| q.formats = vec!["ZIP".into()]), [photo]);
    assert_eq!(found(&|q| q.tags = vec![trip]), [page, photo]);
    assert_eq!(
        found(&|q| q.tags = vec![trip, home]),
        [photo],
        "all of them"
    );
    assert_eq!(found(&|q| q.tags = vec![Id::random()]), []);
    assert_eq!(found(&|q| q.untagged = true), [plain]);
    assert_eq!(found(&|q| q.favorites = true), [page]);
    assert_eq!(found(&|q| q.unread = true), [photo]);
    assert_eq!(found(&|q| q.direction = Some(Direction::Outgoing)), []);
    assert_eq!(found(&|q| q.devices = vec![Id::random()]), []);
    let time = |q: &mut Query| (q.from, q.until) = (Some(100), Some(200));
    assert_eq!(found(&time), [photo], "the end isn't part of it");
    let both = |q: &mut Query| (q.text, q.kinds) = ("sea".into(), vec![Kind::Archive]);
    assert_eq!(found(&both), [photo]);
}

#[test]
fn whats_on_its_way_isnt_in_the_library_yet() {
    let store = new();
    let (sent, there) = (
        send(&store, "sea", &["Trip"]),
        receive(&store, None, &[], &["a"]),
    );
    let query = Query::default();
    let ids = |items: Vec<Item>| items.iter().map(|item| item.id).collect::<Vec<_>>();
    // Page, count and days agree, whatever is asked for.
    assert_eq!(ids(find(&store, &query)), [there]);
    assert_eq!(search(&store, "sea"), 0);
    let count = |choices: Vec<DeviceChoice>| choices.iter().map(|d| d.count).sum::<u64>();
    assert_eq!(count(store.device_choices().unwrap()), 1);
    assert!(
        store.item_details(&sent).unwrap().is_some(),
        "but it can be opened"
    );
    let (sending, over) = (TransferState::Sending, TransferState::Sent);
    assert!(store.advance(&sent, sending, over).unwrap());
    assert_eq!(ids(find(&store, &query)), [there], "nobody has it yet");
    assert!(store.finish(&sent, TransferState::Canceled, None).unwrap());
    assert_eq!(find(&store, &query).len(), 2, "however it ended");
    assert_eq!(search(&store, "sea"), 1);
}

#[test]
fn a_tile_gets_the_pictures_and_videos_first() {
    let store = new();
    let files = ["1.txt", "2.jpg", "3.exe", "4.mp4", "5.pdf", "6.png"];
    let many = receive(&store, None, &[], &files);
    let few = receive(&store, None, &[], &files[..4]);
    let shown = |id: &Id| {
        let items = find(&store, &Query::default());
        let item = items.into_iter().find(|item| item.id == *id).unwrap();
        let files = item
            .files
            .into_iter()
            .map(|file| (file.position, file.name));
        (item.file_count, files.collect::<Vec<_>>())
    };
    let named = |wanted: &[u32]| {
        let named = wanted
            .iter()
            .map(|at| (*at, files[*at as usize].to_owned()));
        named.collect::<Vec<_>>()
    };
    assert_eq!(shown(&many), (6, named(&[1, 3, 5, 0])));
    assert_eq!(
        shown(&few),
        (4, named(&[0, 1, 2, 3])),
        "all of them, as they are"
    );
    let details = store.item_details(&many).unwrap().unwrap();
    let all: Vec<u32> = details.files.iter().map(|file| file.position).collect();
    assert_eq!(all, [0, 1, 2, 3, 4, 5]);
}

#[test]
fn pages_have_every_item_once_whatever_arrives_meanwhile() {
    let store = new();
    let mut there: Vec<Id> = (0..25)
        .map(|_| receive(&store, None, &[], &["a"]))
        .collect();
    // Several with the same time, so only their IDs tell them apart.
    for (n, id) in there.iter().enumerate() {
        set_time(&store, id, n as i64 / 10);
    }
    for order in [Order::NewestFirst, Order::OldestFirst] {
        let query = Query {
            order,
            ..Query::default()
        };
        let (mut seen, mut after): (Vec<Id>, Option<Cursor>) = (vec![], None);
        loop {
            let (items, next) = store.find_items(&query, after, 4).unwrap();
            seen.extend(items.iter().map(|item| item.id));
            // It belongs before everything that's still to come.
            let new = receive(&store, None, &[], &["b"]);
            set_time(
                &store,
                &new,
                if order == Order::NewestFirst { 9 } else { -9 },
            );
            if next.is_none() {
                break;
            }
            after = next;
        }
        there.sort();
        seen.sort();
        assert_eq!(seen, there);
        let rest = store.find_items(&Query::default(), None, 100).unwrap().0;
        let new = rest.iter().filter(|item| !there.contains(&item.id));
        store
            .forget(&new.map(|item| item.id).collect::<Vec<_>>())
            .unwrap();
    }
}

/// Compares the index with one made anew from what's recorded now, down to each word's place.
pub(super) fn check_index(db: &Connection) {
    db.execute_batch(
        "INSERT INTO search (search) VALUES ('integrity-check');
         CREATE VIRTUAL TABLE temp.anew USING fts5
            (words, content = '', tokenize = 'unicode61 remove_diacritics 2', prefix = '1 2 3');
         INSERT INTO temp.anew (rowid, words)
            SELECT rowid << 20, ifnull(text, '') || char(10) || peer_name
            FROM transfers WHERE NOT damaged;
         INSERT INTO temp.anew (rowid, words) SELECT (t.rowid << 20) + f.position + 1, f.name
            FROM files f JOIN transfers t ON t.id = f.transfer WHERE NOT t.damaged;
         CREATE VIRTUAL TABLE temp.found USING fts5vocab(main, search, instance);
         CREATE VIRTUAL TABLE temp.wanted USING fts5vocab(temp, anew, instance);",
    )
    .unwrap();
    let rows = |sql: &str| {
        let mut query = db.prepare(sql).unwrap();
        let read = |row: &Row<'_>| Ok((row.get(0)?, row.get(1)?, row.get(2)?));
        let rows = query.query_map([], read).unwrap();
        rows.collect::<Result<Vec<(String, i64, i64)>, _>>()
            .unwrap()
    };
    let found = rows("SELECT term, doc, offset FROM temp.found ORDER BY 1, 2, 3");
    let wanted = rows("SELECT term, doc, offset FROM temp.wanted ORDER BY 1, 2, 3");
    assert!(!wanted.is_empty());
    assert_eq!(found, wanted);
    db.execute_batch("DROP TABLE temp.found; DROP TABLE temp.wanted; DROP TABLE temp.anew;")
        .unwrap();
}

#[test]
fn the_index_follows_every_write() {
    let store = new();
    let kept = receive(&store, Some("alpha beta"), &[], &["one.txt", "two.txt"]);
    let gone = receive(&store, Some("alpha gamma"), &[], &["three.txt"]);
    check_index(&store.db());
    let names = ["uno.txt".to_owned(), "dos.pdf".to_owned()];
    store.set_names(&kept, &names).unwrap();
    assert_eq!((search(&store, "one"), search(&store, "dos")), (0, 1));
    let path = Path::new(r"C:\elsewhere\tres.mp3");
    assert!(store.locate(&kept, 1, path, "tres.mp3").unwrap());
    assert!(!store.locate(&kept, 2, path, "tres.mp3").unwrap());
    let item = store.item_details(&kept).unwrap().unwrap().item;
    assert_eq!(item.kinds, [Kind::Text, Kind::Audio, Kind::Document]);
    assert_eq!(store.forget(&[gone]).unwrap(), [gone]);
    assert_eq!((search(&store, "gamma"), search(&store, "three")), (0, 0));
    check_index(&store.db());
    // The number of the one that's gone is used again.
    receive(&store, Some("delta"), &[], &["four.txt"]);
    assert_eq!((search(&store, "gamma"), search(&store, "delta")), (0, 1));
    check_index(&store.db());
}

/// Not a test of its own: `the_index_is_right_after_plop_was_killed` runs it in another process.
#[test]
fn child_that_writes_until_it_is_killed() {
    let Ok(file) = std::env::var(DATABASE) else {
        return;
    };
    let store = Store::open(Path::new(&file), |_| Ok(u64::MAX)).unwrap();
    let mut there = vec![];
    // Far more than it gets to, but it ends if nobody kills it.
    for n in 0..20_000 {
        let text = format!("message {n} of many").repeat(20);
        let id = receive(&store, Some(&text), &["Tag"], &["first.txt", "second.txt"]);
        there.push(id);
        store
            .set_names(&id, &[format!("new{n}.txt"), format!("newer{n}.txt")])
            .unwrap();
        if n % 3 == 0 {
            store.forget(&[there.remove(there.len() / 2)]).unwrap();
        }
        // The first one is forgotten at once: from the second on, there is always something.
        if n == 1 {
            println!("it writes");
        }
    }
}

#[test]
fn the_index_is_right_after_plop_was_killed() {
    let name = crate::partial::hex(&Id::random().0);
    let folder = std::env::temp_dir().join(format!("plop-test-index-{name}"));
    std::fs::create_dir_all(&folder).unwrap();
    let file: PathBuf = folder.join("plop.db");
    for round in 0..6u64 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("store::library_tests::child_that_writes_until_it_is_killed")
            .args(["--exact", "--nocapture"])
            .env(DATABASE, &file)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(said.any(|line| line.unwrap().contains("it writes")));
        std::thread::sleep(std::time::Duration::from_millis(150 + round * 37));
        child.kill().unwrap();
        child.wait().unwrap();
        check_index(&Store::open(&file, |_| Ok(u64::MAX)).unwrap().db());
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn nothing_of_a_forgotten_item_stays_in_the_file() {
    let name = crate::partial::hex(&Id::random().0);
    let folder = std::env::temp_dir().join(format!("plop-test-forgotten-{name}"));
    let file = folder.join("plop.db");
    let store = Store::open(&file, |_| Ok(u64::MAX)).unwrap();
    for n in 0..50 {
        receive(&store, Some(&format!("filler {n}")), &[], &["filler.txt"]);
    }
    let secret = receive(&store, Some("Zanzibarquokka"), &[], &["wombatplatypus.txt"]);
    let has = |word: &str| {
        store
            .db()
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
        let bytes = std::fs::read(&file).unwrap().to_ascii_lowercase();
        bytes
            .windows(word.len())
            .any(|found| found == word.as_bytes())
    };
    assert!(has("zanzibarquokka") && has("wombatplatypus"));
    store.forget(&[secret]).unwrap();
    // The index has parts of words after what they share with others, so shorter ones are looked for.
    for word in [
        "zanzibarquokka",
        "nzibarquokka",
        "wombatplatypus",
        "mbatplatypus",
    ] {
        assert!(!has(word), "{word}");
    }
    drop(store);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_forgotten_item_is_still_known_and_answered_for() {
    let store = new();
    let unsettled = receive(&store, Some("a"), &["Tag"], &["a.txt"]);
    store
        .db()
        .execute("UPDATE transfers SET settled = 0, root = 'C:\\Plop'", [])
        .unwrap();
    let settled = receive(&store, Some("b"), &["Tag"], &[]);
    store.forget(&[unsettled, settled, unsettled]).unwrap();
    for id in [unsettled, settled] {
        assert!(!store.exists(&id).unwrap());
        let known = store.forgotten(&id).unwrap().unwrap();
        assert_eq!((known.id, known.settled), (id, id == settled));
        assert_eq!(known.state, TransferState::Delivered);
    }
    let left = store.unsettled_transfers().unwrap();
    assert_eq!(left, [(unsettled, Direction::Incoming)]);
    assert_eq!(store.roots().unwrap(), [PathBuf::from(r"C:\Plop")]);
    store.settle(&unsettled).unwrap();
    assert!(store.unsettled_transfers().unwrap().is_empty());
    assert!(store.roots().unwrap().is_empty());
    for table in ["item_tags", "history", "files", "pieces", "transfers"] {
        let count = format!("SELECT count(*) FROM {table}");
        let count: i64 = store.db().query_row(&count, [], |row| row.get(0)).unwrap();
        assert_eq!(count, 0, "{table}");
    }
}

#[test]
fn whats_under_way_or_dear_isnt_forgotten_by_age() {
    let store = new();
    let [old, favorite, unsettled, young] = [(); 4].map(|()| receive(&store, None, &[], &["a"]));
    for id in [old, favorite, unsettled] {
        set_time(&store, &id, 100);
    }
    set_time(&store, &young, 300);
    store.set_favorite(&[favorite], true).unwrap();
    let db = "UPDATE transfers SET settled = 0 WHERE id = ?1";
    store.db().execute(db, [blob(&unsettled)]).unwrap();
    // It began long ago, but isn't over.
    let open = receive(&store, None, &[], &["a"]);
    set_time(&store, &open, 100);
    let db = "UPDATE transfers SET finished_at = NULL WHERE id = ?1";
    store.db().execute(db, [blob(&open)]).unwrap();
    let found = store.items_before(200).unwrap();
    assert_eq!(found, [old]);
    // What was done to it since it was looked up counts.
    store.set_favorite(&found, true).unwrap();
    assert_eq!(store.forget_old(&found, 200).unwrap(), []);
    store.set_favorite(&found, false).unwrap();
    assert_eq!(store.forget_old(&[young], 200).unwrap(), []);
    assert_eq!(store.forget_old(&found, 200).unwrap(), [old]);
    assert_eq!(store.forget(&[open]).unwrap(), [], "whoever asks");
}

#[test]
fn names_of_tags_and_devices_are_found_as_they_are_now() {
    let store = new();
    receive(&store, Some("text"), &["Holiday"], &[]);
    let tag = store.tag_list().unwrap().named("Holiday").unwrap();
    store
        .change_tags(&Change::Edit {
            id: tag,
            name: Some("Vacation".into()),
            color: None,
            pinned: None,
        })
        .unwrap();
    assert_eq!((search(&store, "holiday"), search(&store, "vaca")), (0, 1));
    store.change_tags(&Change::Delete { id: tag }).unwrap();
    assert_eq!(search(&store, "vaca"), 0);
    let untagged = Query {
        untagged: true,
        ..Query::default()
    };
    assert_eq!(find(&store, &untagged).len(), 1);
}

/// An item takes several questions to read, and something may change between them.
#[test]
fn whats_read_together_is_from_the_same_moment() {
    let name = crate::partial::hex(&Id::random().0);
    let folder = std::env::temp_dir().join(format!("plop-test-moment-{name}"));
    let store = Store::open(&folder.join("plop.db"), |_| Ok(u64::MAX)).unwrap();
    let id = receive(&store, Some("hello"), &[], &["a.txt"]);
    let reading = store.reader().unwrap();
    let count = |table: &str| -> i64 {
        let sql = format!("SELECT count(*) FROM {table}");
        reading.query_row(&sql, [], |row| row.get(0)).unwrap()
    };
    assert_eq!(count("transfers"), 1);
    assert_eq!(store.forget(&[id]).unwrap(), [id]);
    assert_eq!((count("files"), count("history")), (1, 2));
    drop(reading);
    assert_eq!(store.item_details(&id).unwrap(), None);
    drop(store);
    std::fs::remove_dir_all(&folder).unwrap();
}
