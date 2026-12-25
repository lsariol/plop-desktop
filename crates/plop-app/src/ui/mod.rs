//! Plop's window: one view that shows the first-run steps or the main pages.

mod ask;
mod compare;
mod composer;
mod details;
mod devices;
mod invite;
mod items;
mod quick;
mod scroll;
mod settings;
mod shelf;
mod tagging;
mod tags;
#[cfg(all(test, debug_assertions))]
mod tests;
mod tile;
mod welcome;
mod widgets;

use std::borrow::Cow;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, AssetSource, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Point, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};
use gpui_component::{WindowExt as _, h_flex, v_flex};
use plop_core::{Command, Direction};

use crate::app::{Page, Plop, window_number};
use crate::dates;
use crate::drafts::Place;
use crate::present::{self, Stage, Tone};

use crate::theme::{self, Colors as _, color, em};
use crate::thumbnails::Thumbnails;
use ask::Ask;
use composer::{Composer, drop_area};
use items::{Find, Items};
pub use quick::QuickSend;
use scroll::scroll;
#[cfg(test)]
pub use tags::COLORS as TAG_COLORS;
use tags::Tags;
use welcome::Welcome;
use widgets::{FirstClick, banner, big, icon, logo, main_button, plain_button, soft, status_line};

/// Plop's own logo, and the toolkit's icons.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let (drawing, size) = if let Some(size) = path.strip_prefix("logo/dark/") {
            (include_str!("../../assets/icon/plop-inverted.svg"), size)
        } else if let Some(size) = path.strip_prefix("logo/light/") {
            (include_str!("../../assets/icon/plop.svg"), size)
        } else {
            return gpui_kit_assets::AllAssets.load(path);
        };
        // GPUI only shrinks pictures well by half, so the size has to be the drawing's own.
        let sized = format!(r#"width="{size}" height="{size}""#);
        let svg = drawing.replacen(r#"width="512" height="512""#, &sized, 1);
        Ok(Some(Cow::Owned(svg.into_bytes())))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        gpui_kit_assets::AllAssets.list(path)
    }
}

/// The keys Plop adds to those of the toolkit.
pub fn bind_keys(cx: &mut gpui::App) {
    ask::bind_keys(cx);
    composer::bind_keys(cx);
    items::bind_keys(cx);
    quick::bind_keys(cx);
}

/// Words that show for less only flicker.
const SHORT_WAIT: Duration = Duration::from_millis(400);

pub struct Shell {
    plop: Entity<Plop>,
    welcome: Entity<Welcome>,
    received: Entity<Items>,
    sent: Entity<Items>,
    composer: Entity<Composer>,
    tags: Entity<Tags>,
    thumbnails: Entity<Thumbnails>,
    asks: bool,
    page: Page,
    /// Of the page that's open, unless it's Received or Sent, which keep their place.
    scroll: ScrollHandle,
    first_click: FirstClick,
    was_signed_in: bool,
    /// The window is open long enough to say what it's waiting for. Usually it never waits.
    has_waited: bool,
    /// Without a focus somewhere in the window, the Tab key does nothing.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Shell {
    pub fn new(plop: Entity<Plop>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.on_window_should_close(cx, {
            let plop = plop.clone();
            move |window, cx| {
                if plop.update(cx, |plop, cx| plop.may_close(window, cx)) {
                    window.remove_window();
                }
                // When Windows closes it, GPUI keeps the window and its graphics card for good.
                false
            }
        });
        look_like_plop(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let subscriptions = vec![
            cx.on_focus_lost(window, |this, window, cx| this.focus.focus(window, cx)),
            cx.observe_in(&plop, window, |this, _, window, cx| {
                this.follow_question(window, cx);
                this.follow_account(window, cx);
                let page = this.plop.read(cx).page;
                if std::mem::replace(&mut this.page, page) != page {
                    this.first_click.wait();
                    this.scroll.set_offset(Point::default());
                }
                cx.notify();
            }),
            cx.observe_window_appearance(window, |_, window, cx| look_like_plop(window, cx)),
            // Coming back to Plop is when a change in Windows' settings has to show.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    look_like_plop(window, cx);
                    this.plop.update(cx, |plop, cx| {
                        plop.look_at_startup(cx);
                        plop.look_at_files(Place::Page, cx);
                    });
                    this.thumbnails.update(cx, Thumbnails::look_again);
                }
            }),
        ];
        let thumbnails = Thumbnails::new(cx);
        let scroll = ScrollHandle::new();
        let page = |direction, window: &mut Window, cx: &mut Context<Self>| {
            let (plop, thumbnails) = (plop.clone(), thumbnails.clone());
            cx.new(|cx| Items::new(plop, thumbnails, direction, window, cx))
        };
        let mut shell = Self {
            welcome: cx.new(|cx| Welcome::new(plop.clone(), window, cx)),
            received: page(Direction::Incoming, window, cx),
            sent: page(Direction::Outgoing, window, cx),
            composer: cx
                .new(|cx| Composer::new(plop.clone(), Place::Page, scroll.clone(), window, cx)),
            tags: cx.new(|cx| Tags::new(plop.clone(), scroll.clone(), cx)),
            thumbnails,
            plop,
            asks: false,
            page: Page::default(),
            scroll,
            first_click: FirstClick::default(),
            was_signed_in: false,
            has_waited: false,
            focus,
            _subscriptions: subscriptions,
        };
        shell.follow_question(window, cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHORT_WAIT).await;
            let _ = this.update(cx, |this, cx| {
                this.has_waited = true;
                cx.notify();
            });
        })
        .detach();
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
            self.first_click.wait();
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

    fn main(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let page = self.plop.read(cx).page;
        let content = match page {
            Page::Received => self.received.clone().into_any_element(),
            Page::Send => self.composer.clone().into_any_element(),
            Page::Sent => self.sent.clone().into_any_element(),
            Page::Tags => self.tags.clone().into_any_element(),
            Page::Devices => devices::page(&self.plop, &self.scroll, cx),
            Page::Settings => settings::page(&self.plop, &self.scroll, cx),
        };
        let plop = self.plop.read(cx);
        let problem = plop
            .snapshot
            .as_ref()
            .and_then(|s| s.database_problem.as_deref())
            .map(|why| (Tone::Bad, present::database_words(why)));
        let banners = problem.into_iter().chain(plop.message.clone());
        let add = {
            let plop = self.plop.clone();
            move |files, _: &mut Window, cx: &mut gpui::App| {
                plop.update(cx, |plop, cx| {
                    plop.go_to(Page::Send, cx);
                    plop.add_files(Place::Page, files, cx);
                });
            }
        };
        let content = h_flex()
            .size_full()
            .items_stretch()
            .child(self.side(page, window, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .children(banners.map(|(tone, words)| {
                        div().px(px(32.)).pt(px(24.)).child(banner(tone, words, cx))
                    }))
                    .child(div().flex_1().min_h_0().child(content)),
            );
        drop_area("window", content, add, cx).into_any_element()
    }

    /// Closes what's open on the page. If nothing is, goes to the top of it. What was written
    /// stays, and the keyboard is still at the page's name for the next time.
    fn lead_back(&mut self, cx: &mut Context<Self>) {
        let page = self.plop.read(cx).page;
        let has_closed = match page {
            Page::Received => self.received.update(cx, Items::close),
            Page::Sent => self.sent.update(cx, Items::close),
            Page::Tags => self.tags.update(cx, Tags::close),
            Page::Devices => self.plop.update(cx, |plop, cx| {
                let shows_code = plop.snapshot.as_ref().is_some_and(|s| s.invite.is_some());
                if shows_code {
                    plop.run_and_tell(Command::CancelInvite, cx);
                }
                shows_code
            }),
            Page::Send | Page::Settings => false,
        };
        if has_closed {
            // The second click of a double-click would lose the place in the list.
            self.first_click.wait();
            return;
        }
        match page {
            Page::Received => self.received.update(cx, Items::go_to_top),
            Page::Sent => self.sent.update(cx, Items::go_to_top),
            _ => self.scroll.set_offset(Point::default()),
        }
        cx.notify();
    }

    fn side(
        &self,
        page: Page,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = cx.colors();
        // Large text may not take the page's room.
        let most = window.viewport_size().width * 0.36;
        let width = px(216. * cx.text_scale());
        let has_symbols = width * 0.9 < most;
        let width = width.min(most);
        let snapshot = self.plop.read(cx).snapshot.as_ref();
        let waiting = snapshot.map_or(0, |s| s.devices.iter().filter(|d| d.waiting).count());
        let connection = snapshot.map(|s| present::connection(&s.connection));
        let item = |to: Page, name: &'static str, picture: &'static str, badge: usize| {
            let is_open = to == page;
            let waits = match badge {
                0 => None,
                1 => Some("1 wants to join".to_owned()),
                _ => Some(format!("{badge} want to join")),
            };
            let label = match &waits {
                Some(waits) => format!("{name}, {waits}"),
                None => name.to_owned(),
            };
            let (words, detail) = if is_open {
                (p.on_selected, p.on_selected)
            } else {
                (p.text, p.muted)
            };
            div()
                .id(name)
                .debug_selector(|| name.into())
                .role(gpui::Role::Tab)
                .aria_label(label)
                .aria_selected(is_open)
                .tab_index(0)
                .cursor_pointer()
                .p(px(2.))
                .border_2()
                .border_color(gpui::transparent_black())
                .rounded(px(16.))
                .focus_visible(|s| s.border_color(color(p.accent)))
                .child(
                    h_flex()
                        .min_h(em(42.))
                        .px(px(12.))
                        .py(px(8.))
                        .gap(px(12.))
                        .rounded(px(12.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(color(words))
                        .map(|s| {
                            if is_open {
                                s.bg(color(p.selected))
                            } else {
                                s.hover(|s| s.bg(color(p.background)))
                            }
                        })
                        .when(has_symbols, |s| s.child(icon(picture, detail, 20.)))
                        .child(v_flex().child(name).children(waits.map(|w| {
                            soft(w, cx)
                                .font_weight(gpui::FontWeight::NORMAL)
                                .text_color(color(detail))
                        }))),
                )
                .on_click(cx.listener(move |this, _, _, cx| match is_open {
                    true => this.lead_back(cx),
                    false => this.plop.update(cx, |plop, cx| plop.go_to(to, cx)),
                }))
        };
        let items = v_flex()
            .id("pages")
            .role(gpui::Role::TabList)
            .gap(px(2.))
            .child(item(Page::Received, "Received", "inbox", 0))
            .child(item(Page::Send, "Send", "send", 0))
            .child(item(Page::Sent, "Sent", "check-check", 0))
            .child(item(Page::Tags, "Tags", "tag", 0))
            .child(item(
                Page::Devices,
                "Devices",
                "monitor-smartphone",
                waiting,
            ))
            .child(item(Page::Settings, "Settings", "settings-2", 0));
        let content = v_flex()
            .p(px(12.))
            .gap(px(18.))
            .child(
                h_flex()
                    .px(px(8.))
                    .pt(px(8.))
                    .gap(px(12.))
                    .child(logo(36, cx))
                    .child(big("plop", 23.)),
            )
            .child(items)
            .child(div().flex_1())
            .children(connection.map(|(tone, words, offer)| {
                v_flex()
                    .p(px(8.))
                    .gap(px(10.))
                    .child(status_line(tone, words.to_owned(), cx))
                    .children(offer.map(|offer| {
                        plain_button("connect", offer, cx).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.plop.update(cx, Plop::reconnect);
                            },
                        ))
                    }))
            }));
        div()
            .w(width)
            .h_full()
            .flex_none()
            .bg(color(p.surface))
            .border_r_1()
            .border_color(color(p.border))
            .child(scroll("side", content))
    }

    fn broken(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.colors();
        let plop = self.plop.read(cx);
        let why = plop.broken.clone().unwrap_or_default();
        let is_trying = plop.is_starting;
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(18.))
            .child(icon("circle-alert", p.error, 40.))
            .child(big("Plop couldn't start", 24.))
            .child(
                div()
                    .max_w(em(460.))
                    .text_center()
                    .text_color(color(p.muted))
                    .child(why),
            )
            .child(
                h_flex()
                    .gap(px(10.))
                    .child(
                        main_button("again", "Try again")
                            .loading(is_trying)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.plop.update(cx, Plop::start_engine);
                            })),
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.colors();
        let content = match self.plop.read(cx).stage() {
            Stage::Broken => self.broken(cx),
            Stage::Starting => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(18.))
                .child(logo(120, cx))
                .children(self.has_waited.then(|| {
                    div()
                        .debug_selector(|| "getting-ready".into())
                        .text_color(color(p.muted))
                        .child("Plop is getting ready…")
                }))
                .into_any_element(),
            Stage::SignedOut | Stage::Waiting | Stage::Done => {
                self.welcome.clone().into_any_element()
            }
            Stage::Main => self.main(window, cx),
        };
        self.first_click
            .guard(div())
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Find, window, cx| {
                let library = match this.plop.read(cx).page {
                    Page::Received => &this.received,
                    Page::Sent => &this.sent,
                    _ => return cx.propagate(),
                };
                library.update(cx, |items, cx| items.find(window, cx));
            }))
            .size_full()
            .bg(color(p.background))
            .text_color(color(p.text))
            .text_size(em(15.))
            .child(content)
    }
}

/// Follows Windows' theme, the title bar too. A contrast theme keeps its own title bar.
fn look_like_plop(window: &mut Window, cx: &mut gpui::App) {
    if theme::refresh(cx) | dates::refresh() {
        window.refresh();
    }
    let has_contrast = plop_os::window::contrast_theme().is_some();
    let bar = (!has_contrast).then(|| cx.colors().surface);
    plop_os::window::color_title_bar(window_number(window), bar);
}
