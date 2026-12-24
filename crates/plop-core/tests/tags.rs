//! One list of tags for every device, also after being away.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{Desk, Phone, join_by_link, until};
use plop_core::{
    Command, Id, Notice, ProblemKind, Query, Reply, TagChange, TagColor, TransferState,
};
use plop_fake::{FakeServer, Verdict};
use serde_json::json;

async fn start() -> (FakeServer, Desk) {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    (server, desk)
}

async fn two_desks() -> (FakeServer, Desk, Desk) {
    let (server, mut one) = start().await;
    let mut two = Desk::new();
    join_by_link(&mut one, &mut two).await;
    (server, one, two)
}

async fn create(desk: &Desk, name: &str) -> Id {
    let create = Command::CreateTag {
        name: name.into(),
        color: None,
    };
    match desk.run(create).await {
        Reply::Tag(tag) => tag,
        other => panic!("{other:?}"),
    }
}

async fn rename(desk: &Desk, tag: Id, name: &str) {
    let change = TagChange::Name(name.into());
    desk.run(Command::ChangeTag { tag, change }).await;
}

/// Something in the library to put tags on. It waits for a device that never fetches it.
async fn item(desk: &Desk, to: Id, tags: &[&str]) -> Id {
    let sent = desk.run(Command::Send {
        to,
        text: Some("something".into()),
        tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        files: vec![],
    });
    match sent.await {
        Reply::Sending(id) => id,
        other => panic!("{other:?}"),
    }
}

async fn put(desk: &Desk, item: Id, tag: Id) {
    let (items, add, remove) = (vec![item], vec![tag], vec![]);
    desk.run(Command::SetTags { items, add, remove }).await;
}

/// The names of the tags an item has.
async fn names_on(desk: &Desk, item: &Id) -> Vec<String> {
    let tags = desk.engine().tags().await.unwrap();
    let found = desk.engine().item(*item).await.unwrap().unwrap();
    let on = |id: &Id| tags.iter().find(|tag| tag.id == *id).unwrap().name.clone();
    found.item.tags.iter().map(on).collect()
}

/// Keeps every device from the tags, as if it were offline.
fn be_away(server: &FakeServer) {
    server.judge(|request| match request.contains(" tags") {
        true => Verdict::Refuse(503, "unavailable"),
        false => Verdict::Pass,
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_reaches_the_other_devices() {
    let (server, one, two) = two_desks().await;
    let account = one.account().0;
    let work = create(&one, "  Work  stuff ").await;
    two.until_tags(&[("Work stuff", 0)]).await;
    assert_eq!(two.tag("Work stuff").await, work, "with the same ID");
    let color = TagChange::Color(Some(TagColor::Teal));
    two.run(Command::ChangeTag {
        tag: work,
        change: color,
    })
    .await;
    let pinned = TagChange::Pinned(true);
    two.run(Command::ChangeTag {
        tag: work,
        change: pinned,
    })
    .await;
    rename(&two, work, "Job").await;
    one.until_tags(&[("Job", 0)]).await;
    until(|| server.tags(&account)[0].pinned).await;
    until(|| server.tags(&account)[0].name == "Job").await;
    let tag = one.engine().tags().await.unwrap().remove(0);
    assert_eq!((tag.color, tag.pinned), (Some(TagColor::Teal), true));
    one.run(Command::DeleteTag { tag: work }).await;
    two.until_tags(&[]).await;
    assert_eq!(server.tags(&account)[0].state, "deleted");
    // A color this version doesn't know is none.
    let new = json!({"op": "create", "id": Id::random(), "name": "New", "color": "mauve"});
    assert!(server.change_tags(&account, &[new])[0]["tag"].is_object());
    one.until_tags(&[("New", 0)]).await;
    assert_eq!(one.engine().tags().await.unwrap()[0].color, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn names_that_cant_be_are_refused() {
    let (_server, desk) = start().await;
    let work = create(&desk, "Work").await;
    assert_eq!(create(&desk, "WORK").await, work, "it's there already");
    let home = create(&desk, "Home").await;
    let refused = |command| async {
        let refused = desk.engine().run(command).await;
        refused.unwrap_err()
    };
    let named = |name: &str| Command::CreateTag {
        name: name.into(),
        color: None,
    };
    for bad in ["", " \u{a0} ", &"x".repeat(51)] {
        assert_eq!(refused(named(bad)).await.kind, ProblemKind::Refused);
    }
    create(&desk, &"ä".repeat(50)).await;
    let taken = Command::ChangeTag {
        tag: home,
        change: TagChange::Name("work".into()),
    };
    assert_eq!(refused(taken).await.kind, ProblemKind::TagExists(work));
    let itself = Command::MergeTags {
        tag: home,
        into: home,
    };
    assert_eq!(refused(itself).await.kind, ProblemKind::Refused);
    rename(&desk, home, "HOME").await;
    let names = desk.tags().await;
    assert!(names.iter().any(|(name, _)| name == "HOME"));
}

/// Both desks change tags while they're away, then come back in one order or the other.
async fn after_coming_back(one_first: bool) -> (Vec<(String, u64)>, Vec<Notice>) {
    let (server, mut one, mut two) = two_desks().await;
    let account = one.account().0;
    let phone = Phone::stranger(&server, &mut one).await.id;
    let _ = phone;
    let old = [
        create(&one, "Work").await,
        create(&one, "Home").await,
        create(&one, "Trip").await,
        create(&one, "Old").await,
    ];
    two.until_tags(&[("Home", 0), ("Old", 0), ("Trip", 0), ("Work", 0)])
        .await;
    let [work, home, trip, gone] = old;
    let (for_two, for_one) = (two.account().1, one.account().1);
    let from_one = item(&one, for_two, &[]).await;
    let from_two = item(&two, for_one, &[]).await;
    for tag in old {
        put(&one, from_one, tag).await;
        put(&two, from_two, tag).await;
    }

    be_away(&server);
    // The first one: the same new name as the other, a merge, and a rename.
    let mine = create(&one, "Garden").await;
    put(&one, from_one, mine).await;
    one.run(Command::MergeTags {
        tag: work,
        into: home,
    })
    .await;
    rename(&one, trip, "Journey").await;
    // The second one: a new tag, a rename of what's merged, a deletion, a change of what's renamed.
    let theirs = create(&two, "GARDEN").await;
    assert_ne!(mine, theirs);
    put(&two, from_two, theirs).await;
    rename(&two, work, "Job").await;
    two.run(Command::DeleteTag { tag: gone }).await;
    two.run(Command::ChangeTag {
        tag: trip,
        change: TagChange::Pinned(true),
    })
    .await;
    // Everything shows at once, before the server knows any of it.
    assert_eq!(
        names_on(&one, &from_one).await,
        ["Garden", "Home", "Journey", "Old"]
    );
    assert_eq!(
        names_on(&two, &from_two).await,
        ["GARDEN", "Home", "Job", "Trip"]
    );
    assert_eq!(server.tags(&account).len(), 4);

    let (first, last) = match one_first {
        true => (&mut one, &mut two),
        false => (&mut two, &mut one),
    };
    last.stop();
    server.stop_judging();
    let posts = server.count("POST tags");
    first.start();
    until(|| server.count("POST tags") > posts).await;
    until(|| server.tags(&account).len() == 5).await;
    last.start();
    until(|| server.count("POST tags") > posts + 1).await;
    let alike = async || {
        let (a, b) = (one.engine().tags().await, two.engine().tags().await);
        let (mut a, mut b) = (a.unwrap(), b.unwrap());
        a.iter_mut().chain(&mut b).for_each(|tag| tag.count = 0);
        a == b && a.len() == 3
    };
    for _ in 0..400 {
        if alike().await {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        alike().await,
        "{:?} {:?}",
        one.tags().await,
        two.tags().await
    );
    let pinned = one.engine().tags().await.unwrap();
    assert!(pinned.iter().any(|tag| tag.id == trip && tag.pinned));
    assert_eq!(
        names_on(&one, &from_one).await,
        names_on(&two, &from_two).await
    );
    // Nothing is left to be sent.
    let posts = server.count("POST tags");
    server.cut_events();
    let asked = server.count("GET tags");
    until(|| server.count("GET tags") >= asked + 2).await;
    assert_eq!(server.count("POST tags"), posts);
    (one.tags().await, two.notices)
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_that_were_away_agree_when_the_first_comes_back_first() {
    let (tags, _) = after_coming_back(true).await;
    // The rename came after the merge, so it changed nothing.
    let wanted = [("Garden", 1), ("Home", 1), ("Journey", 1)];
    assert_eq!(tags, wanted.map(|(name, n)| (name.to_owned(), n)));
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_that_were_away_agree_when_the_second_comes_back_first() {
    let (tags, _) = after_coming_back(false).await;
    let wanted = [("GARDEN", 1), ("Home", 1), ("Journey", 1)];
    assert_eq!(tags, wanted.map(|(name, n)| (name.to_owned(), n)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rename_to_a_name_that_was_taken_meanwhile_is_undone_and_told() {
    let (server, mut one) = start().await;
    let account = one.account().0;
    let work = create(&one, "Work").await;
    until(|| server.tags(&account).len() == 1).await;
    be_away(&server);
    rename(&one, work, "Job").await;
    assert_eq!(one.tags().await, [("Job".to_owned(), 0)]);
    let other = Id::random();
    server.change_tags(
        &account,
        &[json!({"op": "create", "id": other, "name": "job"})],
    );
    server.stop_judging();
    let undone = Notice::TagNotRenamed {
        tag: work,
        name: "Job".into(),
        existing: other,
    };
    one.until_notice("word of it", |n| *n == undone).await;
    one.until_tags(&[("job", 0), ("Work", 0)]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_done_to_a_new_tag_is_done_to_the_one_that_had_its_name() {
    let (server, one) = start().await;
    let account = one.account().0;
    be_away(&server);
    let mine = create(&one, "Work").await;
    let change = TagChange::Color(Some(TagColor::Green));
    one.run(Command::ChangeTag { tag: mine, change }).await;
    let theirs = Id::random();
    let create = json!({"op": "create", "id": theirs, "name": "work"});
    server.change_tags(&account, &[create]);
    server.stop_judging();
    until(|| server.tags(&account)[0].color.as_deref() == Some("green")).await;
    one.until_tags(&[("work", 0)]).await;
    let tags = one.engine().tags().await.unwrap();
    assert_eq!((tags[0].id, tags[0].color), (theirs, Some(TagColor::Green)));
}

#[tokio::test(flavor = "multi_thread")]
async fn trouble_with_tags_holds_up_nothing_else() {
    let server = FakeServer::start().await;
    // Any wait for another try is longer than this test.
    let mut desk = Desk::with(|options| {
        options.timing.first_retry = Duration::from_secs(60);
        options.timing.longest_retry = Duration::from_secs(60);
    });
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    be_away(&server);
    let asked = server.count("POST tags") + server.count("GET tags");
    create(&desk, "Work").await;
    // The second time it does wait, since the connection's own news was heard the first time.
    until(|| server.count("POST tags") + server.count("GET tags") >= asked + 2).await;
    for text in ["one", "two"] {
        let id = phone.send(&phone.pack(&desk, Some(text), &[]));
        desk.until_state(&id, TransferState::Delivered).await;
    }
    let sent = desk.send(phone.id, Some("three"), vec![]).await;
    desk.until_state(&sent, TransferState::Sent).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_says_how_long_the_tags_wait() {
    let (server, desk) = start().await;
    let account = desk.account().0;
    let tries = Arc::new(AtomicUsize::new(0));
    let count = tries.clone();
    server.judge(move |request| match request.contains(" tags") {
        true => {
            count.fetch_add(1, Ordering::Relaxed);
            Verdict::RefuseFor(429, "rate_limited", 2)
        }
        false => Verdict::Pass,
    });
    create(&desk, "Work").await;
    let tries = || tries.load(Ordering::Relaxed);
    until(|| tries() > 0).await;
    // Neither a new connection nor another change is a reason to ask sooner.
    server.cut_events();
    create(&desk, "Home").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(tries(), 1);
    server.stop_judging();
    until(|| server.tags(&account).len() == 2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_whose_answer_was_lost_is_made_once() {
    let (server, one) = start().await;
    let account = one.account().0;
    let mut lost = false;
    server.judge(move |request| match request.starts_with("POST tags") {
        true if !std::mem::replace(&mut lost, true) => Verdict::LoseAnswer,
        _ => Verdict::Pass,
    });
    create(&one, "Work").await;
    until(|| server.count("POST tags") >= 2).await;
    one.until_tags(&[("Work", 0)]).await;
    assert_eq!(server.tags(&account).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whole_list_takes_away_what_it_lacks_after_its_merges() {
    let (server, mut desk) = start().await;
    let (account, _) = desk.account();
    let phone = Phone::new(&server, &mut desk).await.id;
    let thing = item(&desk, phone, &["Gone", "Merged", "Kept", "Chained"]).await;
    desk.until_tags(&[("Chained", 1), ("Gone", 1), ("Kept", 1), ("Merged", 1)])
        .await;
    until(|| server.tags(&account).len() == 4).await;
    let [gone, merged, kept, chained] = [
        desk.tag("Gone").await,
        desk.tag("Merged").await,
        desk.tag("Kept").await,
        desk.tag("Chained").await,
    ];
    // Known to the server, but nobody told this device.
    until(|| server.count("GET tags?after=4") > 0).await;
    desk.stop();
    let new = Id::random();
    server.change_tags(
        &account,
        &[
            json!({"op": "create", "id": new, "name": "New"}),
            json!({"op": "merge", "id": merged, "into": new}),
            json!({"op": "delete", "id": gone}),
        ],
    );
    server.forget_gone_tags(&account);
    // The merge itself was forgotten, so that one is lost, but this one is still known.
    server.change_tags(
        &account,
        &[json!({"op": "merge", "id": chained, "into": kept})],
    );
    desk.start();
    desk.until_tags(&[("Kept", 1), ("New", 0)]).await;
    assert_eq!(names_on(&desk, &thing).await, ["Kept"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merged_tag_takes_its_items_along() {
    let (server, mut desk) = start().await;
    let (account, _) = desk.account();
    let phone = Phone::new(&server, &mut desk).await.id;
    let thing = item(&desk, phone, &["A", "B"]).await;
    until(|| server.tags(&account).len() == 2).await;
    let (a, b, c) = (desk.tag("A").await, desk.tag("B").await, Id::random());
    until(|| server.count("GET tags?after=2") > 0).await;
    desk.stop();
    server.change_tags(
        &account,
        &[
            json!({"op": "create", "id": c, "name": "C"}),
            json!({"op": "merge", "id": a, "into": b}),
            json!({"op": "merge", "id": b, "into": c}),
        ],
    );
    desk.start();
    desk.until_tags(&[("C", 1)]).await;
    assert_eq!(names_on(&desk, &thing).await, ["C"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tag_put_on_an_item_stays_when_a_merge_into_it_fails() {
    let (server, mut desk) = start().await;
    let (account, _) = desk.account();
    let phone = Phone::new(&server, &mut desk).await.id;
    let thing = item(&desk, phone, &["Old"]).await;
    let (old, new) = (desk.tag("Old").await, create(&desk, "New").await);
    until(|| server.tags(&account).len() == 2).await;
    be_away(&server);
    let merge = Command::MergeTags {
        tag: old,
        into: new,
    };
    desk.run(merge).await;
    // It shows this tag already, but only because of the merge.
    put(&desk, thing, new).await;
    assert_eq!(desk.tags().await, [("New".to_owned(), 1)]);
    server.change_tags(&account, &[json!({"op": "delete", "id": old})]);
    let asked = server.count("GET tags");
    server.stop_judging();
    until(|| server.count("GET tags") > asked).await;
    until(|| server.count("GET tags?after=3") > 0).await;
    assert_eq!(names_on(&desk, &thing).await, ["New"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_tags_gets_them_once_it_can() {
    let server = FakeServer::start().await;
    server.keep_tags(false);
    let mut desk = Desk::new();
    desk.register(&server).await;
    let (account, _) = desk.account();
    let phone = Phone::new(&server, &mut desk).await.id;
    let thing = item(&desk, phone, &["Work", "work", " Work "]).await;
    let home = create(&desk, "Home").await;
    put(&desk, thing, home).await;
    rename(&desk, home, "House").await;
    assert_eq!(names_on(&desk, &thing).await, ["House", "Work"]);
    assert_eq!(server.count("POST tags") + server.count("GET tags"), 0);

    // It's updated. Another device has made one of these tags there already.
    desk.stop();
    server.keep_tags(true);
    let work = Id::random();
    server.change_tags(
        &account,
        &[json!({"op": "create", "id": work, "name": "WORK"})],
    );
    desk.start();
    desk.until_tags(&[("House", 1), ("WORK", 1)]).await;
    assert_eq!(
        desk.tag("WORK").await,
        work,
        "the server's own ID is used instead"
    );
    assert_eq!(names_on(&desk, &thing).await, ["House", "WORK"]);
    until(|| server.tags(&account).iter().any(|tag| tag.name == "House")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tag_without_room_stays_here_and_is_told_of_once() {
    let (server, mut desk) = start().await;
    let (account, _) = desk.account();
    let phone = Phone::new(&server, &mut desk).await.id;
    server.allow_tags(&account, 1);
    let thing = item(&desk, phone, &["First", "Second"]).await;
    let full = |n: &Notice| matches!(n, Notice::TagsFull { .. });
    desk.until_notice("word of it", full).await;
    let second = desk.tag("Second").await;
    rename(&desk, second, "Another").await;
    // Also when the server gives its whole list, which can't have that one.
    let first = desk.tag("First").await;
    server.change_tags(
        &account,
        &[
            json!({"op": "delete", "id": first}),
            json!({"op": "create", "id": Id::random(), "name": "Third"}),
        ],
    );
    desk.until_tags(&[("Another", 1), ("Third", 0)]).await;
    desk.stop();
    server.forget_changes(&account);
    let asked = server.count("GET tags");
    desk.start();
    until(|| server.count("GET tags") > asked).await;
    desk.until_online().await;
    server.cut_events();
    until(|| server.count("GET tags") >= asked + 2).await;
    assert_eq!(names_on(&desk, &thing).await, ["Another"]);
    // Once there's room, it's handed in with everything done to it.
    server.allow_tags(&account, 5);
    server.cut_events();
    until(|| {
        server
            .tags(&account)
            .iter()
            .any(|tag| tag.name == "Another")
    })
    .await;
    desk.until_online().await;
    assert_eq!(desk.notices.iter().filter(|n| full(n)).count(), 1);
    assert_eq!(names_on(&desk, &thing).await, ["Another"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_set_back_to_an_old_state_gets_the_tags_again() {
    let (server, mut desk) = start().await;
    let (account, _) = desk.account();
    let phone = Phone::new(&server, &mut desk).await.id;
    let thing = item(&desk, phone, &["Work"]).await;
    let work = desk.tag("Work").await;
    until(|| server.count("GET tags?after=1") > 0).await;
    desk.stop();
    server.lose_tags(&account);
    desk.start();
    until(|| server.tags(&account).len() == 1).await;
    assert_eq!(server.tags(&account)[0].id, work);
    desk.until_tags(&[("Work", 1)]).await;
    assert_eq!(names_on(&desk, &thing).await, ["Work"]);
}

/// What was done while away has to reach a server that was set back meanwhile, whether it still
/// has the tag or not.
async fn after_the_server_was_set_back(has_tag: bool) {
    let (server, mut desk) = start().await;
    let (account, _) = desk.account();
    let phone = Phone::new(&server, &mut desk).await.id;
    let empty = server.back_up_tags(&account);
    let thing = item(&desk, phone, &["Work"]).await;
    let work = desk.tag("Work").await;
    until(|| server.tags(&account).len() == 1).await;
    let with_work = server.back_up_tags(&account);
    for name in ["Home", "Trip"] {
        create(&desk, name).await;
    }
    until(|| server.count("GET tags?after=3") > 0).await;
    be_away(&server);
    rename(&desk, work, "Job").await;
    create(&desk, "New").await;
    let home = desk.tag("Home").await;
    let color = TagChange::Color(Some(TagColor::Teal));
    desk.run(Command::ChangeTag {
        tag: home,
        change: color,
    })
    .await;
    desk.stop();
    match has_tag {
        true => with_work(),
        false => empty(),
    }
    server.stop_judging();
    desk.start();
    // One that nothing has and nobody changed is lost with the server's state.
    desk.until_tags(&[("Home", 0), ("Job", 1), ("New", 0)])
        .await;
    until(|| server.tags(&account).len() == 3).await;
    let there = server.tags(&account);
    assert!(there.iter().any(|tag| tag.id == work && tag.name == "Job"));
    let home = there.iter().find(|tag| tag.id == home).unwrap();
    assert_eq!(home.color.as_deref(), Some("teal"));
    assert_eq!(names_on(&desk, &thing).await, ["Job"]);
    assert!(desk.notices.is_empty(), "{:?}", desk.notices);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_changed_while_a_server_lost_its_tags_reaches_it() {
    after_the_server_was_set_back(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_changed_while_a_server_was_set_back_a_little_reaches_it() {
    after_the_server_was_set_back(true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_makes_no_sense_changes_nothing() {
    let (server, mut desk) = start().await;
    let (account, _) = desk.account();
    let phone = Phone::new(&server, &mut desk).await.id;
    let thing = item(&desk, phone, &["Work"]).await;
    until(|| server.tags(&account).len() == 1).await;
    // A list without tags at all, which would mean that they were all deleted.
    until(|| server.count("GET tags?after=1") > 0).await;
    server.judge(|request| match request.starts_with("GET tags") {
        true => Verdict::Refuse(200, "nothing"),
        false => Verdict::Pass,
    });
    let asked = server.count("GET tags");
    server.cut_events();
    until(|| server.count("GET tags") >= asked + 2).await;
    assert_eq!(names_on(&desk, &thing).await, ["Work"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn names_travel_with_a_send_and_become_tags_where_it_arrives() {
    let (server, mut one, mut two) = two_desks().await;
    let account = one.account().0;
    let work = create(&one, "Work").await;
    two.until_tags(&[("Work", 0)]).await;
    let sent = item(&one, two.account().1, &["work", "Brand  new"]).await;
    two.until_state(&sent, TransferState::Delivered).await;
    assert_eq!(names_on(&two, &sent).await, ["Brand new", "Work"]);
    two.until_tags(&[("Brand new", 1), ("Work", 1)]).await;
    one.until_tags(&[("Brand new", 1), ("Work", 1)]).await;
    until(|| server.tags(&account).len() == 2).await;
    assert_eq!(one.tag("Brand new").await, two.tag("Brand new").await);
    assert_eq!(two.tag("Work").await, work);
    let shown = |s: &plop_core::Snapshot| s.transfers[0].tags == ["Brand new", "Work"];
    two.until("the names", shown).await;
    // They stay names the person can change without touching what has them.
    rename(&two, work, "Job").await;
    let renamed = |s: &plop_core::Snapshot| s.transfers[0].tags == ["Brand new", "Job"];
    one.until("the new name", renamed).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn quick_and_suggested_tags_follow_their_use() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await.id;
    for name in ["Never", "Work out", "Homework", "Pinned"] {
        create(&desk, name).await;
    }
    for tags in [["Work", "Home"], ["Work", "Trip"], ["Work", "Home"]] {
        item(&desk, phone, &tags).await;
    }
    let names = |tags: Vec<plop_core::Tag>| {
        let names = tags.into_iter().map(|tag| tag.name);
        names.collect::<Vec<_>>()
    };
    let quick = desk.engine().quick_tags().await.unwrap();
    assert_eq!(names(quick), ["Work", "Home", "Trip"]);
    let (tag, change) = (desk.tag("Pinned").await, TagChange::Pinned(true));
    desk.run(Command::ChangeTag { tag, change }).await;
    let quick = desk.engine().quick_tags().await.unwrap();
    assert_eq!(names(quick), ["Pinned", "Work", "Home"]);
    let suggested = desk.engine().suggest_tags("WÓRK".into()).await.unwrap();
    assert_eq!(names(suggested), ["Work", "Work out", "Homework"]);
    let suggested = desk.engine().suggest_tags("out".into()).await.unwrap();
    assert_eq!(names(suggested), ["Work out"]);
    let suggested = desk.engine().suggest_tags(String::new()).await.unwrap();
    assert_eq!(names(suggested)[..3], ["Work", "Home", "Trip"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_an_account_keeps_the_tags_of_what_stays_here() {
    let (server, mut desk) = start().await;
    let phone = Phone::new(&server, &mut desk).await.id;
    let thing = item(&desk, phone, &["Work"]).await;
    create(&desk, "Unused").await;
    desk.until_state(&thing, TransferState::Sent).await;
    desk.run(Command::Leave).await;
    assert_eq!(desk.tags().await, [("Work".to_owned(), 1)]);
    let everything = desk.engine().library_count(Query::default()).await;
    assert_eq!(everything.unwrap(), 1);

    let other = FakeServer::start().await;
    desk.run(Command::Register {
        server: other.url.clone(),
        invite: plop_fake::INVITE.into(),
        username: "another".into(),
        password: "password".into(),
        device_name: "Desk".into(),
    })
    .await;
    desk.until_online().await;
    let account = desk.account().0;
    until(|| other.tags(&account).iter().any(|tag| tag.name == "Work")).await;
    assert_eq!(names_on(&desk, &thing).await, ["Work"]);
}
