//! The library's pages and questions, used as a person would.

use futures::FutureExt as _;
use gpui::{
    Entity, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext, VisualTestContext, point,
    size,
};
use plop_core::{Direction, Id, ItemDetails, Kind, Query};

use super::*;
use crate::app::Page;
use crate::engine::{Engine, Found};

const ROOMY: Size<Pixels> = Size {
    width: px(900.),
    height: px(900.),
};

/// Asks the demo, which answers at once.
fn ask<T>(
    plop: &Entity<Plop>,
    cx: &mut VisualTestContext,
    ask: impl FnOnce(&dyn Engine) -> Found<T>,
) -> T
where
    T: Send + 'static,
{
    let found = plop.read_with(cx, |plop, _| plop.read(ask));
    let Some(Ok(found)) = found.now_or_never() else {
        panic!("the demo answers at once");
    };
    found
}

fn item(plop: &Entity<Plop>, id: Id, cx: &mut VisualTestContext) -> Option<ItemDetails> {
    ask(plop, cx, |engine| engine.item(id))
}

/// Everything that arrived with this in its message or its files' names.
fn with_words(plop: &Entity<Plop>, words: &str, cx: &mut VisualTestContext) -> Vec<Id> {
    let query = Query {
        direction: Some(Direction::Incoming),
        text: words.into(),
        ..Query::default()
    };
    let page = ask(plop, cx, |engine| engine.page(query, None, 100));
    page.items.iter().map(|item| item.id).collect()
}

/// Lets everything finish that waits for a moment.
fn wait(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(400));
    }
    cx.run_until_parked();
}

fn asking(plop: &Entity<Plop>, cx: &mut VisualTestContext) -> Option<Asking> {
    plop.read_with(cx, |plop, _| plop.asking.clone())
}

/// Presses the second button of a question that has nothing else to press.
fn agree(plop: &Entity<Plop>, cx: &mut VisualTestContext) {
    press("tab tab enter", cx);
    wait(cx);
    assert!(asking(plop, cx).is_none());
}

#[gpui::test]
fn a_notification_leads_to_what_it_is_about(cx: &mut TestAppContext) {
    draw("settings", ROOMY, cx, |plop, cx| {
        let photos = with_words(plop, "IMG_2041", cx)[0];
        assert!(!item(plop, photos, cx).unwrap().item.read);
        plop.update(cx, |plop, cx| {
            plop.wanted = Some((Direction::Incoming, photos));
            plop.go_to(Page::Received, cx);
        });
        wait(cx);
        assert!(cx.debug_bounds("details").is_some());
        assert!(item(plop, photos, cx).unwrap().item.read, "it was seen");
        // Something that was removed since.
        plop.update(cx, |plop, cx| {
            plop.wanted = Some((Direction::Incoming, Id::random()));
            cx.notify();
        });
        wait(cx);
        assert!(cx.debug_bounds("details").is_some());
        press("escape", cx);
        assert!(cx.debug_bounds("details").is_none());
    });
}

#[gpui::test]
fn several_things_are_tagged_with_the_keyboard(cx: &mut TestAppContext) {
    draw("received", ROOMY, cx, |plop, cx| {
        wait(cx);
        press("ctrl-f escape right shift-right menu down enter", cx);
        cx.simulate_input("summer");
        press("enter", cx);
        wait(cx);
        let tag = plop.read_with(cx, |plop, _| {
            let mut tags = plop.tags.iter();
            tags.find(|tag| tag.name == "summer").map(|tag| tag.id)
        });
        let tag = tag.expect("the tag was made");
        let query = Query {
            tags: vec![tag],
            ..Query::default()
        };
        let tagged = ask(plop, cx, |engine| engine.page(query.clone(), None, 100));
        assert_eq!(tagged.items.len(), 2);
        // The field is empty again and stays where it was, so the next one can follow.
        cx.simulate_input("WORK");
        press("enter", cx);
        wait(cx);
        let tagged = ask(plop, cx, |engine| engine.page(query, None, 100));
        assert!(tagged.items.iter().all(|item| item.tags.len() >= 2));
        let tags = plop.read_with(cx, |plop, _| plop.tags.len());
        assert_eq!(tags, 7, "the tag there was isn't made twice");
    });
}

#[gpui::test]
fn removing_asks_first_and_says_what_stays(cx: &mut TestAppContext) {
    draw("received", ROOMY, cx, |plop, cx| {
        wait(cx);
        let photos = with_words(plop, "IMG_2041", cx)[0];
        press("ctrl-f escape right left delete", cx);
        let Some(Asking::Delete(chosen)) = asking(plop, cx) else {
            panic!("it asks");
        };
        assert_eq!(chosen.items, [photos]);
        press("escape", cx);
        assert_eq!(asking(plop, cx), None);
        assert!(item(plop, photos, cx).is_some());
        press("ctrl-f escape delete", cx);
        agree(plop, cx);
        assert!(item(plop, photos, cx).is_none());

        // The demo's budget is open in another program.
        let budget = with_words(plop, "budget", cx)[0];
        plop.update(cx, |plop, cx| {
            plop.ask_about(vec![budget], Direction::Incoming, Asking::Delete, cx);
        });
        cx.run_until_parked();
        agree(plop, cx);
        assert!(item(plop, budget, cx).is_some());
        let message = plop.read_with(cx, |plop, _| plop.message.clone());
        let (_, words) = message.expect("it says why");
        assert_eq!(
            words,
            "“budget 2027.xlsx” stays in the list. Another program has it open. Try again later."
        );
    });
}

/// Clicks as Windows tells it: `click_count` is 2 for the second of a double-click.
fn click(position: gpui::Point<Pixels>, click_count: usize, cx: &mut VisualTestContext) {
    let button = MouseButton::Left;
    cx.simulate_event(MouseDownEvent {
        position,
        button,
        click_count,
        ..MouseDownEvent::default()
    });
    cx.simulate_event(MouseUpEvent {
        position,
        button,
        click_count,
        ..MouseUpEvent::default()
    });
    cx.run_until_parked();
}

#[gpui::test]
fn a_double_click_only_opens_the_details(cx: &mut TestAppContext) {
    let mut opened = 0;
    for x in (240..880).step_by(160) {
        for y in (180..880).step_by(35) {
            let at = point(px(x as f32), px(y as f32));
            draw("received", ROOMY, cx, |plop, cx| {
                wait(cx);
                click(at, 1, cx);
                click(at, 2, cx);
                assert_eq!(cx.opened_url(), None, "{at:?}");
                assert_eq!(asking(plop, cx), None, "{at:?}");
                if cx.debug_bounds("details").is_none() {
                    return;
                }
                opened += 1;
                // A click of its own counts again.
                press("escape", cx);
                assert!(cx.debug_bounds("details").is_none());
            });
        }
    }
    assert!(opened > 25, "{opened}");
}

#[gpui::test]
fn the_second_click_does_not_reach_what_was_below(cx: &mut TestAppContext) {
    draw("received", ROOMY, cx, |_, cx| {
        wait(cx);
        let at = point(px(330.), px(260.));
        click(at, 1, cx);
        assert!(cx.debug_bounds("details").is_some());
        // "Back" is clicked twice, and the second time the list is there again.
        let back = point(px(270.), px(45.));
        click(back, 1, cx);
        assert!(cx.debug_bounds("details").is_none());
        click(at, 2, cx);
        assert!(cx.debug_bounds("details").is_none());
        click(at, 1, cx);
        assert!(cx.debug_bounds("details").is_some());
    });
}

#[gpui::test]
fn enter_in_the_search_only_leads_to_the_list(cx: &mut TestAppContext) {
    draw("received", ROOMY, cx, |_, cx| {
        wait(cx);
        press("ctrl-f enter enter", cx);
        assert!(cx.debug_bounds("details").is_none());
        let keystroke = gpui::Keystroke::parse("enter").unwrap();
        cx.executor().advance_clock(crate::app::DOUBLE_CLICK);
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke,
            is_held: true,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("details").is_none(), "it's still held");
        press("enter", cx);
        assert!(cx.debug_bounds("details").is_some());
    });
}

#[gpui::test]
fn only_what_arrived_can_be_deleted(cx: &mut TestAppContext) {
    draw("sent", ROOMY, cx, |plop, cx| {
        wait(cx);
        // Only the first one is still on its way.
        press("ctrl-f escape space delete", cx);
        assert_eq!(asking(plop, cx), None);
        press("escape end delete", cx);
        wait(cx);
        press("delete", cx);
        assert!(matches!(asking(plop, cx), Some(Asking::Forget(_))));
        agree(plop, cx);
        let message = plop.read_with(cx, |plop, _| plop.message.clone());
        assert_eq!(message.unwrap().1, "Removed from the list.");
    });
    // The details have the same key, and say where a message is.
    draw("details-message", ROOMY, cx, |plop, cx| {
        wait(cx);
        assert!(cx.debug_bounds("saved in").is_some());
        press("delete", cx);
        assert!(matches!(asking(plop, cx), Some(Asking::Delete(_))));
    });
    draw("details-moving", ROOMY, cx, |plop, cx| {
        wait(cx);
        press("delete", cx);
        assert_eq!(asking(plop, cx), None);
    });
}

fn message(plop: &Entity<Plop>, cx: &mut VisualTestContext) -> Option<String> {
    let message = plop.read_with(cx, |plop, _| plop.message.clone());
    message.map(|(_, words)| words)
}

/// An engine that answers once it's told to.
fn slow_engine(plop: &Entity<Plop>, cx: &mut VisualTestContext) -> Taking {
    let engine = Taking::default();
    engine.is_slow.set(true);
    plop.update(cx, |plop, _| plop.engine = Some(Rc::new(engine.clone())));
    engine
}

#[gpui::test]
fn what_deleting_did_is_told_whatever_is_open_by_then(cx: &mut TestAppContext) {
    draw("delete", ROOMY, cx, |plop, cx| {
        wait(cx);
        let engine = slow_engine(plop, cx);
        press("tab tab enter", cx);
        assert_eq!(asking(plop, cx), None, "there's nothing left to cancel");
        wait(cx);
        assert_eq!(message(plop, cx).as_deref(), Some("Deleting…"));
        plop.update(cx, |plop, cx| {
            plop.go_to(Page::Tags, cx);
            plop.ask(Some(Asking::NewTag), cx);
        });
        wait(cx);
        engine.let_through();
        wait(cx);
        let told = message(plop, cx).expect("it says what became of it");
        assert!(told.starts_with("“beach-day.mov”"), "{told}");
        assert_eq!(asking(plop, cx), Some(Asking::NewTag));
    });
}

#[gpui::test]
fn it_says_so_when_there_is_nothing_to_ask_about(cx: &mut TestAppContext) {
    draw("received", ROOMY, cx, |plop, cx| {
        wait(cx);
        let ask_about = |id, cx: &mut VisualTestContext| {
            plop.update(cx, |plop, cx| {
                plop.ask_about(vec![id], Direction::Incoming, Asking::Delete, cx);
            });
            wait(cx);
            assert_eq!(asking(plop, cx), None);
            message(plop, cx)
        };
        let gone = ask_about(Id::random(), cx);
        assert_eq!(gone.as_deref(), Some("It isn't in the list any more."));
        plop.update(cx, |plop, _| plop.engine = None);
        let unread = ask_about(Id::random(), cx);
        assert_eq!(unread.as_deref(), Some("Plop is closing."));
    });
}

#[gpui::test]
fn an_answer_after_the_question_was_closed_is_told(cx: &mut TestAppContext) {
    for refuses in [false, true] {
        draw("password", ROOMY, cx, |plop, cx| {
            wait(cx);
            let engine = slow_engine(plop, cx);
            engine.refuses.set(refuses);
            cx.simulate_input("secret");
            press("tab", cx);
            cx.simulate_input("secret");
            press("enter", cx);
            assert_eq!(engine.sent.borrow().len(), 1);
            press("escape", cx);
            assert_eq!(asking(plop, cx), None);
            engine.let_through();
            wait(cx);
            let told = message(plop, cx).expect("it says how it went");
            assert_eq!(told == "Your password was changed.", !refuses, "{told}");
        });
    }
}

#[gpui::test]
fn a_name_another_tag_has_leads_to_merging(cx: &mut TestAppContext) {
    draw("tag-rename", ROOMY, cx, |plop, cx| {
        wait(cx);
        let Some(Asking::RenameTag(tag)) = asking(plop, cx) else {
            panic!("it asks for a name");
        };
        press("ctrl-a", cx);
        cx.simulate_input("Recipes");
        press("enter", cx);
        wait(cx);
        let Some(Asking::MergeTag { tag: old, into }) = asking(plop, cx) else {
            panic!("it offers to merge them");
        };
        assert_eq!(old, tag);
        agree(plop, cx);
        plop.read_with(cx, |plop, _| {
            assert!(plop.tag(&tag).is_none());
            assert!(plop.tag(&into).is_some_and(|tag| tag.count > 5));
        });
    });
}

#[gpui::test]
fn the_list_is_kept_for_as_long_as_the_person_agrees_to(cx: &mut TestAppContext) {
    draw("keeps", ROOMY, cx, |plop, cx| {
        let keeps = |cx: &mut VisualTestContext| {
            plop.read_with(cx, |plop, _| {
                plop.snapshot.as_ref().unwrap().settings.library_keeps
            })
        };
        assert_eq!(keeps(cx), None, "off until someone wants it");
        agree(plop, cx);
        assert_eq!(keeps(cx), Some(90));
    });
}

#[gpui::test]
fn a_moved_file_is_found_again(cx: &mut TestAppContext) {
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    draw("details-missing", ROOMY, cx, |plop, cx| {
        wait(cx);
        let id = with_words(plop, "IMG_1850", cx)[0];
        let missing = ask(plop, cx, |engine| engine.missing_files(vec![id]));
        assert_eq!(missing.len(), 1);
        let name = "IMG_1850.HEIC";
        plop.update(cx, |plop, cx| {
            plop.locate(id, missing[0].position, name, cx)
        });
        cx.run_until_parked();
        cx.simulate_path_prompt_response(|options| {
            assert!(!options.multiple && !options.directories);
            Some(vec![here.clone()])
        });
        wait(cx);
        let path = item(plop, id, cx).unwrap().files[0].path.clone();
        assert_eq!(path.as_ref(), Some(&here));
    });
}

#[gpui::test]
fn the_list_is_saved_where_the_person_says(cx: &mut TestAppContext) {
    draw("settings", ROOMY, cx, |plop, cx| {
        plop.update(cx, Plop::export_library);
        cx.run_until_parked();
        cx.simulate_new_path_selection(|folder| Some(folder.join("list.json")));
        wait(cx);
        let message = plop.read_with(cx, |plop, _| plop.message.clone());
        let (_, words) = message.expect("it says that it's done");
        assert!(words.starts_with("The list was saved ("), "{words}");
        // Changing one's mind says nothing.
        plop.update(cx, |plop, cx| {
            plop.message = None;
            plop.export_library(cx);
        });
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| None);
        wait(cx);
        assert_eq!(plop.read_with(cx, |plop, _| plop.message.clone()), None);
    });
}

#[gpui::test]
fn a_link_opens_only_when_it_is_pressed(cx: &mut TestAppContext) {
    draw("details-link", size(px(900.), px(900.)), cx, |_, cx| {
        wait(cx);
        assert_eq!(cx.opened_url(), None);
        // Back, the star, the one before and the next one come first.
        press("tab tab tab tab tab enter", cx);
        wait(cx);
        let opened = cx.opened_url();
        assert_eq!(
            opened.as_deref(),
            Some("https://example.com/blueberry-pancakes")
        );
    });
}

#[gpui::test]
fn filters_are_chosen_with_the_keyboard(cx: &mut TestAppContext) {
    draw("received", ROOMY, cx, |plop, cx| {
        wait(cx);
        // The search, "Filters", "Calendar", then the first kind.
        press("ctrl-f tab enter", cx);
        wait(cx);
        press("tab tab enter", cx);
        wait(cx);
        let photos = Query {
            direction: Some(Direction::Incoming),
            kinds: vec![Kind::Image],
            ..Query::default()
        };
        let photos = ask(plop, cx, |engine| engine.page(photos, None, 100));
        let found = cx.debug_bounds("found").expect("it says how many");
        assert!(found.size.width > px(0.));
        // Escape closes the filters, and Ctrl+A selects only what was found.
        press("escape ctrl-a delete", cx);
        let Some(Asking::Delete(chosen)) = asking(plop, cx) else {
            panic!("it asks");
        };
        assert_eq!(chosen.items.len(), photos.items.len());
    });
}
