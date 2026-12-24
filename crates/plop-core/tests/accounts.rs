//! Signing in and out, adding and removing devices, and the event connection.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::{Desk, Phone, join_by_link, until};
use plop_core::{
    Account, Command, ComparisonEnd, Connection, Engine, Id, Notice, Problem, ProblemKind, Reply,
    SignedOut, Snapshot, TransferState,
};
use plop_fake::{DeviceState, FakeServer, INVITE, Verdict};
use plop_protocol::{Identity, KeyStatement, Statement, StatementKind};
use serde_json::{Value, json};

fn is_signed_out(why: Option<SignedOut>) -> impl Fn(&Snapshot) -> bool {
    move |s| s.account == Account::SignedOut { why }
}

fn trusts(id: Id) -> impl Fn(&Snapshot) -> bool {
    move |s| s.devices.iter().any(|d| d.id == id && d.trusted)
}

fn sign_in(server: &FakeServer, password: &str) -> Command {
    Command::SignIn {
        server: server.url.clone(),
        username: "someone".into(),
        password: password.into(),
        device_name: "Desk".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_out_and_in_stays_the_same_trusted_device() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let (_, me) = desk.account();
    desk.run(Command::SignOut).await;
    desk.until("being signed out", is_signed_out(None)).await;
    assert!(desk.snapshot().devices.is_empty());
    desk.stop();
    desk.start();
    desk.until("still being signed out", is_signed_out(None))
        .await;

    let wrong = desk.engine().run(sign_in(&server, "wrong")).await;
    let kind = ProblemKind::Server("forbidden".into());
    assert_eq!(wrong.unwrap_err().kind, kind);
    desk.run(sign_in(&server, "password")).await;
    desk.until_online().await;
    assert_eq!(desk.account().1, me);
    assert!(matches!(desk.snapshot().account, Account::Ready(_)));
    desk.until("trusting the phone", trusts(phone.id)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scanned_code_introduces_two_devices() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    one.run(Command::Invite).await;
    let invite = one.snapshot().invite.unwrap();
    assert_eq!(invite.code.0.len(), 9);
    join_by_link(&mut one, &mut two).await;
    let new = two.account().1;
    one.until("the code going away", |s| s.invite.is_none())
        .await;
    one.until_notice(
        "a notice",
        |n| matches!(n, Notice::Paired { device, .. } if *device == new),
    )
    .await;

    // The first code was replaced by the one join_by_link used.
    let mut third = Desk::new();
    let link = invite.link;
    let device_name = "Third".into();
    let join = Command::JoinLink { link, device_name };
    assert!(third.engine().run(join).await.is_err());
    assert!(matches!(
        third.snapshot().account,
        Account::SignedOut { .. }
    ));
    third.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_whose_device_has_other_keys_is_refused() {
    let server = FakeServer::start().await;
    let (mut one, two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    one.run(Command::Invite).await;
    let link = one.snapshot().invite.unwrap().link;
    let (account, _) = one.account();
    // A server in between answers with keys of its own under the scanned device's ID.
    let own: KeyStatement = Identity::generate().statement(&account);
    let own = serde_json::to_value(own).unwrap();
    server.alter_devices(move |answer| {
        for device in answer["devices"].as_array_mut().unwrap() {
            for field in ["sign_pub", "enc_pub", "key_sig"] {
                device[field] = own[field].clone();
            }
        }
    });
    let device_name = "Second".into();
    let join = Command::JoinLink { link, device_name };
    let refused = two.engine().run(join).await.unwrap_err();
    assert_eq!(refused.kind, ProblemKind::Refused);
    assert_eq!(server.count("POST pairings/requests"), 0);
}

/// Signs a second desk in with the password, so it waits for the first one's approval.
async fn let_wait(server: &FakeServer, one: &mut Desk, two: &mut Desk) -> Id {
    let_wait_with(server, "password", one, two).await
}

async fn let_wait_with(server: &FakeServer, password: &str, one: &mut Desk, two: &mut Desk) -> Id {
    two.run(sign_in(server, password)).await;
    let new = two.account().1;
    assert!(matches!(two.snapshot().account, Account::Waiting(_)));
    two.until_online().await;
    one.until_notice(
        "a notice",
        |n| matches!(n, Notice::DeviceWaiting { device, .. } if *device == new),
    )
    .await;
    new
}

async fn number(desk: &mut Desk) -> String {
    let shown = |s: &Snapshot| s.comparison.as_ref().is_some_and(|c| c.number.is_some());
    let snapshot = desk.until("a number", shown).await;
    snapshot.comparison.unwrap().number.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn comparing_a_number_introduces_two_devices() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    let new = let_wait(&server, &mut one, &mut two).await;
    one.run(Command::Compare { device: new }).await;
    let numbers = (number(&mut one).await, number(&mut two).await);
    assert_eq!(numbers.0, numbers.1);
    assert!(numbers.0.len() == 7 && numbers.0.as_bytes()[3] == b' ');

    one.run(Command::NumbersMatch).await;
    assert!(!trusts(one.account().1)(&two.snapshot()));
    two.run(Command::NumbersMatch).await;
    let first = one.account().1;
    two.until("trusting the first", trusts(first)).await;
    two.until("being ready", |s| matches!(s.account, Account::Ready(_)))
        .await;
    one.until("trusting the second", trusts(new)).await;
    for desk in [&mut one, &mut two] {
        desk.until_notice("a notice", |n| matches!(n, Notice::Paired { .. }))
            .await;
        assert_eq!(desk.snapshot().comparison, None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_couldnt_be_saved_about_a_device_is_saved_later() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    let device = let_wait(&server, &mut one, &mut two).await;
    one.run(Command::Compare { device }).await;
    number(&mut one).await;
    number(&mut two).await;
    two.run(Command::NumbersMatch).await;
    let fails = |s: &Snapshot| s.database_problem.is_some();

    let give_back = two.take_table("meta");
    one.run(Command::NumbersMatch).await;
    two.until("a failure", fails).await;
    assert!(matches!(two.snapshot().account, Account::Waiting(_)));
    give_back();
    two.until("being ready", |s| matches!(s.account, Account::Ready(_)))
        .await;

    two.until("the database working", |s| !fails(s)).await;
    let give_back = two.take_table("meta");
    let name = "Laptop".to_owned();
    one.run(Command::Rename { device, name }).await;
    two.until("a failure", fails).await;
    give_back();
    let is_renamed =
        |s: &Snapshot| matches!(&s.account, Account::Ready(me) if me.device_name == "Laptop");
    two.until("its new name", is_renamed).await;

    // It's all there after a restart, before the server is asked.
    two.stop();
    server.judge(|_| plop_fake::Verdict::Refuse(503, "unavailable"));
    two.start();
    assert!(is_renamed(&two.snapshot()));
}

/// One desk confirms, then the other closes before it does.
async fn is_finished_by_comparing_again(first_confirms: bool) {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    let new = let_wait(&server, &mut one, &mut two).await;
    one.run(Command::Compare { device: new }).await;
    number(&mut one).await;
    number(&mut two).await;
    let (ready, late) = if first_confirms {
        (&mut one, &mut two)
    } else {
        (&mut two, &mut one)
    };
    ready.run(Command::NumbersMatch).await;
    for desk in [late, ready] {
        desk.stop();
        desk.start();
        desk.until_online().await;
    }

    one.run(Command::Compare { device: new }).await;
    let numbers = (number(&mut one).await, number(&mut two).await);
    assert_eq!(numbers.0, numbers.1);
    let late = if first_confirms { &two } else { &one };
    late.run(Command::NumbersMatch).await;
    two.until("being ready", |s| matches!(s.account, Account::Ready(_)))
        .await;
    one.until("trusting the second", trusts(new)).await;
    for desk in [&mut one, &mut two] {
        desk.until("the comparison ending", |s| s.comparison.is_none())
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_that_closed_while_comparing_can_compare_again() {
    is_finished_by_comparing_again(true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trusted_device_that_closed_while_comparing_can_compare_again() {
    is_finished_by_comparing_again(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn different_numbers_turn_the_device_away() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    let new = let_wait(&server, &mut one, &mut two).await;
    one.run(Command::Compare { device: new }).await;
    number(&mut two).await;
    one.run(Command::NumbersDiffer).await;
    two.until("being removed", is_signed_out(Some(SignedOut::Removed)))
        .await;
    assert!(!trusts(new)(&one.snapshot()));

    // It can come back, but only as another device.
    two.run(sign_in(&server, "password")).await;
    assert_ne!(two.account().1, new);
}

#[tokio::test(flavor = "multi_thread")]
async fn any_trusted_device_can_turn_one_away_while_another_compares() {
    let server = FakeServer::start().await;
    let (mut one, mut two, mut three) = (Desk::new(), Desk::new(), Desk::new());
    one.register(&server).await;
    join_by_link(&mut one, &mut two).await;
    let new = let_wait(&server, &mut one, &mut three).await;
    one.run(Command::Compare { device: new }).await;
    number(&mut one).await;
    let waits = |s: &Snapshot| s.devices.iter().any(|d| d.id == new && d.waiting);
    two.until("the waiting device", waits).await;
    two.run(Command::Reject { device: new }).await;
    let rejected = |n: &Notice| {
        let why = ComparisonEnd::Rejected;
        matches!(n, Notice::ComparisonEnded { why: found, .. } if *found == why)
    };
    one.until_notice("the end", rejected).await;
    assert_eq!(one.snapshot().comparison, None);
    three
        .until("being removed", is_signed_out(Some(SignedOut::Removed)))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_swapped_nonce_is_noticed() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    let new = let_wait(&server, &mut one, &mut two).await;
    server.alter_steps(|step| {
        if step["step"] == "nonce_a" {
            step["nonce"] = json!("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        }
    });
    one.run(Command::Compare { device: new }).await;
    let tampered = |n: &Notice| {
        let why = ComparisonEnd::Tampered;
        matches!(n, Notice::ComparisonEnded { why: found, .. } if *found == why)
    };
    two.until_notice("the warning", tampered).await;
    assert_eq!(two.snapshot().comparison, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn three_attempts_are_all_there_are() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    let new = let_wait(&server, &mut one, &mut two).await;
    let mut numbers = vec![];
    for _ in 0..3 {
        one.run(Command::Compare { device: new }).await;
        numbers.push(number(&mut one).await);
    }
    numbers.dedup();
    assert_eq!(numbers.len(), 3, "each attempt has new nonces");
    let fourth = one.engine().run(Command::Compare { device: new }).await;
    let refused = fourth.unwrap_err();
    assert_eq!(refused.kind, ProblemKind::Refused);
    assert!(refused.message.contains("Turn it away"));

    // Doing as it says helps.
    one.run(Command::Reject { device: new }).await;
    two.until("being removed", is_signed_out(Some(SignedOut::Removed)))
        .await;
    let newer = let_wait(&server, &mut one, &mut two).await;
    assert_ne!(newer, new);
    one.run(Command::Compare { device: newer }).await;
    assert_eq!(number(&mut one).await, number(&mut two).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_device_that_counted_three_attempts_returns_as_a_new_one() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    let new = let_wait(&server, &mut one, &mut two).await;
    for _ in 0..3 {
        // The approving side forgets its count.
        one.stop();
        one.start();
        one.until_online().await;
        one.run(Command::Compare { device: new }).await;
        number(&mut one).await;
    }
    one.stop();
    one.start();
    one.until_online().await;
    one.run(Command::Compare { device: new }).await;
    let why = Some(SignedOut::TooManyAttempts);
    two.until("giving up", is_signed_out(why)).await;
    let newer = let_wait(&server, &mut one, &mut two).await;
    assert_ne!(newer, new);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_stops_waiting_leaves_nothing_behind() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    let new = let_wait(&server, &mut one, &mut two).await;
    two.run(Command::SignOut).await;
    let is_gone = |s: &Snapshot| !s.devices.iter().any(|d| d.id == new);
    one.until("the list without it", is_gone).await;
    assert_ne!(let_wait(&server, &mut one, &mut two).await, new);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_lets_in_one_device_even_if_an_answer_is_lost() {
    let server = FakeServer::start().await;
    let (mut one, two, three) = (Desk::new(), Desk::new(), Desk::new());
    one.register(&server).await;
    one.run(Command::Invite).await;
    let link = one.snapshot().invite.unwrap().link;
    // Each device posts its proof first. What follows is the approval.
    let (mut posted, mut lost) = (vec![], false);
    server.judge(move |request| {
        if !request.starts_with("POST pairings/requests/") {
            return Verdict::Pass;
        }
        if !posted.iter().any(|p| p == request) {
            posted.push(request.to_owned());
            // Time for both to use the code.
            return Verdict::Delay(Duration::from_millis(300));
        }
        match std::mem::replace(&mut lost, true) {
            false => Verdict::LoseAnswer,
            true => Verdict::Pass,
        }
    });
    let join = |name: &str| Command::JoinLink {
        link: link.clone(),
        device_name: name.into(),
    };
    tokio::join!(two.run(join("Second")), three.run(join("Third")));
    one.until("the code going away", |s| s.invite.is_none())
        .await;
    let paired = |n: &Notice| matches!(n, Notice::Paired { .. });
    one.until_notice("a notice", paired).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let snapshot = one.snapshot();
    assert_eq!(snapshot.devices.iter().filter(|d| d.trusted).count(), 2);
    assert_eq!(snapshot.devices.iter().filter(|d| d.waiting).count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trusted_device_can_rename_any_of_them() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    join_by_link(&mut one, &mut two).await;
    let second = two.account().1;
    let rename = |name: &str| Command::Rename {
        device: second,
        name: name.into(),
    };
    one.run(rename(" Laptop ")).await;
    let called = |s: &Snapshot| {
        s.devices
            .iter()
            .any(|d| d.id == second && d.name == "Laptop")
    };
    assert!(called(&one.snapshot()));
    two.until("its new name", |s| {
        matches!(&s.account, Account::Ready(me) if me.device_name == "Laptop") && called(s)
    })
    .await;
    let nameless = one.engine().run(rename("  ")).await.unwrap_err();
    assert_eq!(nameless.kind, ProblemKind::Refused);

    // It keeps the name, whatever it calls itself when it signs in again.
    two.run(Command::SignOut).await;
    two.run(sign_in(&server, "password")).await;
    let Account::Ready(me) = two.snapshot().account else {
        panic!("it was trusted already");
    };
    assert_eq!(
        (me.device_name.as_str(), me.username.as_str()),
        ("Laptop", "someone")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_comes_back_first_after_a_reset_starts_over() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let before = desk.account().1;
    desk.run(Command::SignOut).await;
    // Reset, and the new password set elsewhere: this one only signs in, and is first.
    server.reset_account("someone");
    server.set_password("someone", "new password");
    let mut lost = false;
    server.judge(move |request| match request {
        "DELETE devices/self" if !std::mem::replace(&mut lost, true) => {
            Verdict::Refuse(503, "unavailable")
        }
        _ => Verdict::Pass,
    });
    // It holds on to its keys until the old device is gone, or that would stay trusted.
    let failed = desk.engine().run(sign_in(&server, "new password")).await;
    assert!(failed.is_err());
    desk.run(sign_in(&server, "new password")).await;
    desk.until_online().await;
    assert!(matches!(desk.snapshot().account, Account::Ready(_)));
    assert_ne!(desk.account().1, before);
    let is_alone = |s: &Snapshot| s.devices.len() == 1;
    desk.until("the list", is_alone).await;
    assert_eq!(server.device_state(&phone.account, &before), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_typed_in_waits_for_a_comparison() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    one.run(Command::Invite).await;
    let code = one.snapshot().invite.unwrap().code;
    two.run(Command::JoinCode {
        server: server.url.clone(),
        code: code.0.to_lowercase().as_str().into(),
        device_name: "Second".into(),
    })
    .await;
    assert!(matches!(two.snapshot().account, Account::Waiting(_)));
    let new = two.account().1;
    one.run(Command::Invite).await;
    one.until("the waiting device", |s| {
        s.devices.iter().any(|d| d.id == new && d.waiting)
    })
    .await;
    one.run(Command::Compare { device: new }).await;
    assert_eq!(number(&mut one).await, number(&mut two).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_device_asks_about_those_it_brought() {
    let server = FakeServer::start().await;
    let (mut one, mut two, mut three) = (Desk::new(), Desk::new(), Desk::new());
    one.register(&server).await;
    join_by_link(&mut one, &mut two).await;
    join_by_link(&mut two, &mut three).await;
    let (second, third) = (two.account().1, three.account().1);
    one.until("trusting the third", trusts(third)).await;
    one.until_notice("a notice", |n| {
        matches!(n, Notice::DeviceAdded { device, by, .. } if *device == third && *by == second)
    })
    .await;

    let plan = one.run(Command::PlanRevoke { device: second }).await;
    let Reply::WouldLose(lost) = plan else {
        panic!("{plan:?}");
    };
    assert_eq!(lost.len(), 1);
    assert_eq!((lost[0].id, &lost[0].approved_by), (third, &vec![second]));

    let revoke = |keep: Vec<Id>, remove: Vec<Id>| Command::Revoke {
        device: second,
        keep,
        remove,
        keep_received: false,
    };
    let undecided = one.engine().run(revoke(vec![], vec![])).await;
    assert_eq!(undecided.unwrap_err().kind, ProblemKind::Refused);
    one.run(revoke(vec![third], vec![])).await;
    two.until("being removed", is_signed_out(Some(SignedOut::Removed)))
        .await;
    let snapshot = one.snapshot();
    assert!(trusts(third)(&snapshot) && !trusts(second)(&snapshot));

    // A removed device erased its keys, so it returns as another one.
    assert!(two.options.secrets.load("keys").unwrap().is_none());
}

/// Whether a removed device is told to keep what it received. It asks with the token it had.
async fn is_told_to_keep(server: &FakeServer, token: &[u8]) -> bool {
    let answer = reqwest::Client::new()
        .get(format!("{}/api/v1/devices", server.url))
        .header("plop-client", "web/0.0.0")
        .bearer_auth(std::str::from_utf8(token).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 403);
    let answer: Value = serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap();
    assert_eq!(answer["error"]["code"], "device_revoked");
    let field = &answer["error"]["keep_received"];
    assert!(field.is_null() || *field == true, "{field}");
    !field.is_null()
}

fn token(desk: &Desk) -> Vec<u8> {
    desk.options
        .secrets
        .load("token")
        .unwrap()
        .unwrap()
        .to_vec()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_choice_about_received_things_goes_to_every_device_removed() {
    for keep_received in [true, false] {
        let server = FakeServer::start().await;
        let (mut one, mut two, mut three) = (Desk::new(), Desk::new(), Desk::new());
        one.register(&server).await;
        join_by_link(&mut one, &mut two).await;
        join_by_link(&mut two, &mut three).await;
        let (second, third) = (two.account().1, three.account().1);
        one.until("trusting the third", trusts(third)).await;
        one.until("support", |s| s.sending.can_keep_received).await;
        let tokens = [token(&two), token(&three)];
        let revoke = Command::Revoke {
            device: second,
            keep: vec![],
            remove: vec![third],
            keep_received,
        };
        // The request doesn't get through at first, and the person presses the button again.
        let mut is_first = true;
        server.judge(move |request| {
            let is_cut = request == "POST devices/statements" && std::mem::take(&mut is_first);
            if is_cut { Verdict::Cut } else { Verdict::Pass }
        });
        assert!(one.engine().run(revoke.clone()).await.is_err());
        one.run(revoke).await;
        for token in &tokens {
            assert_eq!(is_told_to_keep(&server, token).await, keep_received);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_wants_received_things_erased_wins() {
    let (keep, erase) = (true, false);
    // The answer to the first choice is always lost.
    for (choices, is_kept) in [
        ([keep, keep], true),
        ([keep, erase], false),
        ([erase, keep], false),
    ] {
        let server = FakeServer::start().await;
        let (mut one, mut two) = (Desk::new(), Desk::new());
        one.register(&server).await;
        join_by_link(&mut one, &mut two).await;
        one.until("support", |s| s.sending.can_keep_received).await;
        let token = token(&two);
        let [first, second] = choices.map(|keep_received| Command::Revoke {
            device: two.account().1,
            keep: vec![],
            remove: vec![],
            keep_received,
        });
        server.judge(|request| match request {
            "POST devices/statements" => Verdict::LoseAnswer,
            _ => Verdict::Pass,
        });
        assert!(one.engine().run(first).await.is_err());
        assert_eq!(is_told_to_keep(&server, &token).await, choices[0]);
        server.stop_judging();
        one.run(second).await;
        assert_eq!(is_told_to_keep(&server, &token).await, is_kept);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_server_is_not_asked_to_keep_received_things() {
    let server = FakeServer::start().await;
    server.be_older();
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    join_by_link(&mut one, &mut two).await;
    let account = |s: &Snapshot| s.sending.most_bytes.is_some();
    let snapshot = one.until("the account", account).await;
    assert!(!snapshot.sending.can_keep_received);
    let token = token(&two);
    let revoke = |keep_received| Command::Revoke {
        device: two.account().1,
        keep: vec![],
        remove: vec![],
        keep_received,
    };
    let before = server.count("POST devices/statements");
    assert!(one.engine().run(revoke(true)).await.is_err());
    assert_eq!(server.count("POST devices/statements"), before);
    one.run(revoke(false)).await;
    assert!(!is_told_to_keep(&server, &token).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_pc_leaves_its_files_alone() {
    for (keep_received, is_running) in [(false, true), (true, true), (false, false), (true, false)]
    {
        let server = FakeServer::start().await;
        let (mut one, mut two) = (Desk::new(), Desk::new());
        one.register(&server).await;
        join_by_link(&mut one, &mut two).await;
        let two_id = two.account().1;
        let photo = one.file("photo.jpg", b"a photo");
        let id = one.send(two_id, Some("keep me"), vec![photo]).await;
        let done = two.until_state(&id, TransferState::Delivered).await;
        let folder = done.folder.unwrap();
        one.until("support", |s| s.sending.can_keep_received).await;
        if !is_running {
            two.stop();
        }
        one.run(Command::Revoke {
            device: two_id,
            keep: vec![],
            remove: vec![],
            keep_received,
        })
        .await;
        if !is_running {
            two.start();
        }
        two.until("being removed", is_signed_out(Some(SignedOut::Removed)))
            .await;
        assert!(two.options.secrets.load("keys").unwrap().is_none());
        assert_eq!(std::fs::read(folder.join("photo.jpg")).unwrap(), b"a photo");
        assert!(folder.join("message.txt").exists());
        // The list still leads to them, also after a restart.
        two.stop();
        two.start();
        assert_eq!(two.snapshot().transfers[0].folder, Some(folder));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hidden_revocation_and_a_forged_approval_change_nothing() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let removed = Phone::new(&server, &mut desk).await;
    desk.run(Command::Revoke {
        device: removed.id,
        keep: vec![],
        remove: vec![],
        keep_received: false,
    })
    .await;
    // The server forgets the revocation, and brings a device nobody approved.
    let account = phone.account;
    let intruder = Identity::generate();
    let mut forged = Statement::sign(
        &intruder,
        StatementKind::Approval,
        &account,
        intruder.device_id(),
        1,
    );
    forged.by = phone.id;
    forged.by_sign_pub = phone.identity.sign_pub();
    let id = server.add_device(&account, "Intruder", intruder.statement(&account), &[]);
    server.alter_devices(move |answer| {
        let statements = answer["statements"].as_array_mut().unwrap();
        statements.retain(|s| s["kind"] == "approval");
        statements.push(serde_json::to_value(&forged).unwrap());
    });
    server.tell(&phone.desk, json!({"type": "devices"}));
    desk.until("the intruder", |s| s.devices.iter().any(|d| d.id == id))
        .await;
    let snapshot = desk.snapshot();
    assert!(trusts(phone.id)(&snapshot));
    assert!(!trusts(id)(&snapshot) && !trusts(removed.id)(&snapshot));
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_removes_the_keys_and_keeps_the_files() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let id = phone.send(&phone.pack(&desk, Some("keep me"), &[]));
    let done = desk.until_state(&id, TransferState::Delivered).await;
    let (account, me) = desk.account();
    let Reply::WouldLose(lost) = desk.run(Command::PlanLeave).await else {
        panic!("no plan");
    };
    assert_eq!(lost, [], "the phone loses nobody else");
    desk.run(Command::Leave).await;
    assert_eq!(
        server.device_state(&account, &me),
        Some(DeviceState::Revoked)
    );
    assert!(desk.options.secrets.load("keys").unwrap().is_none());
    assert!(desk.options.secrets.load("token").unwrap().is_none());
    assert!(done.folder.unwrap().join("message.txt").exists());
    assert_eq!(desk.snapshot().transfers.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_plop_leaves_the_account_and_forgets_the_keys() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let (account, me) = desk.account();
    desk.engine = None;
    plop_core::remove_for_good(desk.options.clone(), Duration::from_secs(20))
        .await
        .unwrap();
    assert_eq!(
        server.device_state(&account, &me),
        Some(DeviceState::Revoked)
    );
    assert!(desk.options.secrets.load("keys").unwrap().is_none());
    assert!(desk.options.secrets.load("token").unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_plop_forgets_the_keys_even_when_the_server_isnt_told() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let (account, me) = desk.account();
    desk.engine = None;
    server.judge(|_| Verdict::Delay(Duration::from_secs(60)));
    plop_core::remove_for_good(desk.options.clone(), Duration::from_millis(300))
        .await
        .unwrap();
    assert_ne!(
        server.device_state(&account, &me),
        Some(DeviceState::Revoked)
    );
    assert!(desk.options.secrets.load("keys").unwrap().is_none());
    assert!(desk.options.secrets.load("token").unwrap().is_none());

    // The same when there's no database to open.
    desk.options.secrets.save("keys", b"left over").unwrap();
    desk.options.data_folder = desk.folder.0.join("nowhere").join("data");
    plop_core::remove_for_good(desk.options.clone(), Duration::from_secs(20))
        .await
        .unwrap();
    assert!(desk.options.secrets.load("keys").unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reset_account_starts_over() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let id = phone.send(&phone.pack(&desk, Some("from before"), &[]));
    desk.until_state(&id, TransferState::Delivered).await;
    let before = desk.account().1;
    let code = server.reset_account("someone");
    // Which one it hears first, the closed connection or a refused request, is chance.
    let is_out = |s: &Snapshot| matches!(s.account, Account::SignedOut { why: Some(_) });
    desk.until("being signed out", is_out).await;

    let reset = |code: &str| Command::ResetPassword {
        server: server.url.clone(),
        username: "someone".into(),
        code: code.into(),
        password: "new password".into(),
        device_name: "Desk".into(),
    };
    let wrong = desk.engine().run(reset("wrong")).await.unwrap_err();
    assert_eq!(wrong.kind, ProblemKind::Server("invalid_code".into()));
    desk.run(reset(&code)).await;
    desk.until_online().await;
    assert!(matches!(desk.snapshot().account, Account::Ready(_)));
    assert_ne!(desk.account().1, before);
    let snapshot = desk.until("the list", |s| !s.devices.is_empty()).await;
    assert_eq!(snapshot.devices.len(), 1, "nobody from before is trusted");
    assert_eq!(snapshot.transfers.len(), 1, "the history stays");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reset_whose_answer_was_lost_still_starts_over() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    Phone::new(&server, &mut desk).await;
    let before = desk.account().1;
    desk.run(Command::SignOut).await;
    let code = server.reset_account("someone");
    server.judge(|request| match request {
        "POST auth/reset" => Verdict::LoseAnswer,
        _ => Verdict::Pass,
    });
    let reset = Command::ResetPassword {
        server: server.url.clone(),
        username: "someone".into(),
        code: code.as_str().into(),
        password: "new password".into(),
        device_name: "Desk".into(),
    };
    let lost = desk.engine().run(reset).await.unwrap_err();
    assert_eq!(lost.kind, ProblemKind::Offline);
    desk.run(sign_in(&server, "new password")).await;
    desk.until_online().await;
    assert_ne!(desk.account().1, before);
    let snapshot = desk.until("the list", |s| !s.devices.is_empty()).await;
    assert_eq!(snapshot.devices.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_from_before_a_reset_returns_as_a_new_one() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    join_by_link(&mut one, &mut two).await;
    let before = two.account().1;
    two.run(Command::SignOut).await;
    let code = server.reset_account("someone");
    let is_out = |s: &Snapshot| matches!(s.account, Account::SignedOut { why: Some(_) });
    one.until("being signed out", is_out).await;
    one.run(Command::ResetPassword {
        server: server.url.clone(),
        username: "someone".into(),
        code: code.as_str().into(),
        password: "new password".into(),
        device_name: "Desk".into(),
    })
    .await;
    one.until_online().await;

    let new = let_wait_with(&server, "new password", &mut one, &mut two).await;
    assert_ne!(new, before);
    let snapshot = two.until("the list", |s| !s.devices.is_empty()).await;
    assert!(snapshot.devices.iter().all(|d| d.this_device || !d.trusted));
    let waits = |s: &Snapshot| s.devices.iter().filter(|d| d.waiting).count() == 1;
    one.until("only the new one waiting", waits).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_password_changed_elsewhere_is_told_even_later() {
    let server = FakeServer::start().await;
    let (mut one, mut two) = (Desk::new(), Desk::new());
    one.register(&server).await;
    join_by_link(&mut one, &mut two).await;
    let (first, second) = (one.account().1, two.account().1);
    until(|| server.count("GET account") >= 2).await;

    two.run(Command::ChangePassword {
        password: "second password".into(),
    })
    .await;
    let is_change = |n: &Notice| matches!(n, Notice::PasswordChanged { .. });
    let told = one.until_notice("the news", is_change).await;
    let Notice::PasswordChanged { by, name, .. } = told else {
        unreachable!();
    };
    assert_eq!((by, name.as_deref()), (Some(second), Some("Second")));

    // The one that changed it doesn't hear about it, one that was away does.
    two.stop();
    one.run(Command::ChangePassword {
        password: "third password".into(),
    })
    .await;
    two.start();
    let told = two.until_notice("the news", is_change).await;
    assert!(matches!(told, Notice::PasswordChanged { by, .. } if by == Some(first)));
    let own = |n: &Notice| matches!(n, Notice::PasswordChanged { by, .. } if *by == Some(first));
    assert!(!one.notices.iter().any(own));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_sign_in_can_be_renewed() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let me = desk.account().1;
    server.sign_out_all();
    server.close_events(4002);
    desk.until("being signed out", is_signed_out(Some(SignedOut::Expired)))
        .await;
    desk.run(sign_in(&server, "password")).await;
    desk.until_online().await;
    assert_eq!(desk.account().1, me);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_strands_nobody() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    let mut lost = false;
    server.judge(move |request| match request {
        "POST devices" if !std::mem::replace(&mut lost, true) => Verdict::LoseAnswer,
        _ => Verdict::Pass,
    });
    desk.register(&server).await;
    assert!(matches!(desk.snapshot().account, Account::Ready(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_connection_comes_back_by_itself() {
    let server = FakeServer::start().await;
    let mut desk = Desk::with(|o| o.timing.silence = Duration::from_millis(400));
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let is_back = |s: &Snapshot| s.connection == Connection::Online;
    let is_away = |s: &Snapshot| matches!(s.connection, Connection::Retrying { .. });

    server.cut_events();
    desk.until("losing it", is_away).await;
    desk.until("having it back", is_back).await;

    // Silence counts as lost, and what was sent meanwhile is found afterwards.
    server.go_silent(true);
    let id = phone.send(&phone.pack(&desk, Some("while silent"), &[]));
    desk.until("losing it", is_away).await;
    server.go_silent(false);
    desk.until_state(&id, TransferState::Delivered).await;

    server.close_events(1001);
    desk.until("losing it", is_away).await;
    desk.until("having it back", is_back).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_connection_wins_until_asked_otherwise() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    server.close_events(4004);
    desk.until("being replaced", |s| s.connection == Connection::Replaced)
        .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(desk.snapshot().connection, Connection::Replaced);
    desk.run(Command::Connect).await;
    desk.until_online().await;

    server.close_events(4003);
    desk.until("being too old", |s| s.connection == Connection::TooOld)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_desk_asks_nothing() {
    let server = FakeServer::start().await;
    let mut desk = Desk::with(|o| o.timing.poll = Duration::from_millis(50));
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let received = phone.send(&phone.pack(&desk, Some("done"), &[]));
    desk.until_state(&received, TransferState::Delivered).await;
    // Even one that's waiting for its destination takes no asking.
    let sent = desk.send(phone.id, Some("waiting"), vec![]).await;
    desk.until_state(&sent, TransferState::Sent).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = server.log().len();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(server.log()[before..], [] as [String; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn mistakes_are_explained() {
    let server = FakeServer::start().await;
    let desk = Desk::new();
    let try_it = async |command| -> Problem { desk.engine().run(command).await.unwrap_err() };
    let register = |server: &str, invite: &str| Command::Register {
        server: server.into(),
        invite: invite.into(),
        username: "someone".into(),
        password: "password".into(),
        device_name: "Desk".into(),
    };
    let problem = try_it(register("http://plop.example", INVITE)).await;
    assert_eq!(problem.kind, ProblemKind::Refused);
    let problem = try_it(register(&server.url, "wrong")).await;
    assert_eq!(problem.kind, ProblemKind::Server("invalid_code".into()));
    let problem = try_it(register("http://127.0.0.1:1", INVITE)).await;
    assert_eq!(problem.kind, ProblemKind::Offline);
    let problem = try_it(Command::Invite).await;
    assert_eq!(problem.kind, ProblemKind::SignedOut);
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_can_be_given_from_outside_the_runtime() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let engine: Engine = desk.engine.take().unwrap();
    let elsewhere = std::thread::spawn(move || {
        // An executor that knows nothing of Tokio, like an interface's own.
        let reply = futures_executor::block_on(engine.run(Command::PlanLeave));
        (reply, engine)
    });
    let (reply, engine) = elsewhere.join().unwrap();
    assert_eq!(reply, Ok(Reply::WouldLose(vec![])));
    drop(engine);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_device_list_does_not_bring_a_device_back_online() {
    let server = FakeServer::start().await;
    let mut desk = Desk::new();
    desk.register(&server).await;
    let phone = Phone::new(&server, &mut desk).await;
    let is_there = Arc::new(AtomicBool::new(true));
    let there = is_there.clone();
    server.alter_devices(move |answer| {
        for device in answer["devices"].as_array_mut().unwrap() {
            if device["id"] == json!(phone.id) {
                device["online"] = json!(there.load(Ordering::SeqCst));
            }
        }
    });
    let is_online = move |s: &Snapshot| s.devices.iter().any(|d| d.id == phone.id && d.online);
    server.tell(&phone.desk, json!({"type": "devices"}));
    desk.until("the phone coming online", is_online).await;

    let mut is_late = true;
    server.judge(move |request| match request {
        "GET devices" if std::mem::take(&mut is_late) => {
            Verdict::AnswerLate(Duration::from_secs(3))
        }
        _ => Verdict::Pass,
    });
    let asked = server.count("GET devices");
    server.tell(&phone.desk, json!({"type": "devices"}));
    until(|| server.count("GET devices") > asked).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    is_there.store(false, Ordering::SeqCst);
    let gone = json!({"type": "presence", "device_id": phone.id, "online": false});
    server.tell(&phone.desk, gone);
    desk.until("the phone going offline", |s| !is_online(s))
        .await;
    // The late list was taken in before it asks again.
    until(|| server.count("GET devices") > asked + 1).await;
    desk.until("the phone staying offline", |s| !is_online(s))
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!is_online(&desk.snapshot()));
    assert_eq!(server.count("GET devices"), asked + 2);
}
