//! How long the library takes with 50,000 items. It means something only on a release build:
//! `cargo test --release -p plop-core --test library_speed -- --ignored --nocapture`

mod common;

use std::time::{Duration, Instant};

use common::{Desk, until};
use plop_core::{Command, Cursor, Direction, Id, Kind, Order, Query, Reply};
use plop_fake::FakeServer;
use rusqlite::params;
use serde_json::json;

const ITEMS: usize = 50_000;
const GOAL: Duration = Duration::from_millis(100);
const WORDS: [&str; 24] = [
    "hospital",
    "invoice",
    "receipt",
    "Rome",
    "Café",
    "garden",
    "meeting",
    "photo",
    "holiday",
    "recipe",
    "Übung",
    "train",
    "ticket",
    "address",
    "tomorrow",
    "please",
    "school",
    "winter",
    "the",
    "and",
    "for",
    "with",
    "about",
    "https://example.com/some/page?id=7",
];
const ENDINGS: [&str; 10] = [
    "jpg", "png", "mp4", "pdf", "docx", "zip", "mp3", "txt", "exe", "bin",
];

/// The same numbers every time.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn words(&mut self, count: usize) -> String {
        let words: Vec<String> = (0..count)
            .map(|_| match self.below(4) {
                0 => format!("w{}", self.below(20_000)),
                _ => WORDS[self.below(WORDS.len())].to_owned(),
            })
            .collect();
        words.join(" ")
    }
}

fn id(kind: u8, number: usize) -> [u8; 16] {
    let mut id = [kind; 16];
    // Scattered, as real ones are.
    let scattered = (number as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    id[..8].copy_from_slice(&scattered.to_be_bytes());
    id
}

fn fill(desk: &Desk) {
    let mut db = rusqlite::Connection::open(desk.options.data_folder.join("plop.db")).unwrap();
    let change = db.transaction().unwrap();
    let mut numbers = Numbers(42);
    for item in 0..ITEMS {
        let (is_sent, at) = (numbers.below(3) == 0, 1_600_000_000 + item as i64 * 3_700);
        let length = [0, 5, 20, 60, 400][numbers.below(5)];
        let text = (length > 0).then(|| numbers.words(length));
        let files = numbers.below(4) + usize::from(length == 0);
        let device = numbers.below(6);
        // The kinds are the engine's to work out; any bits will do for the time it takes.
        let kinds = 1 << numbers.below(9);
        change
            .prepare_cached(
                "INSERT INTO transfers (id, direction, account, peer, peer_name, state, settled,
                    text, tags, total_bytes, done_bytes, created_at, added_at, finished_at,
                    chunk_size, key_no, manifest_hash, favorite, unread, kinds)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'delivered', 1, ?6, '[]', 9, 9, ?7, ?7, ?7, 0, 1, ?8,
                    ?9, ?10, ?11)",
            )
            .unwrap()
            .execute(params![
                id(1, item),
                if is_sent { "outgoing" } else { "incoming" },
                id(2, 0),
                id(3, device),
                format!("Device {device}"),
                text,
                at,
                [0u8; 32],
                numbers.below(50) == 0,
                !is_sent && numbers.below(20) == 0,
                kinds
            ])
            .unwrap();
        for position in 0..files {
            let ending = ENDINGS[numbers.below(ENDINGS.len())];
            let name = format!("{}.{ending}", numbers.words(2).replace('/', "-"));
            let sql = "INSERT INTO files VALUES (?1, ?2, ?3, 9, NULL, NULL, ?4, ?5)";
            let path = format!(r"C:\Nowhere\{item}\{name}");
            let mut insert = change.prepare_cached(sql).unwrap();
            insert
                .execute(params![id(1, item), position as i64, name, path, ending])
                .unwrap();
        }
        for _ in 0..numbers.below(3) {
            let sql = "INSERT OR IGNORE INTO item_tags VALUES (?1, ?2, ?3)";
            let mut insert = change.prepare_cached(sql).unwrap();
            insert
                .execute(params![id(1, item), id(9, numbers.below(200)), at])
                .unwrap();
        }
    }
    change.commit().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes a while, and means something only on a release build"]
async fn every_question_is_answered_quickly() {
    // Nothing is forgotten by age without a server that has the same time.
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    // The server has to know the tags too, or they would count as deleted.
    let create = |tag: usize| {
        let id: Id = plop_protocol::Fixed(id(9, tag));
        json!({"op": "create", "id": id, "name": format!("tag {tag}"), "pinned": tag < 3})
    };
    for some in (0..200).map(create).collect::<Vec<_>>().chunks(100) {
        server.change_tags(&desk.account().0, some);
    }
    while desk.engine().tags().await.unwrap().len() < 200 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    desk.stop();
    fill(&desk);
    let started = Instant::now();
    desk.start();
    println!("start: {:?}", started.elapsed());
    desk.until_online().await;
    until(|| server.count("GET tags?after=200") > 0).await;
    let size = std::fs::metadata(desk.options.data_folder.join("plop.db"));
    println!("database: {} MB", size.unwrap().len() >> 20);

    let all = Query::default();
    let text = |text: &str| Query {
        text: text.into(),
        ..Query::default()
    };
    let tagged = Query {
        tags: vec![plop_protocol::Fixed(id(9, 7))],
        ..Query::default()
    };
    let queries = [
        ("everything", all.clone()),
        (
            "oldest first",
            Query {
                order: Order::OldestFirst,
                ..all.clone()
            },
        ),
        ("a rare word", text("w1234 ")),
        ("a frequent word", text("hospital")),
        ("one letter", text("w")),
        ("four words", text("hospital garden cafe w1")),
        ("a device's name", text("device 3")),
        ("a tag's name", text("tag 17")),
        ("nothing like it", text("xyzzy")),
        (
            "a kind",
            Query {
                kinds: vec![Kind::Image, Kind::Archive],
                ..all.clone()
            },
        ),
        (
            "formats",
            Query {
                formats: vec!["pdf".into(), "zip".into()],
                ..all.clone()
            },
        ),
        (
            "a device",
            Query {
                devices: vec![plop_protocol::Fixed(id(3, 2))],
                ..all.clone()
            },
        ),
        ("a tag", tagged.clone()),
        (
            "untagged",
            Query {
                untagged: true,
                ..all.clone()
            },
        ),
        (
            "favorites",
            Query {
                favorites: true,
                ..all.clone()
            },
        ),
        (
            "unread",
            Query {
                unread: true,
                ..all.clone()
            },
        ),
        (
            "a month",
            Query {
                from: Some(1_700_000_000),
                until: Some(1_702_600_000),
                ..all.clone()
            },
        ),
        (
            "all at once",
            Query {
                direction: Some(Direction::Incoming),
                kinds: vec![Kind::Image],
                formats: vec!["jpg".into()],
                devices: vec![plop_protocol::Fixed(id(3, 2))],
                ..text("the")
            },
        ),
    ];
    let mut slow = vec![];
    let mut note = |what: String, took: Duration| {
        println!("{:>7.1} ms  {what}", took.as_secs_f64() * 1e3);
        if took > GOAL {
            slow.push(what);
        }
    };
    let engine = desk.engine();
    for (what, query) in &queries {
        let started = Instant::now();
        let page = engine.library(query.clone(), None, 50).await.unwrap();
        note(format!("{what}: a page"), started.elapsed());
        let started = Instant::now();
        let count = engine.library_count(query.clone()).await.unwrap();
        note(format!("{what}: the count, {count}"), started.elapsed());
        assert_eq!(page.items.len() as u64, count.min(50));
        let started = Instant::now();
        let days = engine.library_days(query.clone()).await.unwrap();
        note(
            format!("{what}: the days, {}", days.len()),
            started.elapsed(),
        );
        assert_eq!(days.iter().map(|day| day.count).sum::<u64>(), count);
    }
    let middle = Cursor {
        at: 1_600_000_000 + 25_000 * 3_700,
        id: plop_protocol::Fixed([0; 16]),
    };
    let started = Instant::now();
    let page = engine.library(all, Some(middle), 50).await.unwrap();
    note("a page in the middle".into(), started.elapsed());
    let ids: Vec<Id> = page.items.iter().map(|item| item.id).collect();
    let started = Instant::now();
    engine.item(ids[0]).await.unwrap().unwrap();
    note("one item".into(), started.elapsed());
    let started = Instant::now();
    engine.look_for_files(ids.clone()).await.unwrap();
    note("the files of a page".into(), started.elapsed());
    let started = Instant::now();
    engine.library_choices().await.unwrap();
    note("what to filter by".into(), started.elapsed());
    let started = Instant::now();
    assert_eq!(engine.tags().await.unwrap().len(), 200);
    note("the tags".into(), started.elapsed());
    let started = Instant::now();
    assert_eq!(engine.quick_tags().await.unwrap().len(), 3);
    note("the quick tags".into(), started.elapsed());
    let started = Instant::now();
    engine.suggest_tags("ta".into()).await.unwrap();
    note("suggested tags".into(), started.elapsed());

    let (items, add) = (ids.clone(), vec![plop_protocol::Fixed(id(9, 1))]);
    let started = Instant::now();
    let remove = vec![];
    desk.run(Command::SetTags { items, add, remove }).await;
    note("tagging a page".into(), started.elapsed());
    assert_eq!(slow, Vec::<String>::new(), "took longer than {GOAL:?}");

    // These may take longer: they're asked for once, or done in the background.
    let started = Instant::now();
    desk.run(Command::Forget { items: ids }).await;
    println!("forgetting a page: {:?}", started.elapsed());
    let started = Instant::now();
    let path = desk.folder.0.join("library.json");
    let exported = desk.run(Command::ExportLibrary { path }).await;
    println!("the export: {:?}", started.elapsed());
    assert_eq!(exported, Reply::Exported { items: 49_950 });

    let until = 1_600_000_000 + 2_000 * 3_700;
    let now = std::time::SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap()
        .as_secs();
    let days = Some(((now - until) / (24 * 3600)) as u32);
    let started = Instant::now();
    let tidying = desk.run(Command::SetLibraryKeeps { days });
    let mut longest = Duration::ZERO;
    let asking = async {
        loop {
            let asked = Instant::now();
            engine.library(Query::default(), None, 50).await.unwrap();
            longest = longest.max(asked.elapsed());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        _ = tidying => {}
        () = asking => {}
    }
    println!("forgetting 2,000 old items: {:?}", started.elapsed());
    println!("the longest wait for a page meanwhile: {longest:?}");
}
