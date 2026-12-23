//! Draws every scene of the demo in windows that exist only in memory, or into picture files.

use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use futures::channel::mpsc::unbounded;
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Entity, Pixels, QuitMode, Size,
    TestAppContext, VisualTestContext, WindowOptions, px,
};
use gpui_component::Root;
use plop_os::window::ContrastTheme;

use super::{Assets, Shell};
use crate::app::Plop;
use crate::palette::{DARK, LIGHT, Palette};
use crate::profile::Profile;
use crate::{demo, theme};

const SMALLEST: Size<Pixels> = Size {
    width: px(640.),
    height: px(480.),
};

const USUAL: Size<Pixels> = Size {
    width: px(900.),
    height: px(660.),
};

const PAGES: [&str; 25] = [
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
];

const QUESTIONS: [&str; 6] = [
    "remove",
    "long-names",
    "rename",
    "password",
    "quit",
    "install",
];

fn start(cx: &mut App) -> Entity<Plop> {
    let mut profile = Profile::find().unwrap();
    profile.settings = std::env::temp_dir().join("plop-test-no-settings");
    let (_, asks) = unbounded();
    let plop = Plop::start(Rc::new(profile), asks, cx);
    plop.update(cx, |plop, _| plop.is_demo = true);
    plop
}

/// Shows a scene and runs `check` on it.
fn draw(
    scene: &str,
    window_size: Size<Pixels>,
    cx: &mut TestAppContext,
    check: impl FnOnce(&mut VisualTestContext),
) {
    let plop = cx.update(|cx| {
        gpui_component::init(cx);
        theme::refresh(cx);
        start(cx)
    });
    let window = cx.open_window(window_size, |window, cx| {
        let shell = cx.new(|cx| Shell::new(plop.clone(), window, cx));
        Root::new(shell, window, cx)
    });
    let known = plop.update(cx, |plop, cx| demo::show(scene, plop, cx));
    assert!(known, "{scene}");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    check(&mut cx);
}

#[gpui::test]
fn every_scene_can_be_drawn(cx: &mut TestAppContext) {
    for scene in PAGES {
        for window_size in [SMALLEST, USUAL] {
            draw(scene, window_size, cx, |_| {});
        }
    }
}

#[gpui::test]
fn a_question_never_hides_its_buttons(cx: &mut TestAppContext) {
    for scene in QUESTIONS {
        draw(scene, SMALLEST, cx, |cx| {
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

/// Writes every scene in every theme to `.dev/shots`. Its windows are never shown:
/// cargo test -p plop-app pictures -- --ignored
#[test]
#[ignore = "makes pictures to look at"]
fn pictures() {
    gpui::Application::with_platform(gpui_platform::current_platform(false))
        .with_assets(Assets)
        .with_quit_mode(QuitMode::Explicit)
        .run(|cx| {
            gpui_component::init(cx);
            theme::load_font(cx);
            cx.spawn(async |cx| {
                let night = theme::in_contrast(ContrastTheme {
                    window: 0x000000,
                    text: 0xFFFFFF,
                    link: 0x8080FF,
                    highlight: 0xD6B4FD,
                    on_highlight: 0x2B2B2B,
                });
                for (name, palette) in [("light", LIGHT), ("dark", DARK), ("contrast", night)] {
                    for scene in PAGES.into_iter().chain(QUESTIONS) {
                        take(scene, name, palette, cx).await.unwrap();
                    }
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}

async fn take(
    scene: &str,
    name: &str,
    palette: Palette,
    cx: &mut AsyncApp,
) -> Result<(), Box<dyn std::error::Error>> {
    let window = cx.update(|cx| {
        cx.set_global(theme::Forced(palette));
        theme::refresh(cx);
        let plop = start(cx);
        let options = WindowOptions {
            focus: false,
            show: false,
            ..Default::default()
        };
        let window = cx.open_window(options, |window, cx| {
            let shell = cx.new(|cx| Shell::new(plop.clone(), window, cx));
            cx.new(|cx| Root::new(shell, window, cx))
        })?;
        plop.update(cx, |plop, cx| demo::show(scene, plop, cx));
        gpui::Result::<AnyWindowHandle>::Ok(window.into())
    })?;
    let (number, scale) = window.update(cx, |_, window, _| {
        (crate::app::handle(window), window.scale_factor())
    })?;
    let pixels = |length: Pixels| (f32::from(length) * scale) as i32;
    // GPUI only notices the new size outside its own updates.
    plop_os::window::resize_quietly(number, pixels(USUAL.width), pixels(USUAL.height));
    // Pictures load and movements end between the frames.
    for _ in 0..8 {
        cx.background_executor()
            .timer(Duration::from_millis(60))
            .await;
        window.update(cx, |_, window, cx| window.draw(cx).clear(cx))?;
    }
    let picture = window.update(cx, |_, window, _| window.render_to_image())??;
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.dev/shots");
    std::fs::create_dir_all(&folder)?;
    picture.save(folder.join(format!("{name}-{scene}.png")))?;
    window.update(cx, |_, window, _| window.remove_window())?;
    Ok(())
}
