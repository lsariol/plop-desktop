//! What's on its way changes by itself, so a press may never do something it wasn't meant for.

use futures::channel::mpsc::UnboundedSender;
use gpui::{Bounds, MouseButton, Point};
use plop_core::{Event, TransferState, Trouble};

use super::*;
use crate::present::other_devices;
use crate::present::tests::id;

/// An engine that keeps what it's told, and how it tells something itself.
fn taking(plop: &Entity<Plop>, cx: &mut VisualTestContext) -> (Taking, UnboundedSender<Event>) {
    let engine = Taking::default();
    let (tell, events) = unbounded();
    plop.update(cx, |plop, cx| {
        plop.use_engine(Rc::new(engine.clone()), events, cx);
    });
    cx.run_until_parked();
    (engine, tell)
}

/// The transfer whose details are open.
fn shown(plop: &Entity<Plop>, cx: &mut VisualTestContext) -> Transfer {
    plop.read_with(cx, |plop, _| {
        let InSight::Thing(id) = plop.in_sight else {
            panic!("no details are open");
        };
        let mut transfers = plop.snapshot.as_ref().unwrap().transfers.iter();
        transfers.find(|t| t.id == id).unwrap().clone()
    })
}

fn becomes(transfer: Transfer, tell: &UnboundedSender<Event>, cx: &mut VisualTestContext) {
    tell.unbounded_send(Event::Transfer(Box::new(transfer)))
        .unwrap();
    cx.run_until_parked();
}

/// It starts over with a new ID, as after a redirect.
fn starts_over(old: &Transfer, tell: &UnboundedSender<Event>, cx: &mut VisualTestContext) -> Id {
    let mut new = old.clone();
    new.id = id(200);
    let replaced = Event::Replaced {
        old: old.id,
        new: Box::new(new),
    };
    tell.unbounded_send(replaced).unwrap();
    cx.run_until_parked();
    id(200)
}

fn with_stage(transfer: &Transfer, stage: Stage) -> Transfer {
    let mut changed = transfer.clone();
    changed.stage = Some(stage);
    changed
}

fn with_trouble(transfer: &Transfer, trouble: Trouble) -> Transfer {
    let mut changed = with_stage(transfer, Stage::Waiting);
    changed.trouble = Some(trouble);
    changed
}

fn click_at(at: Point<Pixels>, cx: &mut VisualTestContext) {
    cx.simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
}

/// Whether the details close with Escape, so the keyboard is still there.
fn closes_with_escape(cx: &mut VisualTestContext) -> bool {
    assert!(cx.debug_bounds("details").is_some());
    press("escape", cx);
    cx.debug_bounds("details").is_none()
}

#[gpui::test]
fn what_throws_something_away_stays_where_it_is(cx: &mut TestAppContext) {
    for (scene, name) in [
        ("details-moving", "decline"),
        ("details-transfer", "cancel"),
    ] {
        for (size, text) in [(USUAL, 1.), (SMALLEST, 1.), (USUAL, 2.25)] {
            cx.update(|cx| cx.set_global(theme::Forced(LIGHT, text)));
            draw(scene, size, cx, |plop, cx| {
                let (_, tell) = taking(plop, cx);
                let moving = shown(plop, cx);
                let place = |cx: &mut VisualTestContext| -> Bounds<Pixels> {
                    cx.debug_bounds(name).expect("it's still on its way")
                };
                let first = place(cx);
                let disk = Trouble::DiskFull { needed: 9, free: 1 };
                let mut arrived = with_stage(&moving, Stage::WaitingForDevice);
                arrived.state = match scene {
                    "details-moving" => TransferState::Saving,
                    _ => TransferState::Sent,
                };
                for next in [
                    with_stage(&moving, Stage::Paused),
                    with_trouble(&moving, Trouble::Offline),
                    with_trouble(&moving, disk),
                    with_stage(&moving, Stage::Finishing),
                    arrived,
                ] {
                    let what = format!("{scene}, {text}: {:?}, {:?}", next.stage, next.state);
                    becomes(next, &tell, cx);
                    assert_eq!(place(cx), first, "{what}");
                }
                // Then there's nowhere else to send it.
                let peer = moving.peer;
                let mut devices = plop.read_with(cx, |plop, _| {
                    plop.snapshot.as_ref().unwrap().devices.clone()
                });
                devices.retain(|device| device.this_device || device.id == peer);
                tell.unbounded_send(Event::Devices(devices)).unwrap();
                cx.run_until_parked();
                assert_eq!(place(cx), first, "{scene}, {text}");
            });
        }
    }
}

#[gpui::test]
fn a_key_only_does_what_it_was_meant_for(cx: &mut TestAppContext) {
    // Past "Back" and the arrows is "Pause", then what throws it away.
    for (scene, keys, control) in [
        ("details-moving", "tab tab tab tab", "pause"),
        ("details-transfer", "tab tab tab tab", "pause"),
        ("details-transfer", "tab tab tab tab tab tab", "redirect"),
        ("details-moving", "tab tab tab tab tab tab", "try again"),
    ] {
        draw(scene, USUAL, cx, |plop, cx| {
            let (engine, tell) = taking(plop, cx);
            let moving = shown(plop, cx);
            if control == "try again" {
                becomes(with_trouble(&moving, Trouble::Offline), &tell, cx);
            }
            press(keys, cx);
            let next = match control {
                "try again" => moving.clone(),
                _ => with_stage(&moving, Stage::Finishing),
            };
            becomes(next, &tell, cx);
            press("enter", cx);
            let asks = plop.read_with(cx, |plop, _| plop.asking.is_some());
            assert_eq!(asks, control == "redirect", "{scene}: {control}");
            assert!(engine.sent.borrow().is_empty(), "{scene}: {control}");
            if !asks {
                assert!(closes_with_escape(cx), "{scene}: {control}");
            }
        });
    }
}

#[gpui::test]
fn a_click_only_does_what_it_was_meant_for(cx: &mut TestAppContext) {
    for is_half_done in [true, false] {
        draw("details-moving", USUAL, cx, |plop, cx| {
            let (engine, tell) = taking(plop, cx);
            let at = cx.debug_bounds("pause").unwrap().center();
            let none = gpui::Modifiers::none();
            if is_half_done {
                cx.simulate_mouse_down(at, MouseButton::Left, none);
            }
            let finishing = with_stage(&shown(plop, cx), Stage::Finishing);
            becomes(finishing, &tell, cx);
            if !is_half_done {
                cx.simulate_mouse_down(at, MouseButton::Left, none);
            }
            cx.simulate_mouse_up(at, MouseButton::Left, none);
            cx.run_until_parked();
            assert!(engine.sent.borrow().is_empty(), "{is_half_done}");
        });
    }
}

#[gpui::test]
fn the_keyboard_keeps_its_place_when_something_starts_over(cx: &mut TestAppContext) {
    draw("details-transfer", USUAL, cx, |plop, cx| {
        let (engine, tell) = taking(plop, cx);
        press("tab tab tab tab", cx);
        let new = starts_over(&shown(plop, cx), &tell, cx);
        press("enter", cx);
        let paused = Command::Pause { transfer: new };
        assert_eq!(engine.sent.take(), [paused]);
        assert!(closes_with_escape(cx));
    });
    // The person's own doing.
    draw("details-waiting", USUAL, cx, |plop, cx| {
        // "Pause" can't be pressed any more, so Tab passes it.
        press("tab tab tab tab tab enter", cx);
        press("tab space tab tab tab enter", cx);
        for _ in 0..4 {
            cx.executor().advance_clock(Duration::from_millis(400));
            cx.run_until_parked();
        }
        assert_eq!(plop.read_with(cx, |plop, _| plop.asking.clone()), None);
        assert!(closes_with_escape(cx));
    });
}

#[gpui::test]
fn the_keyboard_stays_in_the_details_when_a_button_goes(cx: &mut TestAppContext) {
    for (scene, control) in [
        ("details-moving", "decline"),
        ("details-transfer", "redirect"),
    ] {
        draw(scene, USUAL, cx, |plop, cx| {
            let (_, tell) = taking(plop, cx);
            let mut over = shown(plop, cx);
            let count = if control == "decline" { 5 } else { 6 };
            press(&["tab"; 6][..count].join(" "), cx);
            over.state = TransferState::Delivered;
            over.stage = None;
            becomes(over, &tell, cx);
            assert!(cx.debug_bounds(control).is_none(), "{control}");
            assert!(closes_with_escape(cx), "{control}");
        });
    }
    // The question was open meanwhile, and has nothing to go back to.
    draw("details-transfer", USUAL, cx, |plop, cx| {
        let (_, tell) = taking(plop, cx);
        let mut over = shown(plop, cx);
        press("tab tab tab tab tab tab enter", cx);
        over.state = TransferState::Delivered;
        over.stage = None;
        becomes(over, &tell, cx);
        press("escape", cx);
        for _ in 0..4 {
            cx.executor().advance_clock(Duration::from_millis(400));
            cx.run_until_parked();
        }
        assert_eq!(plop.read_with(cx, |plop, _| plop.asking.clone()), None);
        assert!(closes_with_escape(cx));
    });
}

#[gpui::test]
fn a_menu_closes_when_its_thing_starts_over(cx: &mut TestAppContext) {
    draw("on-the-way-list", USUAL, cx, |plop, cx| {
        let (engine, tell) = taking(plop, cx);
        press("ctrl-f escape home menu", cx);
        let old = plop.read_with(cx, |plop, _| {
            plop.snapshot.as_ref().unwrap().transfers[0].clone()
        });
        let is_open = |cx: &mut VisualTestContext| cx.debug_bounds("menu").is_some();
        assert!(is_open(cx));
        let new = starts_over(&old, &tell, cx);
        assert!(!is_open(cx));
        // The keyboard is on the same thing in the list.
        press("menu down down enter", cx);
        let paused = Command::Pause { transfer: new };
        assert_eq!(engine.sent.take(), [paused]);
    });
}

#[gpui::test]
fn nothing_is_asked_about_what_was_received_meanwhile(cx: &mut TestAppContext) {
    draw("redirect", USUAL, cx, |plop, cx| {
        let (engine, tell) = taking(plop, cx);
        let transfer = plop.read_with(cx, |plop, _| match plop.asking {
            Some(Asking::Redirect { transfer, .. }) => transfer,
            _ => panic!("it asks where to send it"),
        });
        let mut over = plop.read_with(cx, |plop, _| {
            let (sent, _) = plop.on_way(&transfer).unwrap();
            sent.clone()
        });
        assert!(cx.debug_bounds("go").is_some());
        // Past the two devices and "Cancel".
        press("tab tab tab tab", cx);
        over.state = TransferState::Delivered;
        over.stage = None;
        becomes(over, &tell, cx);
        assert!(cx.debug_bounds("go").is_none());
        press("tab enter", cx);
        assert_eq!(plop.read_with(cx, |plop, _| plop.asking.clone()), None);
        assert!(engine.sent.borrow().is_empty());
    });
}

#[gpui::test]
fn a_device_that_was_removed_is_not_chosen_any_more(cx: &mut TestAppContext) {
    draw("redirect", USUAL, cx, |plop, cx| {
        let (engine, tell) = taking(plop, cx);
        let (transfer, to) = plop.read_with(cx, |plop, _| {
            let Some(Asking::Redirect { transfer, .. }) = plop.asking else {
                panic!("it asks where to send it");
            };
            let (sent, snapshot) = plop.on_way(&transfer).unwrap();
            (transfer, other_devices(sent, snapshot).next().unwrap().id)
        });
        plop.update(cx, |plop, cx| {
            plop.ask(
                Some(Asking::Redirect {
                    transfer,
                    to: Some(to),
                }),
                cx,
            );
        });
        let without = |gone: &[Id], cx: &mut VisualTestContext| {
            let mut devices = plop.read_with(cx, |plop, _| {
                plop.snapshot.as_ref().unwrap().devices.clone()
            });
            devices.retain(|device| !gone.contains(&device.id));
            tell.unbounded_send(Event::Devices(devices)).unwrap();
            cx.run_until_parked();
        };
        without(&[to], cx);
        let go = cx.debug_bounds("go").expect("there's another one");
        click_at(go.center(), cx);
        assert!(engine.sent.borrow().is_empty());
        let asking = plop.read_with(cx, |plop, _| plop.asking.clone());
        assert_eq!(asking, Some(Asking::Redirect { transfer, to: None }));

        let others: Vec<Id> = plop.read_with(cx, |plop, _| {
            let (sent, snapshot) = plop.on_way(&transfer).unwrap();
            other_devices(sent, snapshot)
                .map(|device| device.id)
                .collect()
        });
        without(&others, cx);
        assert!(
            cx.debug_bounds("go").is_none(),
            "there's nowhere to send it"
        );
    });
}

#[gpui::test]
fn it_shows_who_else_received_something(cx: &mut TestAppContext) {
    draw("details-went", USUAL, cx, |_, cx| {
        assert!(cx.debug_bounds("also received").is_some());
    });
    draw("details-waiting", USUAL, cx, |_, cx| {
        assert!(cx.debug_bounds("also received").is_none());
    });
}

#[gpui::test]
fn a_redirect_while_offline_shows_and_can_be_undone(cx: &mut TestAppContext) {
    draw("details-redirected", USUAL, cx, |plop, cx| {
        let before = shown(plop, cx);
        let elsewhere = before.redirect_to.expect("it goes elsewhere");
        let at = cx.debug_bounds("redirect").unwrap().center();
        click_at(at, cx);
        let transfer = before.id;
        let to = Some(elsewhere);
        let asking = plop.read_with(cx, |plop, _| plop.asking.clone());
        assert_eq!(asking, Some(Asking::Redirect { transfer, to }));

        let choose = |to: Id, cx: &mut VisualTestContext| {
            plop.update(cx, |plop, cx| plop.redirect(transfer, to, cx));
            cx.executor().advance_clock(Duration::from_millis(400));
            cx.run_until_parked();
            let (asking, told) =
                plop.read_with(cx, |plop, _| (plop.asking.clone(), plop.message.clone()));
            assert_eq!(asking, None);
            told.expect("it's told").1
        };
        let same = choose(elsewhere, cx);
        assert!(same.starts_with("It goes to ") && same.ends_with(" already."));
        assert_eq!(
            choose(before.peer, cx),
            "It goes to Kitchen laptop after all."
        );
        assert_eq!(shown(plop, cx).redirect_to, None);
        let again = choose(elsewhere, cx);
        assert!(
            again.ends_with(" once this PC is connected again."),
            "{again}"
        );
        assert_eq!(shown(plop, cx).redirect_to, Some(elsewhere));
    });
}
