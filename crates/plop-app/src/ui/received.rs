//! What arrived, newest first.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};
use gpui_component::{h_flex, v_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use plop_core::{Command, Id};

use super::scroll::reach;
use super::widgets::{big, logo, plain_button, row, soft, state, strong, title};
use crate::app::Plop;
use crate::present::{self, Card, Offer, Tone};
use crate::text;
use crate::theme::{Colors as _, color};

pub struct Received {
    plop: Entity<Plop>,
    unfolded: HashSet<Id>,
}

impl Received {
    pub fn new(plop: Entity<Plop>) -> Self {
        Self {
            plop,
            unfolded: HashSet::new(),
        }
    }

    fn row(&self, item: &Card, now: i64, zone: &TimeZone, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.colors();
        let id = item.id;
        let (tone, words) = item.state.clone();
        let state = state(tone, words, cx)
            .when(item.progress.is_some() && tone == Tone::Calm, |s| {
                s.text_color(color(p.text))
            });
        let mut detail = format!("From {}", item.from);
        if !item.files.is_empty() {
            detail += &format!(", {}", text::size(item.bytes));
        }
        detail += &format!(", {}", text::when_in_sentence(item.at, now, zone));
        row(cx)
            .child(
                h_flex()
                    .gap(px(16.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(strong(item.name.clone()).truncate())
                            .child(soft(detail, cx).line_clamp(2)),
                    )
                    .child(state),
            )
            .children(item.progress.map(|done| progress(&id, done, cx)))
            .children(item.why.clone().map(|why| soft(why, cx)))
            .children(
                item.text
                    .as_ref()
                    .map(|words| div().line_height(px(22.)).child(words.clone())),
            )
            .when(item.is_cut, |s| {
                s.child(soft(
                    "This is only the beginning. Copy takes the whole message.",
                    cx,
                ))
            })
            .when_some(item.folded, |s, folded| {
                let words = if folded { "Show all" } else { "Show less" };
                let fold = plain_button(("fold", number(&id)), words, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if !this.unfolded.remove(&id) {
                            this.unfolded.insert(id);
                        }
                        cx.notify();
                    },
                ));
                s.child(reach(("fold row", number(&id)), h_flex().child(fold)))
            })
            .when(item.files.len() > 1, |s| s.child(files(item, cx)))
            .when(!item.offers.is_empty(), |s| {
                let offers = item.offers.iter().enumerate();
                let copies = item.offers.iter().filter(|o| matches!(o, Offer::Copy(_)));
                let copy = (item.files.len() + item.more_files, copies.count() == 1);
                s.child(reach(
                    ("offers", number(&id)),
                    h_flex().flex_wrap().gap(px(8.)).children(
                        offers.map(|(n, offer)| self.offer(id, n, offer.clone(), copy, cx)),
                    ),
                ))
            })
            .into_any_element()
    }

    fn offer(
        &self,
        id: Id,
        n: usize,
        offer: Offer,
        copy: (usize, bool),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let words = match &offer {
            Offer::OpenLink(_) => "Open link",
            Offer::Copy(part) if self.plop.read(cx).copied == Some((id, *part)) => "Copied",
            Offer::Copy(part) => present::copy_words(*part, copy.0, copy.1),
            Offer::OpenFolder => "Open folder",
            Offer::TryAgain => "Try again",
            Offer::Decline => "Don't receive",
        };
        let key = number(&id) * 8 + n;
        plain_button(("offer", key), words, cx).on_click(cx.listener(move |this, _, _, cx| {
            this.plop.update(cx, |plop, cx| {
                let transfer = plop
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.transfers.iter().find(|t| t.id == id).cloned());
                match (&offer, transfer) {
                    (Offer::OpenLink(link), _) => cx.open_url(link),
                    (Offer::Copy(part), Some(transfer)) => plop.copy(&transfer, *part, cx),
                    (Offer::OpenFolder, Some(transfer)) => plop.open_folder_of(&transfer, cx),
                    (Offer::TryAgain, _) => plop.run_and_tell(Command::Retry { transfer: id }, cx),
                    (Offer::Decline, _) => plop.run_and_tell(Command::Decline { transfer: id }, cx),
                    (Offer::Copy(_) | Offer::OpenFolder, None) => {}
                }
            });
        }))
    }
}

/// A part of a transfer's ID, for the names of the elements that belong to it.
fn number(id: &Id) -> usize {
    let [a, b, c, d, e, f, ..] = id.0;
    usize::from_be_bytes([0, 0, a, b, c, d, e, f])
}

/// How much has arrived, from 0 to 1.
fn progress(id: &Id, done: f32, cx: &gpui::App) -> impl IntoElement + use<> {
    let p = cx.colors();
    div()
        .id(("progress", number(id)))
        .role(gpui::Role::ProgressIndicator)
        .aria_label("Arrived so far")
        .aria_min_numeric_value(0.)
        .aria_max_numeric_value(100.)
        .aria_numeric_value(f64::from(done * 100.))
        .h(px(6.))
        .rounded_full()
        .bg(color(p.track))
        // A contrast theme has no color of its own for the track.
        .when(p.track == p.background, |s| {
            s.border_1().border_color(color(p.border))
        })
        .child(
            div()
                .h_full()
                .w(relative(done))
                .rounded_full()
                .bg(color(p.primary)),
        )
}

fn files(item: &Card, cx: &gpui::App) -> impl IntoElement + use<> {
    v_flex()
        .gap(px(4.))
        .children(item.files.iter().map(|(name, size)| {
            h_flex()
                .gap(px(12.))
                .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                .child(soft(size.clone(), cx).flex_none())
        }))
        .when(item.more_files > 0, |s| {
            s.child(soft(format!("and {} more", item.more_files), cx))
        })
}

impl Render for Received {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cards = self
            .plop
            .read(cx)
            .snapshot
            .as_ref()
            .map(|snapshot| present::received(snapshot, &self.unfolded))
            .unwrap_or_default();
        let folder = plain_button("folder", "Open received files", cx).on_click(cx.listener(
            |this, _, _, cx| {
                this.plop.update(cx, Plop::open_receive_folder);
            },
        ));
        let content = if cards.is_empty() {
            v_flex()
                .py(px(70.))
                .items_center()
                .gap(px(16.))
                .child(logo(112, cx))
                .child(big("Nothing here yet", 20.))
                .child(
                    soft(
                        "Messages, photos and files you send to this PC show up here.",
                        cx,
                    )
                    .text_center(),
                )
                .into_any_element()
        } else {
            let now = Timestamp::now().as_second();
            let zone = TimeZone::system();
            v_flex()
                .children(cards.iter().map(|item| self.row(item, now, &zone, cx)))
                .into_any_element()
        };
        super::widgets::page(
            "received",
            v_flex()
                .gap(px(20.))
                .child(reach("title", title("Received", Some(folder))))
                .child(content),
        )
    }
}
