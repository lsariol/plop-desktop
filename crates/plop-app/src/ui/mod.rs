//! Plop's window: one view that shows the first-run steps or the main pages.

mod ask;
mod compare;
mod devices;
mod received;
mod scroll;
mod settings;
#[cfg(all(test, debug_assertions))]
mod tests;
mod welcome;
mod widgets;

use std::borrow::Cow;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, AssetSource, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};
use gpui_component::{WindowExt as _, h_flex, v_flex};

use crate::app::{Page, Plop, window_number};
use crate::present::{self, Stage};
use crate::theme::{self, Colors as _, color};
use crate::{palette, text};
use ask::Ask;
use received::Received;
use welcome::Welcome;
use widgets::{banner, big, icon, logo, plain_button, status_line};

/// Plop's own logo, and the toolkit's icons.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let own = path
            .strip_prefix("logo/")
            .and_then(|size| size.parse().ok());
        match own {
            // GPUI only shrinks pictures well by half, so the size has to be the drawing's own.
            Some(size) => {
                let sized = format!(r#"width="{size}" height="{size}" viewBox="#);
                let svg = palette::icon(size).replacen("viewBox=", &sized, 1);
                Ok(Some(Cow::Owned(svg.into_bytes())))
            }
            None => gpui_kit_assets::AllAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        gpui_kit_assets::AllAssets.list(path)
    }
}

pub struct Shell {
    plop: Entity<Plop>,
    welcome: Entity<Welcome>,
    received: Entity<Received>,
    asks: bool,
    was_signed_in: bool,
    /// Without a focus somewhere in the window, the Tab key does nothing.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Shell {
    pub fn new(plop: Entity<Plop>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.on_window_should_close(cx, {
            let plop = plop.clone();
            move |window, cx| plop.update(cx, |plop, cx| plop.may_close(window, cx))
        });
        look_like_plop(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let subscriptions = vec![
            cx.on_focus_lost(window, |this, window, cx| this.focus.focus(window, cx)),
            cx.observe_in(&plop, window, |this, _, window, cx| {
                this.follow_question(window, cx);
                this.follow_account(window, cx);
                cx.notify();
            }),
            cx.observe_window_appearance(window, |_, window, cx| look_like_plop(window, cx)),
            // Coming back to Plop is when a change in Windows' settings has to show.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    look_like_plop(window, cx);
                    this.plop.update(cx, Plop::look_at_startup);
                }
            }),
        ];
        let mut shell = Self {
            welcome: cx.new(|cx| Welcome::new(plop.clone(), window, cx)),
            received: cx.new(|_| Received::new(plop.clone())),
            plop,
            asks: false,
            was_signed_in: false,
            focus,
            _subscriptions: subscriptions,
        };
        shell.follow_question(window, cx);
        shell
    }

    /// Opens a dialog when Plop asks something, and closes it when the question is gone.
    fn follow_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let asks = self.plop.read(cx).asking.is_some();
        if asks == self.asks {
            return;
        }
        self.asks = asks;
        if asks {
            let plop = self.plop.clone();
            cx.defer_in(window, move |_, window, cx| Ask::open(plop, window, cx));
        } else {
            cx.defer_in(window, |_, window, cx| window.close_all_dialogs(cx));
        }
    }

    /// After signing out, the form starts anew, with the server used until now.
    fn follow_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stage = self.plop.read(cx).stage();
        if stage == Stage::SignedOut && self.was_signed_in {
            let plop = self.plop.clone();
            self.welcome = cx.new(|cx| Welcome::new(plop, window, cx));
        }
        self.was_signed_in = stage == Stage::Main;
    }

    fn main(&self, cx: &mut Context<Self>) -> AnyElement {
        let page = self.plop.read(cx).page;
        let content = match page {
            Page::Received => self.received.clone().into_any_element(),
            Page::Devices => devices::page(&self.plop, cx),
            Page::Settings => settings::page(&self.plop, cx),
        };
        let message = self.plop.read(cx).message.clone();
        h_flex()
            .size_full()
            .items_stretch()
            .child(self.side(page, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .children(message.map(|(tone, words)| {
                        div().px(px(28.)).pt(px(20.)).child(banner(tone, words, cx))
                    }))
                    .child(div().flex_1().min_h_0().child(content)),
            )
            .into_any_element()
    }

    fn side(&self, page: Page, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = cx.colors();
        let snapshot = self.plop.read(cx).snapshot.as_ref();
        let waiting = snapshot.map_or(0, |s| s.devices.iter().filter(|d| d.waiting).count());
        let connection = snapshot.map(|s| present::connection(&s.connection));
        let item = |to: Page, name: &'static str, picture: &'static str, badge: usize| {
            let is_open = to == page;
            let label = match badge {
                0 => name.to_owned(),
                _ => format!(
                    "{name}, {} waiting",
                    text::count(badge, "device", "devices")
                ),
            };
            h_flex()
                .id(name)
                .role(gpui::Role::Tab)
                .aria_label(label)
                .aria_selected(is_open)
                .tab_index(0)
                .h(px(42.))
                .px(px(12.))
                .gap(px(12.))
                .rounded(px(12.))
                .border_2()
                .border_color(gpui::transparent_black())
                .cursor_pointer()
                .text_color(color(p.on_ground))
                .focus_visible(|s| s.border_color(color(p.link)))
                .hover(|s| s.bg(theme::faint(p.link, 0.10)))
                .when(is_open, |s| {
                    s.bg(color(p.bg)).font_weight(gpui::FontWeight::BOLD)
                })
                .child(icon(picture, if is_open { p.link } else { p.soft }, 20.))
                .child(div().flex_1().child(name))
                .when(badge > 0, |s| {
                    s.child(
                        div()
                            .px(px(8.))
                            .rounded_full()
                            .bg(color(p.drop))
                            .text_color(color(p.ink))
                            .text_sm()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(badge.to_string()),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.plop.update(cx, |plop, cx| plop.go_to(to, cx));
                }))
        };
        let items = v_flex()
            .id("pages")
            .role(gpui::Role::TabList)
            .gap(px(4.))
            .child(item(Page::Received, "Received", "inbox", 0))
            .child(item(
                Page::Devices,
                "Devices",
                "monitor-smartphone",
                waiting,
            ))
            .child(item(Page::Settings, "Settings", "settings-2", 0));
        v_flex()
            .w(px(208.))
            .flex_none()
            .p(px(14.))
            .gap(px(18.))
            .bg(color(p.ground))
            .child(
                h_flex()
                    .px(px(6.))
                    .pt(px(6.))
                    .gap(px(10.))
                    .child(logo(34))
                    .child(big("Plop", 21.).text_color(color(p.on_ground))),
            )
            .child(items)
            .child(div().flex_1())
            .children(connection.map(|(tone, words, offer)| {
                v_flex()
                    .px(px(8.))
                    .gap(px(10.))
                    .child(status_line(tone, words.to_owned(), cx))
                    .children(offer.map(|offer| {
                        plain_button("connect", offer, cx).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.plop.update(cx, Plop::reconnect);
                            },
                        ))
                    }))
            }))
    }

    fn broken(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.colors();
        let why = self.plop.read(cx).broken.clone().unwrap_or_default();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(18.))
            .child(icon("circle-alert", p.bad, 40.))
            .child(big("Plop couldn't start", 24.))
            .child(
                div()
                    .max_w(px(460.))
                    .text_center()
                    .text_color(color(p.soft))
                    .child(why),
            )
            .child(
                h_flex()
                    .gap(px(10.))
                    .child(
                        widgets::main_button("again", "Try again").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.plop.update(cx, Plop::start_engine);
                            },
                        )),
                    )
                    .child(plain_button("quit", "Quit Plop", cx).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.plop.update(cx, Plop::quit);
                        },
                    ))),
            )
            .into_any_element()
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.colors();
        let content = match self.plop.read(cx).stage() {
            Stage::Broken => self.broken(cx),
            Stage::Starting => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(logo(120))
                .into_any_element(),
            Stage::SignedOut | Stage::Waiting | Stage::Done => {
                self.welcome.clone().into_any_element()
            }
            Stage::Main => self.main(cx),
        };
        div()
            .track_focus(&self.focus)
            .size_full()
            .bg(color(p.bg))
            .text_color(color(p.text))
            .text_size(px(15.))
            .child(content)
    }
}

/// The dark title bar and, with a contrast theme, Windows' colors. GPUI sets the title bar after
/// telling about a change, so this waits for it.
fn look_like_plop(window: &mut Window, cx: &mut gpui::App) {
    if theme::refresh(cx) {
        window.refresh();
    }
    let number = window_number(window);
    let bar = cx.colors().ground;
    let is_plops = bar == palette::PALETTE.ground;
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(1))
            .await;
        if is_plops {
            plop_os::window::darken_title_bar(number, bar);
        }
    })
    .detach();
}
