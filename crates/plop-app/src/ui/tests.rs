//! Draws every scene of the demo in windows that exist only in memory.

use std::rc::Rc;

use futures::channel::mpsc::unbounded;
use gpui::{AppContext as _, Pixels, Size, TestAppContext, VisualTestContext, px, size};
use gpui_component::Root;

use super::Shell;
use crate::app::Plop;
use crate::profile::Profile;
use crate::{demo, theme};

const SMALLEST: Size<Pixels> = Size {
    width: px(640.),
    height: px(480.),
};

/// Shows a scene and runs `check` on it.
fn draw(
    scene: &str,
    window_size: Size<Pixels>,
    cx: &mut TestAppContext,
    check: impl FnOnce(&mut VisualTestContext),
) {
    let mut profile = Profile::find().unwrap();
    profile.settings = std::env::temp_dir().join("plop-test-no-settings");
    let (_, asks) = unbounded();
    let plop = cx.update(|cx| {
        gpui_component::init(cx);
        theme::refresh(cx);
        let plop = Plop::start(Rc::new(profile), asks, cx);
        plop.update(cx, |plop, _| plop.is_demo = true);
        plop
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
    for scene in [
        "welcome",
        "expired",
        "removed",
        "waiting",
        "comparing",
        "confirmed",
        "done",
        "empty",
        "received",
        "receiving",
        "trouble",
        "offline",
        "too-old",
        "replaced",
        "devices",
        "joining",
        "compare",
        "settings",
        "update",
        "broken",
        "long-text",
    ] {
        for window_size in [SMALLEST, size(px(900.), px(660.))] {
            draw(scene, window_size, cx, |_| {});
        }
    }
}

#[gpui::test]
fn a_question_never_hides_its_buttons(cx: &mut TestAppContext) {
    for scene in [
        "remove",
        "long-names",
        "rename",
        "password",
        "quit",
        "install",
    ] {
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
