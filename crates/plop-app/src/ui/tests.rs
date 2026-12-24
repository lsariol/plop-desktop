//! Draws every scene of the demo in windows that exist only in memory, or into picture files.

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
use plop_core::{Command, Id, Reply};
use plop_os::window::ContrastTheme;

use super::{Assets, QuickSend, Shell};
use crate::app::Plop;
use crate::app::tests::Taking;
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

const PAGES: [&str; 48] = [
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
    "send",
    "send-full",
    "send-many",
    "send-choose",
    "send-asleep",
    "send-offline",
    "send-not-kept",
    "send-large",
    "send-gone",
    "send-alone",
    "send-long",
    "sent",
    "sent-list",
    "sent-over",
    "sent-long",
    "sent-long-list",
    "sent-empty",
];

/// In Quick Send's window.
const QUICK: [&str; 9] = [
    "quick",
    "quick-full",
    "quick-many",
    "quick-choose",
    "quick-asleep",
    "quick-not-kept",
    "quick-gone",
    "quick-alone",
    "quick-long",
];

const QUESTIONS: [&str; 11] = [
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
fn a_question_never_hides_its_buttons(cx: &mut TestAppContext) {
    for scene in QUESTIONS {
        draw(scene, SMALLEST, cx, |_, cx| {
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
        });
    }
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
                    for (scene, size, act, file) in LIBRARY {
                        let shot = Shot {
                            scene,
                            act,
                            size: gpui::size(px(size.0), px(size.1)),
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
    /// Presses keys one after the other.
    Keys(&'static str),
}

/// A scene, the window's size, what's done in it and the picture's name.
type InLibrary = (&'static str, (f32, f32), Option<Act>, &'static str);

const LIBRARY: [InLibrary; 14] = [
    ("received", (900., 1000.), None, "received-tiles"),
    (
        "received",
        (900., 1000.),
        Some(Act::Keys("end")),
        "received-tiles-end",
    ),
    ("received", (640., 900.), None, "received-tiles-narrow"),
    ("received", (1500., 950.), None, "received-tiles-wide"),
    ("received-list", (900., 1000.), None, "received-list"),
    ("received-list", (640., 700.), None, "received-list-narrow"),
    ("receiving", (900., 660.), None, "received-under-way"),
    ("sent", (900., 1000.), None, "sent-tiles"),
    ("sent-list", (900., 800.), None, "sent-list"),
    ("sent-over", (900., 660.), None, "sent-went-wrong"),
    (
        "received",
        (900., 660.),
        Some(Act::Keys("right shift-right shift-down")),
        "received-selected",
    ),
    (
        "received-list",
        (900., 660.),
        Some(Act::Keys("down shift-down shift-down")),
        "received-list-selected",
    ),
    (
        "received",
        (900., 660.),
        Some(Act::Keys("right menu")),
        "received-menu",
    ),
    (
        "received",
        (900., 660.),
        Some(Act::Keys("right enter")),
        "received-details",
    ),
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
        Act::Keys(keys) => {
            // From the search, Escape leads to the library.
            for key in ["ctrl-f", "escape"].into_iter().chain(keys.split(' ')) {
                window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
                window.draw(cx).clear(cx);
            }
        }
    }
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
            cx.set_global(theme::Forced(palette));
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
