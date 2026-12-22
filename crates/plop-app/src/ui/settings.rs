//! Settings.

use gpui::prelude::FluentBuilder as _;
use gpui::{AnyElement, App, Entity, IntoElement, ParentElement as _, Styled as _, div, px};
use gpui_component::radio::RadioGroup;
use gpui_component::switch::Switch;
use gpui_component::{FocusableExt as _, h_flex, v_flex};
use plop_core::Account;
use plop_os::startup::Startup;

use super::scroll::reach;
use super::widgets::{
    self, choice, main_button, plain_button, ringed, row, soft, status_line, strong, title,
};
use crate::app::{Asking, Plop};
use crate::preferences::OnClose;
use crate::present::Tone;
use crate::text::plain;
use crate::theme::{Colors as _, color};
use crate::updates::Update;

pub fn page(plop: &Entity<Plop>, cx: &App) -> AnyElement {
    widgets::page(
        "settings",
        v_flex()
            .child(title("Settings", None).pb(px(20.)))
            .children(
                [
                    ("receive_folder", receive_folder(plop, cx)),
                    ("startup", startup(plop, cx)),
                    ("closing", closing(plop, cx)),
                    ("notifications", notifications(plop, cx)),
                    ("account", account(plop, cx)),
                    ("version", version(plop, cx)),
                ]
                .map(|(id, content)| reach(id, row(cx).child(content))),
            ),
    )
    .into_any_element()
}

/// A name and what it means, with a control at the right.
fn setting(
    name: &'static str,
    meaning: impl Into<gpui::SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> gpui::Div {
    h_flex()
        .gap(px(16.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(strong(name))
                .child(soft(meaning, cx).line_height(px(20.))),
        )
        .child(div().flex_none().child(control))
}

pub fn receive_folder(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let snapshot = plop.read(cx).snapshot.as_ref();
    let folder = snapshot.map_or(String::new(), |s| {
        s.settings.receive_folder.display().to_string()
    });
    let button = plain_button("choose-folder", "Change", cx)
        .accessibility_label("Change where files are saved")
        .on_click({
            let plop = plop.clone();
            move |_, _, cx| plop.update(cx, Plop::choose_receive_folder)
        });
    setting("Files are saved in", folder, button, cx)
}

pub fn startup(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let state = plop.read(cx).startup;
    let plop = plop.clone();
    let control = Switch::new("startup")
        .focus_ring(false)
        .checked(state == Startup::On)
        .color(color(cx.colors().accent))
        .accessibility_label("Start Plop with Windows")
        .on_change(move |on, _, cx| plop.update(cx, |plop, cx| plop.set_startup(*on, cx)));
    let meaning = match state {
        Startup::On | Startup::Off => "Plop starts quietly, so nothing you send has to wait.",
        Startup::TurnedOffInWindows => {
            "This was turned off in Windows' own settings. Turn it on here to use it again."
        }
    };
    setting(
        "Start with Windows",
        meaning,
        ringed("startup", 10., control),
        cx,
    )
}

fn closing(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let on_close = plop.read(cx).preferences.on_close;
    let plop = plop.clone();
    v_flex()
        .gap(px(12.))
        .child(strong("When you close the window"))
        .child(
            RadioGroup::vertical("on-close")
                .child(choice(
                    "keep",
                    "Keep receiving, with an icon beside the clock",
                ))
                .child(choice("quit", "Quit Plop"))
                .selected_index(Some(usize::from(on_close == OnClose::Quit)))
                .on_change(move |chosen, _, cx| {
                    let on_close = match chosen {
                        0 => OnClose::KeepRunning,
                        _ => OnClose::Quit,
                    };
                    plop.update(cx, |plop, cx| plop.change(cx, |p| p.on_close = on_close));
                }),
        )
}

fn notifications(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let this = plop.read(cx);
    let on = this.preferences.notifications;
    let blocked = on && !this.is_demo && this.profile.sender.is_turned_off_in_windows();
    let plop = plop.clone();
    let control = Switch::new("notifications")
        .focus_ring(false)
        .checked(on)
        .color(color(cx.colors().accent))
        .accessibility_label("Show notifications")
        .on_change(move |on, _, cx| {
            plop.update(cx, |plop, cx| plop.change(cx, |p| p.notifications = *on));
        });
    v_flex()
        .gap(px(12.))
        .child(setting(
            "Notifications",
            "Tells you when something arrives or a device wants to join.",
            ringed("notifications", 10., control),
            cx,
        ))
        .when(blocked, |s| {
            s.child(status_line(
                Tone::Warning,
                "Windows is set not to show them. Turn them on for Plop in Windows' notification settings.".into(),
                cx,
            ))
        })
}

fn account(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let Some(Account::Ready(signed_in)) = plop.read(cx).snapshot.as_ref().map(|s| &s.account)
    else {
        return div();
    };
    let ask = |question: fn() -> Asking| {
        let plop = plop.clone();
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            plop.update(cx, |plop, cx| plop.ask(Some(question()), cx));
        }
    };
    let server = signed_in.server.trim_end_matches('/');
    let server = server.strip_prefix("https://").unwrap_or(server);
    v_flex()
        .gap(px(14.))
        .child(v_flex().gap(px(3.)).child(strong("Account")).child(soft(
            format!(
                "Signed in to {} as {}",
                plain(server),
                plain(&signed_in.username)
            ),
            cx,
        )))
        .child(
            h_flex()
                .flex_wrap()
                .gap(px(10.))
                .child(
                    plain_button("password", "Change password", cx)
                        .on_click(ask(|| Asking::ChangePassword)),
                )
                .child(plain_button("sign-out", "Sign out", cx).on_click(ask(|| Asking::SignOut))),
        )
}

fn version(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let update = &plop.read(cx).update;
    let act = |action: fn(&mut Plop, &mut gpui::Context<Plop>)| {
        let plop = plop.clone();
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| plop.update(cx, action)
    };
    let button = match update {
        Update::Ready(_) => {
            Some(main_button("install", "Install now").on_click(act(Plop::ask_to_install)))
        }
        Update::NotInstalled | Update::Checking => None,
        _ => Some(plain_button("check", "Check now", cx).on_click(act(Plop::check_for_update))),
    };
    h_flex()
        .gap(px(16.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(strong(concat!("Version ", env!("CARGO_PKG_VERSION"))))
                .child(soft(update.words(), cx).line_height(px(20.))),
        )
        .children(button)
}
