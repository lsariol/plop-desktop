//! Draws every scene of the demo in windows that exist only in memory, or into picture files.

mod library;
mod way;

use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::channel::mpsc::unbounded;
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, ClipboardEntry, ClipboardItem, Context,
    Entity, ExternalPaths, FileDropEvent, MouseDownEvent, Pixels, PlatformInput, QuitMode, Size,
    TestAppContext, VisualTestContext, Window, WindowOptions, point, px,
};
use gpui_component::Root;
use plop_core::{Command, Id, Reply, Stage, Transfer};
use plop_os::window::ContrastTheme;

use super::{Assets, QuickSend, Shell, Tags};
use crate::app::tests::Taking;
use crate::app::{Asking, InSight, Plop};
use crate::drafts::{Draft, Place};
use crate::engine::{Answer, Engine};
use crate::palette::{DARK, LIGHT, Palette};
use crate::profile::Profile;
use crate::thumbnails::{Starting, helper};
use crate::{demo, quick, theme};

const SMALLEST: Size<Pixels> = Size {
    width: px(640.),
    height: px(480.),
};

const ROOMY: Size<Pixels> = Size {
    width: px(1300.),
    height: px(2400.),
};

const USUAL: Size<Pixels> = Size {
    width: px(900.),
    height: px(660.),
};

/// Scenes with more than the usual window shows at once.
const TALL: [&str; 6] = [
    "settings",
    "send-many",
    "send-long",
    "sent",
    "sent-over",
    "sent-long",
];

const PAGES: [&str; 78] = [
    "welcome",
    "expired",
    "removed",
    "waiting",
    "comparing",
    "confirmed",
    "phone",
    "phone-expired",
    "done",
    "empty",
    "received",
    "received-list",
    "many",
    "many-list",
    "receiving",
    "trouble",
    "database",
    "offline",
    "too-old",
    "replaced",
    "devices",
    "invite",
    "joining",
    "compare",
    "settings",
    "update",
    "broken",
    "long-text",
    "settings-old-server",
    "defaults",
    "shortcut",
    "shortcut-f-key",
    "limits",
    "send",
    "send-full",
    "send-many",
    "send-choose",
    "send-asleep",
    "send-offline",
    "send-not-kept",
    "send-large",
    "send-direct",
    "send-gone",
    "send-alone",
    "send-long",
    "sent",
    "sent-list",
    "on-the-way",
    "on-the-way-list",
    "sent-over",
    "sent-long",
    "sent-long-list",
    "sent-empty",
    "received-gallery",
    "details-photos",
    "details-photo",
    "details-video",
    "details-both",
    "details-message",
    "details-link",
    "details-papers",
    "details-missing",
    "details-program",
    "details-failed",
    "details-moving",
    "details-sent",
    "details-stuck",
    "details-went",
    "details-paused",
    "details-waiting",
    "details-redirected",
    "sent-direct",
    "sent-direct-list",
    "details-direct",
    "details-direct-off",
    "details-transfer",
    "tags",
    "tags-none",
];

/// In Quick Send's window.
const QUICK: [&str; 10] = [
    "quick",
    "quick-full",
    "quick-many",
    "quick-choose",
    "quick-asleep",
    "quick-not-kept",
    "quick-direct",
    "quick-gone",
    "quick-alone",
    "quick-long",
];

const QUESTIONS: [&str; 26] = [
    "remove",
    "remove-phone",
    "remove-both",
    "remove-pc",
    "remove-old-server",
    "long-names",
    "rename",
    "password",
    "quit",
    "install",
    "sign-out",
    "forget",
    "forget-many",
    "forget-sent",
    "delete",
    "delete-both",
    "delete-message",
    "delete-many",
    "keeps",
    "tag-new",
    "tag-rename",
    "tag-merge",
    "tag-delete",
    "redirect",
    "redirect-one",
    "redirect-again",
];

pub(super) fn start(cx: &mut App) -> Entity<Plop> {
    let mut profile = Profile::find().unwrap();
    profile.settings = std::env::temp_dir().join("plop-test-no-settings");
    profile.data = std::env::temp_dir().join("plop-test-no-data");
    let (_, asks) = unbounded();
    let plop = Plop::start(Rc::new(profile), asks, cx);
    plop.update(cx, |plop, cx| {
        plop.is_demo = true;
        let (demo, events) = demo::Demo::new(cx.background_executor());
        plop.use_engine(Rc::new(demo), events, cx);
    });
    plop
}

/// The window's content for a scene.
fn root(scene: &str, plop: &Entity<Plop>, window: &mut Window, cx: &mut Context<Root>) -> Root {
    if demo::is_quick(scene) {
        let view = cx.new(|cx| QuickSend::new(plop.clone(), window, cx));
        Root::new(view, window, cx)
    } else {
        let view = cx.new(|cx| Shell::new(plop.clone(), window, cx));
        Root::new(view, window, cx)
    }
}

/// Shows a scene and runs `check` on it.
fn draw(
    scene: &str,
    window_size: Size<Pixels>,
    cx: &mut TestAppContext,
    check: impl FnOnce(&Entity<Plop>, &mut VisualTestContext),
) {
    let plop = cx.update(|cx| {
        gpui_component::init(cx);
        super::bind_keys(cx);
        theme::refresh(cx);
        start(cx)
    });
    let window = cx.open_window(window_size, |window, cx| root(scene, &plop, window, cx));
    let known = plop.update(cx, |plop, cx| demo::show(scene, plop, cx));
    assert!(known, "{scene}");
    if demo::is_quick(scene) {
        plop.update(cx, |plop, _| plop.quick = Some(window.into()));
    }
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    check(&plop, &mut cx);
}

#[gpui::test]
fn every_scene_can_be_drawn(cx: &mut TestAppContext) {
    for scene in PAGES {
        for window_size in [SMALLEST, USUAL] {
            draw(scene, window_size, cx, |_, _| {});
        }
    }
    for scene in QUICK {
        for window_size in [quick::SMALLEST, quick::SIZE] {
            draw(scene, window_size, cx, |_, _| {});
        }
    }
}

#[gpui::test]
fn a_slow_start_says_what_it_is_doing(cx: &mut TestAppContext) {
    draw("received", USUAL, cx, |plop, cx| {
        plop.update(cx, |plop, cx| {
            plop.snapshot = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("getting-ready"), None);
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert!(cx.debug_bounds("getting-ready").is_some());
    });
}

#[gpui::test]
fn a_question_never_hides_its_buttons(cx: &mut TestAppContext) {
    let sizes = QUESTIONS.map(|scene| [(scene, 1.), (scene, 1.5), (scene, 2.25)]);
    for (scene, text) in sizes.concat() {
        cx.update(|cx| cx.set_global(theme::Forced(LIGHT, text)));
        draw(scene, SMALLEST, cx, |plop, cx| {
            keeps_its_buttons(scene, cx);
            if matches!(scene, "quit" | "install") {
                return;
            }
            assert!(cx.debug_bounds("asks next").is_none());
            plop.update(cx, |plop, cx| plop.ask_in_turn(Asking::Quit, cx));
            cx.run_until_parked();
            assert!(cx.debug_bounds("asks next").is_some(), "{scene}");
            keeps_its_buttons(scene, cx);
        });
    }
}

fn keeps_its_buttons(scene: &str, cx: &mut VisualTestContext) {
    let buttons = cx.debug_bounds("buttons").expect("a question has buttons");
    let dialog = cx.debug_bounds("dialog-0").expect("a question is a dialog");
    assert!(buttons.size.height >= px(40.), "{scene}: {buttons:?}");
    assert!(
        buttons.bottom() <= dialog.bottom(),
        "{scene}: {buttons:?} in {dialog:?}"
    );
    assert!(
        buttons.right() <= dialog.right(),
        "{scene}: {buttons:?} in {dialog:?}"
    );
    assert!(dialog.bottom() <= SMALLEST.height, "{scene}: {dialog:?}");
}

#[gpui::test]
fn a_long_question_can_be_read_with_the_keyboard(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(theme::Forced(LIGHT, 2.25)));
    draw("delete-many", SMALLEST, cx, |_, cx| {
        let hidden = |cx: &mut VisualTestContext| {
            let words = cx.debug_bounds("question").expect("there's a question");
            words.bottom() - cx.debug_bounds("buttons").unwrap().top()
        };
        assert!(hidden(cx) > px(0.), "it should be too long for this window");
        press("pagedown pagedown pagedown pagedown", cx);
        assert!(hidden(cx) <= px(0.), "{:?}", hidden(cx));
        press("home", cx);
        assert!(hidden(cx) > px(0.));
    });
}

#[gpui::test]
fn removing_a_phone_asks_about_its_inbox(cx: &mut TestAppContext) {
    for (scene, size) in [("remove-phone", SMALLEST), ("remove-both", USUAL)] {
        draw(scene, size, cx, |_, cx| {
            let inboxes = cx.debug_bounds("inboxes").expect("there's a choice");
            let buttons = cx.debug_bounds("buttons").unwrap();
            assert!(inboxes.bottom() <= buttons.top(), "{scene}: {inboxes:?}");
        });
    }
    draw("remove-pc", SMALLEST, cx, |_, cx| {
        assert_eq!(cx.debug_bounds("inboxes"), None);
    });
}

#[gpui::test]
fn a_list_of_devices_shows_that_it_goes_on(cx: &mut TestAppContext) {
    // What's left of the usual window inside its frame.
    let inside = gpui::size(px(884.), px(621.));
    draw("remove", inside, cx, |plop, cx| {
        let second = cx.debug_bounds("lost Tablet").expect("two devices follow");
        let inboxes = cx.debug_bounds("inboxes").unwrap();
        assert!(second.top() + px(60.) < inboxes.top(), "{second:?}");
        // "Remove" asks for the missing choice, and that has to fit too.
        press("tab tab tab tab tab tab tab tab enter", cx);
        assert!(plop.read_with(cx, |plop, _| plop.asking.is_some()));
        let second = cx.debug_bounds("lost Tablet").unwrap();
        let buttons = cx.debug_bounds("buttons").unwrap();
        let dialog = cx.debug_bounds("dialog-0").unwrap();
        assert!(second.bottom() < buttons.top(), "{second:?}");
        assert!(buttons.bottom() <= dialog.bottom(), "{buttons:?}");
        assert!(dialog.bottom() <= inside.height, "{dialog:?}");
    });
}

/// Presses and lets go of each key, as buttons wait for the second.
pub(super) fn press(keys: &str, cx: &mut VisualTestContext) {
    for key in keys.split(' ') {
        cx.simulate_keystrokes(key);
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
    }
}

#[gpui::test]
fn enter_presses_the_button_that_has_the_focus(cx: &mut TestAppContext) {
    let sent = |keys: &str, scene, cx: &mut TestAppContext| {
        let engine = Taking::default();
        let mut open = false;
        draw(scene, SMALLEST, cx, |plop, cx| {
            let (_, events) = unbounded();
            plop.update(cx, |plop, cx| {
                plop.use_engine(Rc::new(engine.clone()), events, cx);
            });
            press(keys, cx);
            open = plop.read_with(cx, |plop, _| plop.asking.is_some());
        });
        (engine.sent.borrow().len(), open)
    };
    assert_eq!(sent("enter", "remove-pc", cx), (0, true));
    assert_eq!(sent("tab enter", "remove-pc", cx), (0, false));
    assert_eq!(sent("tab tab enter", "remove-pc", cx), (1, false));
    // In a text field, it's the answer itself.
    assert_eq!(sent("enter", "rename", cx), (1, false));
    assert_eq!(sent("escape", "remove-pc", cx), (0, false));
}

#[gpui::test]
fn an_inbox_is_kept_with_the_keyboard_alone(cx: &mut TestAppContext) {
    // Two choices, "Cancel", "Remove".
    let keeps = |keys: &str, scene, cx: &mut TestAppContext| {
        let engine = Taking::default();
        draw(scene, SMALLEST, cx, |plop, cx| {
            let (_, events) = unbounded();
            plop.update(cx, |plop, cx| {
                plop.use_engine(Rc::new(engine.clone()), events, cx);
            });
            engine.refuses.set(true);
            press(keys, cx);
            // Without a connection, the question stays and so does the answer.
            engine.refuses.set(false);
            press("enter", cx);
            assert!(plop.read_with(cx, |plop, _| plop.asking.is_none()));
        });
        let sent = engine.sent.borrow();
        let kept = sent.iter().map(|command| match command {
            Command::Revoke { keep_received, .. } => *keep_received,
            other => panic!("{other:?}"),
        });
        kept.collect::<Vec<_>>()
    };
    let without = keeps("tab tab tab tab enter", "remove-phone", cx);
    assert_eq!(without, [false, false]);
    let with = keeps("tab tab space tab tab enter", "remove-phone", cx);
    assert_eq!(with, [true, true]);
    // There's nothing to choose.
    assert_eq!(keeps("tab tab enter", "remove-pc", cx), [false, false]);
    let old = keeps("tab tab enter", "remove-old-server", cx);
    assert_eq!(old, [false, false]);
}

fn draft(plop: &Entity<Plop>, place: Place, cx: &mut VisualTestContext) -> Draft {
    cx.run_until_parked();
    plop.read_with(cx, |plop, _| plop.outbox.at(place).draft.clone())
}

/// An engine that takes everything.
struct Willing;

impl Engine for Willing {
    fn run(&self, _: Command) -> Answer {
        async { Ok(Reply::Sending(Id::random())) }.boxed()
    }
}

#[gpui::test]
fn sending_works_with_the_keyboard_alone(cx: &mut TestAppContext) {
    draw("quick", quick::SIZE, cx, |plop, cx| {
        let (_, events) = unbounded();
        plop.update(cx, |plop, cx| plop.use_engine(Rc::new(Willing), events, cx));
        // The message has the focus right away.
        cx.simulate_input("hello");
        assert_eq!(draft(plop, Place::Quick, cx).text, "hello");
        let focused = |cx: &mut VisualTestContext| cx.update(|window, cx| window.focused(cx));
        let message = focused(cx);
        cx.simulate_keystrokes("tab");
        assert!(focused(cx) != message, "Tab leaves the text box");
        cx.simulate_keystrokes("shift-tab");
        assert!(focused(cx) == message);
        assert_eq!(draft(plop, Place::Quick, cx).text, "hello");
        cx.simulate_keystrokes("enter ctrl-enter");
        assert_eq!(draft(plop, Place::Quick, cx), Draft::default());
        assert!(plop.read_with(cx, |plop, _| plop.quick.is_none()));
    });
}

#[gpui::test]
fn a_device_is_chosen_with_the_keyboard(cx: &mut TestAppContext) {
    draw("quick", quick::SIZE, cx, |plop, cx| {
        let chosen = |cx: &mut VisualTestContext| draft(plop, Place::Quick, cx).to;
        let press = |keys: &str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
        };
        press("shift-tab shift-tab", cx);
        press("enter down enter", cx);
        let first = chosen(cx).expect("a device was chosen");
        // The list opens again, from where the focus was before.
        press("enter down down enter", cx);
        let second = chosen(cx).unwrap();
        assert_ne!(first, second);
        press("enter down escape", cx);
        assert_eq!(chosen(cx), Some(second));
        assert!(plop.read_with(cx, |plop, _| plop.quick.is_some()));
    });
}

#[gpui::test]
fn escape_closes_quick_send_and_keeps_the_draft(cx: &mut TestAppContext) {
    draw("quick-full", quick::SIZE, cx, |plop, cx| {
        let before = draft(plop, Place::Quick, cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(plop.read_with(cx, |plop, _| plop.quick.is_none()));
        assert_eq!(draft(plop, Place::Quick, cx), before);
    });
}

#[gpui::test]
fn files_are_pasted_and_dropped_but_text_is_typed(cx: &mut TestAppContext) {
    let here = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    draw("quick", quick::SIZE, cx, |plop, cx| {
        let copy = |entry, cx: &mut VisualTestContext| {
            cx.write_to_clipboard(ClipboardItem {
                entries: vec![entry],
            });
            cx.simulate_keystrokes("ctrl-v");
        };
        let paths = |name: &str| ExternalPaths(vec![here.join(name)].into());
        copy(ClipboardEntry::ExternalPaths(paths("Cargo.toml")), cx);
        let text = gpui::ClipboardString::new("and words".into());
        copy(ClipboardEntry::String(text), cx);
        let position = point(px(200.), px(200.));
        for event in [
            FileDropEvent::Entered {
                position,
                paths: paths("build.rs"),
            },
            FileDropEvent::Submit { position },
        ] {
            cx.update(|window, cx| {
                window.dispatch_event(PlatformInput::FileDrop(event), cx);
            });
        }
        let draft = draft(plop, Place::Quick, cx);
        assert_eq!(draft.text, "and words");
        let files: Vec<_> = draft.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(files, [here.join("Cargo.toml"), here.join("build.rs")]);
    });
}

#[gpui::test]
fn the_send_button_is_always_in_sight(cx: &mut TestAppContext) {
    let pages = PAGES.into_iter().filter(|scene| scene.starts_with("send"));
    let pages = pages.map(|scene| (scene, SMALLEST));
    let quick = QUICK.into_iter().map(|scene| (scene, quick::SMALLEST));
    for (scene, size) in pages.chain(quick) {
        if scene.ends_with("alone") {
            continue;
        }
        draw(scene, size, cx, |_, cx| {
            let button = cx.debug_bounds("send").expect("there's a button");
            assert!(button.bottom() <= size.height, "{scene}: {button:?}");
        });
    }
}

/// Writes every scene in every theme to `.dev/shots`. Its windows are never shown:
/// cargo test -p plop-app pictures -- --ignored
/// With PLOP_PICTURES=library, only those with that in their name.
#[test]
#[ignore = "makes pictures to look at"]
fn pictures() {
    gpui::Application::with_platform(gpui_platform::current_platform(false))
        .with_assets(Assets)
        .with_quit_mode(QuitMode::Explicit)
        .run(|cx| {
            gpui_component::init(cx);
            super::bind_keys(cx);
            theme::load_font(cx);
            demo::pictures::make().unwrap();
            cx.set_global(Starting(helper::beside));
            cx.spawn(async |cx| {
                let night = theme::in_contrast(ContrastTheme {
                    window: 0x000000,
                    text: 0xFFFFFF,
                    link: 0x8080FF,
                    highlight: 0xD6B4FD,
                    on_highlight: 0x2B2B2B,
                });
                for (name, palette) in [("light", LIGHT), ("dark", DARK), ("contrast", night)] {
                    for scene in PAGES.into_iter().chain(QUESTIONS).chain(QUICK) {
                        let shot = Shot::of(scene, name);
                        shot.take(palette, cx).await.unwrap();
                    }
                    for (scene, act) in ACTS {
                        let shot = Shot::of(scene, name).after(act);
                        shot.take(palette, cx).await.unwrap();
                    }
                    let usual =
                        LIBRARY.map(|(scene, size, keys, file)| (scene, size, keys, 1., file));
                    for (scene, size, keys, text, file) in usual.into_iter().chain(ENLARGED) {
                        let shot = Shot {
                            scene,
                            act: (!keys.is_empty()).then_some(Act::Keys(keys)),
                            size: gpui::size(px(size.0), px(size.1)),
                            text,
                            file: format!("library/{file}-{name}"),
                        };
                        shot.take(palette, cx).await.unwrap();
                    }
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}

/// Something a person does before the picture is taken.
#[derive(Clone, Copy, Debug)]
enum Act {
    /// Holds files over the window.
    Drag,
    /// Opens the list at a place in the window.
    Open(u16, u16),
    /// Changes Quick Send's shortcut.
    Record,
    /// Presses keys one after the other: `tab*3` three times, and `wait` lets things settle.
    Keys(&'static str),
}

/// A scene, the window's size, the keys pressed in it and the picture's name.
type InLibrary = (&'static str, (f32, f32), &'static str, &'static str);

const LIBRARY: [InLibrary; 68] = [
    ("received", (900., 1000.), "", "received-tiles"),
    ("received", (900., 1000.), "end", "received-tiles-end"),
    ("received", (640., 900.), "", "received-tiles-narrow"),
    ("received", (1500., 950.), "", "received-tiles-wide"),
    ("received-list", (900., 1000.), "", "received-list"),
    ("received-list", (640., 700.), "", "received-list-narrow"),
    ("received-gallery", (900., 800.), "", "received-gallery"),
    (
        "received-gallery",
        (640., 600.),
        "",
        "received-gallery-narrow",
    ),
    ("empty", (900., 660.), "", "received-empty"),
    ("empty-gallery", (900., 660.), "", "received-gallery-empty"),
    ("receiving", (900., 660.), "", "received-under-way"),
    ("sent", (900., 1000.), "", "sent-tiles"),
    ("sent-list", (900., 800.), "", "sent-list"),
    ("sent-over", (900., 660.), "", "sent-went-wrong"),
    (
        "received",
        (900., 660.),
        "right shift-right shift-down",
        "received-selected",
    ),
    (
        "received-list",
        (900., 660.),
        "down shift-down shift-down",
        "received-list-selected",
    ),
    ("received", (900., 760.), "right menu", "received-menu"),
    (
        "received",
        (900., 660.),
        "ctrl-a menu",
        "received-menu-of-several",
    ),
    (
        "received",
        (900., 660.),
        "ctrl-f p a n c a k e",
        "search-found",
    ),
    (
        "received",
        (900., 660.),
        "ctrl-f z e b r a",
        "search-nothing",
    ),
    ("received", (900., 900.), "ctrl-f tab enter wait", "filters"),
    (
        "received",
        (640., 560.),
        "ctrl-f tab enter wait",
        "filters-narrow",
    ),
    (
        "received",
        (900., 900.),
        "ctrl-f tab enter wait tab*2 enter tab enter wait escape wait",
        "filters-active",
    ),
    ("many", (900., 800.), "ctrl-f tab*2 enter wait", "calendar"),
    (
        "many",
        (640., 660.),
        "ctrl-f tab*2 enter wait",
        "calendar-narrow",
    ),
    (
        "many",
        (900., 800.),
        "ctrl-f tab*2 enter wait tab*3 left*2 up",
        "calendar-keyboard",
    ),
    (
        "received",
        (900., 760.),
        "right shift-right shift-tab*8 enter wait",
        "tags-of-several",
    ),
    ("details-photos", (900., 1100.), "", "details-photos"),
    ("details-photos", (1300., 900.), "", "details-photos-wide"),
    (
        "received",
        (900., 660.),
        "right enter wait end wait",
        "details-photos-end",
    ),
    ("details-photo", (1300., 900.), "", "details-photo-wide"),
    ("details-photo", (640., 700.), "", "details-photo-narrow"),
    ("details-video", (900., 800.), "", "details-video"),
    ("details-both", (1300., 900.), "", "details-both"),
    ("details-message", (900., 800.), "", "details-message"),
    ("details-link", (900., 800.), "", "details-link"),
    ("details-papers", (900., 900.), "", "details-papers"),
    ("details-missing", (900., 800.), "", "details-missing"),
    ("details-program", (900., 800.), "", "details-program"),
    ("details-failed", (900., 800.), "", "details-failed"),
    ("details-moving", (900., 800.), "", "details-moving"),
    ("details-sent", (1300., 900.), "", "details-sent"),
    ("details-stuck", (900., 800.), "", "details-stuck"),
    ("tags", (900., 660.), "", "tags"),
    ("tags", (900., 760.), "tab*8 enter", "tags-open"),
    ("tags-none", (900., 660.), "", "tags-none"),
    ("forget", (900., 660.), "", "ask-forget"),
    ("forget-many", (900., 660.), "", "ask-forget-many"),
    ("delete", (900., 660.), "", "ask-delete"),
    ("delete-both", (900., 660.), "", "ask-delete-both"),
    ("delete-many", (900., 660.), "", "ask-delete-many"),
    ("forget-sent", (900., 660.), "", "ask-forget-sent"),
    ("keeps", (900., 660.), "", "ask-keeps"),
    ("tag-merge", (900., 660.), "", "ask-tag-merge"),
    ("settings", (900., 1330.), "", "settings"),
    ("limits", (900., 1330.), "", "settings-limits"),
    (
        "shortcut-f-key",
        (900., 660.),
        "",
        "settings-shortcut-f-key",
    ),
    ("on-the-way", (900., 860.), "", "way-tiles"),
    ("on-the-way-list", (900., 760.), "", "way-list"),
    ("on-the-way", (900., 860.), "right menu", "way-menu"),
    ("details-paused", (1300., 900.), "", "way-details-paused"),
    ("details-waiting", (900., 800.), "", "way-details-waiting"),
    ("details-transfer", (1300., 900.), "", "way-details-full"),
    (
        "details-transfer",
        (900., 1500.),
        "",
        "way-details-full-narrow",
    ),
    ("details-went", (1300., 1000.), "", "way-details-over"),
    ("redirect", (900., 660.), "", "ask-redirect"),
    (
        "details-redirected",
        (900., 800.),
        "",
        "way-details-redirected",
    ),
    ("redirect-again", (900., 660.), "", "ask-redirect-again"),
];

/// The same with the text enlarged in Windows: the scene, the window's size, the keys, how much
/// and the picture's name.
type Enlarged = (&'static str, (f32, f32), &'static str, f32, &'static str);

const ENLARGED: [Enlarged; 14] = [
    ("received", (900., 900.), "", 1.5, "large-text-tiles"),
    ("received", (900., 900.), "", 2.25, "largest-text-tiles"),
    ("received", (640., 480.), "", 2.25, "largest-text-smallest"),
    ("received-list", (900., 900.), "", 2.25, "largest-text-list"),
    (
        "received",
        (900., 900.),
        "ctrl-f tab enter wait",
        2.,
        "large-text-filters",
    ),
    (
        "many",
        (900., 900.),
        "ctrl-f tab*2 enter wait",
        2.,
        "large-text-calendar",
    ),
    ("details-both", (900., 900.), "", 2., "large-text-details"),
    ("tags", (900., 900.), "tab*8 enter", 2., "large-text-tags"),
    ("delete-many", (640., 480.), "", 2.25, "largest-text-ask"),
    ("settings", (900., 900.), "", 2., "large-text-settings"),
    ("on-the-way", (900., 1100.), "", 2., "large-text-way-tiles"),
    (
        "on-the-way-list",
        (900., 900.),
        "",
        2.,
        "large-text-way-list",
    ),
    (
        "details-transfer",
        (1300., 1300.),
        "",
        2.,
        "large-text-way-details",
    ),
    ("redirect", (640., 480.), "", 2.25, "largest-text-redirect"),
];

const ACTS: [(&str, Act); 6] = [
    ("send-full", Act::Drag),
    ("quick", Act::Drag),
    ("send", Act::Open(320, 98)),
    ("quick-long", Act::Open(90, 35)),
    ("defaults", Act::Open(790, 100)),
    ("shortcut", Act::Record),
];

fn perform(act: Act, plop: &Entity<Plop>, window: &mut Window, cx: &mut App) {
    match act {
        Act::Drag => {
            let paths = vec![std::path::PathBuf::from(r"C:\Users\Sam\pancakes.jpg")];
            let entered = FileDropEvent::Entered {
                position: point(px(200.), px(200.)),
                paths: ExternalPaths(paths.into()),
            };
            window.dispatch_event(PlatformInput::FileDrop(entered), cx);
        }
        Act::Open(x, y) => {
            let press = MouseDownEvent {
                position: point(px(f32::from(x)), px(f32::from(y))),
                click_count: 1,
                ..Default::default()
            };
            window.dispatch_event(PlatformInput::MouseDown(press), cx);
        }
        Act::Record => plop.update(cx, |plop, cx| plop.record_shortcut(window, cx)),
        // They need time in between; see `press_in`.
        Act::Keys(_) => {}
    }
}

async fn press_in(
    keys: &str,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<(), Box<dyn std::error::Error>> {
    // From the search, Escape leads to the library.
    for key in ["ctrl-f", "escape"].into_iter().chain(keys.split(' ')) {
        if key == "wait" {
            settle(window, cx).await?;
            continue;
        }
        let (key, times) = key.split_once('*').unwrap_or((key, "1"));
        for _ in 0..times.parse()? {
            let keystroke = gpui::Keystroke::parse(key)?;
            window.update(cx, |_, window, cx| {
                window.dispatch_keystroke(keystroke.clone(), cx);
                let up = PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke });
                window.dispatch_event(up, cx);
                window.draw(cx).clear(cx);
            })?;
        }
    }
    Ok(())
}

/// Pictures load and movements end between the frames.
async fn settle(window: AnyWindowHandle, cx: &mut AsyncApp) -> gpui::Result<()> {
    for _ in 0..8 {
        cx.background_executor()
            .timer(Duration::from_millis(60))
            .await;
        window.update(cx, |_, window, cx| window.draw(cx).clear(cx))?;
    }
    Ok(())
}

/// A picture of a scene to take.
struct Shot {
    scene: &'static str,
    act: Option<Act>,
    size: Size<Pixels>,
    /// How much larger than usual the text is.
    text: f32,
    /// In `.dev/shots`, without its ending.
    file: String,
}

impl Shot {
    fn of(scene: &'static str, palette: &str) -> Self {
        let size = if demo::is_quick(scene) {
            quick::SIZE
        } else if TALL.contains(&scene) {
            gpui::size(USUAL.width, px(1200.))
        } else {
            USUAL
        };
        Self {
            scene,
            act: None,
            size,
            text: 1.,
            file: format!("{palette}-{scene}"),
        }
    }

    fn after(mut self, act: Act) -> Self {
        self.file += match act {
            Act::Drag => "-drag",
            Act::Open(..) => "-open",
            Act::Record => "-record",
            Act::Keys(_) => "-keys",
        };
        self.act = Some(act);
        self
    }

    async fn take(
        self,
        palette: Palette,
        cx: &mut AsyncApp,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let wanted = std::env::var("PLOP_PICTURES").unwrap_or_default();
        if !self.file.contains(&wanted) {
            return Ok(());
        }
        let (window, plop) = cx.update(|cx| {
            cx.set_global(theme::Forced(palette, self.text));
            theme::refresh(cx);
            let plop = start(cx);
            let options = WindowOptions {
                focus: false,
                show: false,
                ..Default::default()
            };
            let window = cx.open_window(options, |window, cx| {
                cx.new(|cx| root(self.scene, &plop, window, cx))
            })?;
            plop.update(cx, |plop, cx| demo::show(self.scene, plop, cx));
            gpui::Result::<_>::Ok((AnyWindowHandle::from(window), plop))
        })?;
        let (number, scale) = window.update(cx, |_, window, _| {
            (crate::app::handle(window), window.scale_factor())
        })?;
        let pixels = |length: Pixels| (f32::from(length) * scale) as i32;
        // GPUI only notices the new size outside its own updates.
        plop_os::window::resize_quietly(number, pixels(self.size.width), pixels(self.size.height));
        settle(window, cx).await?;
        if let Some(act) = self.act {
            window.update(cx, |_, window, cx| perform(act, &plop, window, cx))?;
            if let Act::Keys(keys) = act {
                press_in(keys, window, cx).await?;
            }
            settle(window, cx).await?;
        }
        let picture = window.update(cx, |_, window, _| window.render_to_image())??;
        let shots = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.dev/shots");
        let file = shots.join(format!("{}.png", self.file));
        std::fs::create_dir_all(file.parent().unwrap_or(&shots))?;
        picture.save(file)?;
        window.update(cx, |_, window, cx| {
            // Files held over one window would be held over the next one too.
            window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Exited), cx);
            window.remove_window();
        })?;
        Ok(())
    }
}

/// Clicks the name of a page at the side.
fn click_page(name: &'static str, cx: &mut VisualTestContext) {
    let place = cx.debug_bounds(name).expect("every page has a name");
    // Not the second click of a double-click.
    cx.simulate_click(place.center(), gpui::Modifiers::none());
    for _ in 0..4 {
        cx.executor().advance_clock(Duration::from_millis(400));
        cx.run_until_parked();
    }
}

fn shell(cx: &mut VisualTestContext) -> Entity<Shell> {
    cx.update(|window, cx| {
        let root = window
            .root::<Root>()
            .flatten()
            .expect("a window has a root");
        let shell = root.read(cx).view().clone().downcast::<Shell>();
        shell.expect("this isn't Quick Send")
    })
}

#[gpui::test]
fn the_name_of_the_page_leads_back_to_the_list_and_then_to_its_top(cx: &mut TestAppContext) {
    for (scene, name) in [("many", "Received"), ("sent", "Sent")] {
        let size = gpui::size(USUAL.width, px(400.));
        draw(scene, size, cx, |plop, cx| {
            let in_sight = |cx: &mut VisualTestContext| {
                cx.executor().advance_clock(Duration::from_secs(1));
                cx.run_until_parked();
                plop.read_with(cx, |plop, _| plop.in_sight)
            };
            let open_last = |cx: &mut VisualTestContext| {
                press("ctrl-f escape end", cx);
                in_sight(cx);
                press("enter", cx);
                assert!(matches!(in_sight(cx), InSight::Thing(_)), "{name}");
            };
            open_last(cx);
            click_page(name, cx);
            assert_eq!(in_sight(cx), InSight::Other, "{name}: where it was");
            click_page(name, cx);
            assert_eq!(in_sight(cx), InSight::Newest, "{name}: the top");
            // The keyboard does the same, and stays at the name.
            open_last(cx);
            click_page(name, cx);
            press("enter", cx);
            assert_eq!(in_sight(cx), InSight::Newest, "{name}");
        });
    }
}

#[gpui::test]
fn the_name_of_any_page_closes_what_is_open_there(cx: &mut TestAppContext) {
    let top = |cx: &mut VisualTestContext| {
        let shell = shell(cx);
        shell.read_with(cx, |shell, _| shell.scroll.offset().y)
    };
    let scroll_down = |cx: &mut VisualTestContext| {
        let shell = shell(cx);
        shell.update(cx, |shell, cx| {
            let end = shell.scroll.max_offset().y;
            shell.scroll.set_offset(point(px(0.), -end));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(top(cx) < px(0.));
    };
    draw("tags", SMALLEST, cx, |_, cx| {
        let is_open = |cx: &mut VisualTestContext| {
            let shell = shell(cx);
            shell.update(cx, |shell, cx| shell.tags.update(cx, Tags::close))
        };
        let open = |cx: &mut VisualTestContext| {
            let shell = shell(cx);
            cx.update(|window, cx| shell.read(cx).focus.clone().focus(window, cx));
            press("tab tab tab tab tab tab tab tab enter", cx);
        };
        open(cx);
        assert!(is_open(cx));
        open(cx);
        scroll_down(cx);
        let before = top(cx);
        click_page("Tags", cx);
        assert!(!is_open(cx));
        assert!(top(cx) >= before);
        click_page("Tags", cx);
        assert_eq!(top(cx), px(0.));
    });
    draw("invite", SMALLEST, cx, |plop, cx| {
        scroll_down(cx);
        click_page("Devices", cx);
        plop.read_with(cx, |plop, _| {
            assert!(plop.snapshot.as_ref().unwrap().invite.is_none());
        });
        scroll_down(cx);
        click_page("Devices", cx);
        assert_eq!(top(cx), px(0.));
    });
    draw("settings", SMALLEST, cx, |_, cx| {
        scroll_down(cx);
        click_page("Settings", cx);
        assert_eq!(top(cx), px(0.));
        // Another page starts at its own top.
        scroll_down(cx);
        click_page("Tags", cx);
        assert_eq!(top(cx), px(0.));
    });
    draw("send-long", SMALLEST, cx, |plop, cx| {
        let before = draft(plop, Place::Page, cx);
        scroll_down(cx);
        click_page("Send", cx);
        assert_eq!(top(cx), px(0.));
        assert_eq!(draft(plop, Place::Page, cx), before);
    });
}

#[gpui::test]
fn back_is_in_sight_however_far_the_rest_is_scrolled(cx: &mut TestAppContext) {
    for text in [1., 2.25] {
        cx.update(|cx| cx.set_global(theme::Forced(LIGHT, text)));
        draw("details-photos", SMALLEST, cx, |_, cx| {
            let bar = cx.debug_bounds("bar").expect("there's a bar");
            let saved = cx.debug_bounds("saved in").unwrap();
            press("end", cx);
            assert!(cx.debug_bounds("saved in").unwrap().top() < saved.top());
            assert_eq!(cx.debug_bounds("bar"), Some(bar));
            assert!(bar.top() >= px(0.) && bar.bottom() < SMALLEST.height / 2.);
            let back = bar.origin + point(px(50.), px(40.));
            cx.simulate_click(back, gpui::Modifiers::none());
            cx.run_until_parked();
            assert!(cx.debug_bounds("details").is_none());
        });
    }
}

/// The newest thing that's on its way to a device.
fn sending(plop: &Entity<Plop>, peer: &str, cx: &mut VisualTestContext) -> Option<Transfer> {
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    plop.read_with(cx, |plop, _| {
        let mut transfers = plop.snapshot.as_ref().unwrap().transfers.iter();
        let found = transfers.find(|t| t.peer_name == peer && !t.state.is_finished());
        found.cloned()
    })
}

#[gpui::test]
fn a_transfer_is_paused_and_goes_on_with_the_same_button(cx: &mut TestAppContext) {
    draw("details-transfer", USUAL, cx, |plop, cx| {
        let stage = |cx: &mut VisualTestContext| sending(plop, "iPhone", cx).unwrap().stage;
        assert_eq!(stage(cx), Some(Stage::Moving));
        // Past "Back" and the arrows.
        press("tab tab tab tab enter", cx);
        assert_eq!(stage(cx), Some(Stage::Paused));
        press("enter", cx);
        assert_eq!(stage(cx), Some(Stage::Moving));
    });
}

#[gpui::test]
fn what_is_open_stays_open_when_it_goes_to_another_device(cx: &mut TestAppContext) {
    draw("details-waiting", USUAL, cx, |plop, cx| {
        let before = sending(plop, "Kitchen laptop", cx).unwrap();
        // Past "Back", the arrows and "Cancel".
        press("tab tab tab tab tab enter", cx);
        let asking = plop.read_with(cx, |plop, _| plop.asking.clone());
        let transfer = before.id;
        assert_eq!(asking, Some(Asking::Redirect { transfer, to: None }));
        // The first of two devices, and past "Cancel".
        press("tab space tab tab tab enter", cx);
        assert!(sending(plop, "Kitchen laptop", cx).is_none());
        let went = plop.read_with(cx, |plop, _| {
            assert_eq!(plop.asking, None);
            let (tone, words) = plop.message.clone().expect("it's told");
            assert_eq!(tone, crate::present::Tone::Good);
            assert!(words.starts_with("It goes to "), "{words}");
            plop.in_sight
        });
        let InSight::Thing(shown) = went else {
            panic!("the details are still open: {went:?}");
        };
        assert_ne!(shown, before.id);
        assert!(cx.debug_bounds("details").is_some());
    });
}

#[gpui::test]
fn nothing_moves_when_the_numbers_do(cx: &mut TestAppContext) {
    for text in [1., 2.25] {
        cx.update(|cx| cx.set_global(theme::Forced(LIGHT, text)));
        draw("details-transfer", ROOMY, cx, |plop, cx| {
            let places = |cx: &mut VisualTestContext| {
                cx.run_until_parked();
                ["pace", "transfer details"].map(|name| cx.debug_bounds(name).unwrap())
            };
            let first = places(cx);
            for (done, rate, left) in [
                (0, None, None),
                (900_000, Some(4_000), Some(80_000)),
                (99_000_000, Some(9_900_000), Some(3)),
                (915_000_000, Some(1_100_000_000), Some(700)),
            ] {
                plop.update(cx, |plop, cx| {
                    let transfers = &mut plop.snapshot.as_mut().unwrap().transfers;
                    let moving = transfers.iter_mut().find(|t| t.files.len() > 1).unwrap();
                    moving.done_bytes = done;
                    (moving.bytes_per_second, moving.seconds_left) = (rate, left);
                    cx.notify();
                });
                assert_eq!(places(cx), first, "{done} at {text}");
            }
        });
    }
}

#[gpui::test]
fn limits_and_direct_connections_are_set_in_settings(cx: &mut TestAppContext) {
    draw("limits", USUAL, cx, |plop, cx| {
        let settings = |cx: &mut VisualTestContext| {
            cx.executor().advance_clock(Duration::from_millis(200));
            cx.run_until_parked();
            plop.read_with(cx, |plop, _| {
                plop.snapshot.as_ref().unwrap().settings.clone()
            })
        };
        let before = settings(cx);
        assert_eq!(
            (before.limits.up, before.limits.down),
            (Some(5 << 20), None)
        );
        let shell = shell(cx);
        cx.update(|window, cx| shell.read(cx).focus.clone().focus(window, cx));
        // The pages at the side, then every control above.
        press(&["tab"; 15].join(" "), cx);
        press("enter down down enter", cx);
        let limited = settings(cx).limits;
        assert_eq!((limited.up, limited.down), (Some(5 << 20), Some(1 << 20)));
        press("tab space", cx);
        assert!(settings(cx).direct);
    });
}

#[gpui::test]
fn how_something_goes_is_seen_without_scrolling(cx: &mut TestAppContext) {
    for scene in ["details-moving", "details-paused", "details-stuck"] {
        for size in [SMALLEST, USUAL] {
            draw(scene, size, cx, |_, cx| {
                let standing = cx.debug_bounds("standing").expect("it isn't over");
                assert!(standing.bottom() <= size.height, "{scene}: {standing:?}");
            });
        }
    }
}
