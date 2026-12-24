//! Bringing a database of v0.2.0 up to this version: whole, or not at all.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use rusqlite::types::Value;

use super::*;
use crate::view::{Item, Kind, Query};

/// Made by v0.2.0's own code: each kind of transfer, in each state that stays.
const V0_2_0: &str = include_str!("../../tests/data/v0.2.0.sql");
/// The tags in it, each spelling of one counted once.
const TAGS: [&str; 5] = ["Café", "Family", "Später", "Trip to Rome", "Work"];
/// Tells the child where to stop, and which file to open.
const STOP_AT: &str = "PLOP_TEST_STOP_AT";
const DATABASE: &str = "PLOP_TEST_DATABASE";
/// How much SQLite does between two of the points where it can be stopped.
const STEPS: i32 = 20;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let name = crate::partial::hex(&Id::random().0);
        let folder = std::env::temp_dir().join(format!("plop-test-upgrade-{name}"));
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    fn database(&self) -> PathBuf {
        let file = self.0.join("plop.db");
        for old in ["plop.db", "plop.db-wal", "plop.db-shm"] {
            let _ = std::fs::remove_file(self.0.join(old));
        }
        let db = Connection::open(&file).unwrap();
        db.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        db.execute_batch(V0_2_0).unwrap();
        file
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn has_room(_: &Path) -> io::Result<u64> {
    Ok(u64::MAX)
}

type Rows = Vec<Vec<Value>>;

/// Every value v0.2.0 recorded, by table and column.
fn old_values(db: &Connection) -> Vec<(String, Rows)> {
    let old = Connection::open_in_memory().unwrap();
    old.execute_batch(V0_2_0).unwrap();
    let tables = "SELECT name FROM sqlite_schema WHERE type = 'table'";
    let mut tables = old.prepare(tables).unwrap();
    let tables = tables.query_map([], |row| row.get::<_, String>(0)).unwrap();
    let values = tables.map(|table| {
        let table = table.unwrap();
        let columns = format!("SELECT name FROM pragma_table_info('{table}')");
        let mut columns = old.prepare(&columns).unwrap();
        let columns = columns.query_map([], |row| row.get(0)).unwrap();
        let columns: Vec<String> = columns.collect::<Result<_, _>>().unwrap();
        let all = columns.join(", ");
        let sql = format!("SELECT {all} FROM {table} ORDER BY {all}");
        let mut query = db.prepare(&sql).unwrap();
        let read = |row: &Row<'_>| (0..columns.len()).map(|at| row.get(at)).collect();
        let rows = query.query_map([], read).unwrap();
        (table, rows.collect::<Result<_, _>>().unwrap())
    });
    values.collect()
}

fn version(db: &Connection) -> i64 {
    db.query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap()
}

fn tag_names(store: &Store) -> Vec<String> {
    let list = store.tag_list().unwrap();
    let mut names: Vec<String> = list.live().map(|(_, tag)| tag.name.clone()).collect();
    names.sort();
    names
}

fn found(store: &Store, text: &str) -> Vec<Item> {
    let query = Query {
        text: text.into(),
        ..Query::default()
    };
    store.find_items(&query, None, 100).unwrap().0
}

fn check_upgraded(file: &Path, before: &[(String, Rows)]) {
    let store = Store::open(file, has_room).unwrap();
    assert_eq!(version(&store.db()), 3);
    // Not one value changed, those of a half received and an unsettled transfer included.
    assert_eq!(old_values(&store.db()), before);
    assert_eq!(tag_names(&store), TAGS);
    assert_eq!(store.unheard_changes(0, 100).unwrap().len(), TAGS.len());
    assert_eq!(store.recent_transfers().unwrap().len(), 7);
    assert_eq!(found(&store, "").len(), 5, "two are still on their way");
    assert_eq!(found(&store, "cafe plans").len(), 1);
}

#[test]
fn a_database_of_v0_2_0_comes_through_whole() {
    let folder = Folder::new();
    let file = folder.database();
    let before = old_values(&Connection::open(&file).unwrap());
    assert!(before.iter().all(|(table, rows)| {
        !rows.is_empty() || panic!("{table} should have something to lose")
    }));
    check_upgraded(&file, &before);

    // Opening it again changes nothing.
    check_upgraded(&file, &before);
    let store = Store::open(&file, has_room).unwrap();
    let everything = found(&store, "");
    assert!(everything.iter().all(|item| item.read && !item.favorite));
    let item = |text| {
        let mut items = found(&store, text);
        assert_eq!(items.len(), 1, "{text}");
        items.remove(0)
    };
    let menu = item("menu.pdf");
    assert_eq!(menu.kinds, [Kind::Text, Kind::Link, Kind::Document]);
    assert_eq!(menu.tags.len(), 2);
    assert_eq!(menu.links, ["https://example.com/menu"]);
    assert_eq!(item("photo").kinds, [Kind::Image, Kind::Program]);
    assert_eq!(item("notes.txt SPAT").tags.len(), 2);
    let work = menu.tags.iter().find(|tag| {
        let list = store.tag_list().unwrap();
        list.0[*tag].name == "Work"
    });
    let tagged = Query {
        tags: vec![*work.unwrap()],
        ..Query::default()
    };
    assert_eq!(
        store.count_items(&tagged).unwrap(),
        3,
        "however it was spelled"
    );
}

#[test]
fn what_the_old_plops_import_added_comes_through_too() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(V0_2_0).unwrap();
    let add = |id: u8, text: Option<&str>, tags: &str, folder: &str| {
        db.execute(
            "INSERT INTO transfers (id, direction, account, peer, peer_name, state, settled, text,
                tags, total_bytes, done_bytes, created_at, added_at, finished_at, folder,
                chunk_size, key_no, manifest_hash)
             VALUES (?1, 'incoming', ?1, ?1, 'Old Plop', 'delivered', 1, ?2, ?3, 0, 0, 5, 5, 5, ?4,
                0, 0, ?5)",
            params![[id; 16], text, tags, folder, [id; 32]],
        )
        .unwrap();
    };
    add(1, None, r#"["recipes"]"#, r"C:\Plop\recipes");
    add(2, Some("soup"), r#"["recipes"]"#, r"C:\Plop\recipes");
    add(3, Some("cake"), "not JSON", r"C:\Plop\2025-05-01_0a1b2c3d");
    db.execute(
        "INSERT INTO files VALUES (?1, 0, '2025-05-01_0a1b2c3d_soup.JPG', 7, 'image/jpeg', 5,
            'C:\\Plop\\recipes\\2025-05-01_0a1b2c3d_soup.JPG')",
        [[1u8; 16]],
    )
    .unwrap();
    let store = Store::prepare(db).unwrap();
    let soup = found(&store, "old plop soup");
    assert_eq!(soup.len(), 2);
    assert!(soup.iter().all(|item| item.tags.len() == 1));
    assert_eq!(found(&store, "recipes").len(), 2, "by their tag");
    let picture = soup.iter().find(|item| item.file_count == 1).unwrap();
    assert_eq!(picture.kinds, [Kind::Image]);
    let formats = store.format_choices().unwrap();
    assert!(formats.iter().any(|f| f.format == "jpg" && f.count == 2));
    let cake = found(&store, "cake");
    assert_eq!((cake.len(), cake[0].tags.len()), (1, 0));
}

fn files(folder: &Folder) -> Vec<String> {
    let files = std::fs::read_dir(&folder.0).unwrap();
    let mut names: Vec<String> = files
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn an_upgrade_leaves_a_copy_to_go_back_to() {
    let folder = Folder::new();
    let file = folder.database();
    let numbers = |db: &Connection| {
        let mut query = db.prepare("SELECT rowid, id FROM transfers ORDER BY 1");
        let query = query.as_mut().unwrap();
        let read = |row: &Row<'_>| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?));
        let rows = query.query_map([], read).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    };
    // Still in the log when it's copied, and with a gap that a copy could close.
    let db = Connection::open(&file).unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys = OFF; DELETE FROM transfers WHERE rowid = 1; DELETE FROM files",
    )
    .unwrap();
    let (before, numbered) = (old_values(&db), numbers(&db));
    // What's left of a try that was cut off.
    std::fs::write(folder.0.join("plop.v2.db.part"), "half of it").unwrap();
    std::fs::write(folder.0.join("plop.v2.db.part-journal"), "half of it").unwrap();
    drop(Store::open(&file, has_room).unwrap());
    drop(db);
    assert_eq!(files(&folder), ["plop.db", "plop.v2.db"]);

    // Opening the upgraded one neither takes its place nor makes another.
    let copy = folder.0.join("plop.v2.db");
    let bytes = std::fs::read(&copy).unwrap();
    drop(Store::open(&file, has_room).unwrap());
    assert!(std::fs::read(&copy).unwrap() == bytes);
    assert_eq!(files(&folder), ["plop.db", "plop.v2.db"]);
    let copy = Connection::open(&copy).unwrap();
    assert_eq!(version(&copy), 2);
    assert_eq!((old_values(&copy), numbers(&copy)), (before, numbered));
    let sound: String = copy
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(sound, "ok");
}

#[test]
fn a_database_is_upgraded_without_a_copy_if_there_is_no_room() {
    let folder = Folder::new();
    for no_room in [
        |_: &Path| Ok(1 << 20),
        |_: &Path| Err(io::ErrorKind::Other.into()),
    ] {
        let file = folder.database();
        let store = Store::open(&file, no_room).unwrap();
        assert_eq!(version(&store.db()), 3);
        drop(store);
        assert_eq!(files(&folder), ["plop.db"]);
    }
    // Nor does something in the copy's place stop it.
    let file = folder.database();
    std::fs::create_dir(folder.0.join("plop.v2.db")).unwrap();
    assert_eq!(version(&Store::open(&file, has_room).unwrap().db()), 3);
    assert_eq!(files(&folder), ["plop.db", "plop.v2.db"]);
}

#[test]
fn a_new_database_has_no_copy() {
    let folder = Folder::new();
    drop(Store::open(&folder.0.join("plop.db"), has_room).unwrap());
    assert_eq!(files(&folder), ["plop.db"]);
}

/// Opens a database, and stops for good at a point of the upgrade, or just before it's saved.
/// Returns how many points there were.
fn open_until(file: &Path, stop_at: Option<u32>) -> u32 {
    let points = Arc::new(AtomicU32::new(0));
    let stop = || {
        println!("stopped here");
        loop {
            std::thread::park();
        }
    };
    let mut db = Connection::open(file).unwrap();
    let count = points.clone();
    db.progress_handler(
        STEPS,
        Some(move || {
            if Some(count.fetch_add(1, Ordering::Relaxed)) == stop_at {
                stop();
            }
            false
        }),
    )
    .unwrap();
    db.commit_hook(Some(move || {
        if stop_at == Some(u32::MAX) {
            stop();
        }
        false
    }))
    .unwrap();
    Store::prepare(db).unwrap();
    points.load(Ordering::Relaxed)
}

/// Not a test of its own: `a_killed_upgrade_starts_over` runs it in another process.
#[test]
fn child_that_is_killed() {
    if let (Ok(file), Ok(at)) = (std::env::var(DATABASE), std::env::var(STOP_AT)) {
        open_until(Path::new(&file), Some(at.parse().unwrap()));
        println!("never stopped");
    }
}

#[test]
fn a_killed_upgrade_starts_over() {
    let folder = Folder::new();
    let points = open_until(&folder.database(), None);
    assert!(points > 10, "only {points}");
    let some = (1..10).map(|tenth| points * tenth / 10);
    for stop_at in some.chain([0, points - 1, u32::MAX]) {
        let file = folder.database();
        let before = old_values(&Connection::open(&file).unwrap());
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "store::upgrade_tests::child_that_is_killed"])
            .arg("--nocapture")
            .env(DATABASE, &file)
            .env(STOP_AT, stop_at.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = BufReader::new(child.stdout.take().unwrap()).lines();
        let stopped = said.any(|line| line.unwrap().contains("stopped here"));
        assert!(stopped, "at {stop_at} of {points}");
        child.kill().unwrap();
        child.wait().unwrap();

        let db = Connection::open(&file).unwrap();
        assert_eq!(version(&db), 2, "nothing of it is there");
        assert_eq!(old_values(&db), before);
        assert!(db.prepare("SELECT 1 FROM tags").is_err());
        drop(db);
        check_upgraded(&file, &before);
    }
}
