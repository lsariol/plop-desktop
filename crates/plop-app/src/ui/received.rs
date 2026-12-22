//! What arrived, newest first.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Window, div,
    px,
};
use gpui_component::progress::Progress;
use gpui_component::{h_flex, v_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use plop_core::{Command, Id};

use super::scroll::reach;
use super::widgets::{big, card, icon, logo, plain_button, soft, status_line, strong, title};
use crate::app::Plop;
use crate::present::{self, Card, Kind, Offer};
use crate::text;
use crate::theme::{Colors as _, color};

/// Longer texts are folded.
const LINES_SHOWN: usize = 6;
const LONG: usize = 420;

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

    fn card(&self, item: &Card, now: i64, zone: &TimeZone, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.colors();
        let picture = match item.kind {
            Kind::Message => "message-square-text",
            Kind::Link => "link",
            Kind::Files => "files",
        };
        let is_long = |text: &str| text.lines().count() > LINES_SHOWN || text.len() > LONG;
        let unfolded = self.unfolded.contains(&item.id);
        let id = item.id;
        card(cx)
            .child(
                h_flex()
                    .gap(px(11.))
                    .child(icon(picture, p.link, 20.))
                    .child(strong(item.from.clone()).flex_1().min_w_0().truncate())
                    .child(soft(text::when(item.at, now, zone), cx).flex_none()),
            )
            .children(item.text.as_ref().map(|words| {
                let folded = is_long(words) && !unfolded;
                div()
                    .line_height(px(22.))
                    .when(folded, |s| s.line_clamp(LINES_SHOWN).overflow_hidden())
                    .child(words.clone())
            }))
            .when(item.text.as_deref().is_some_and(is_long), |s| {
                let words = if unfolded { "Show less" } else { "Show all" };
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
            .when(!item.files.is_empty(), |s| s.child(files(item, cx)))
            .children(
                item.status
                    .clone()
                    .map(|(tone, words)| status_line(tone, words, cx)),
            )
            .children(item.progress.map(|done| {
                Progress::new(("progress", number(&id)))
                    .value(done * 100.)
                    .color(color(p.drop))
                    .accessibility_label("Arrived so far")
                    .h(px(8.))
            }))
            .when(!item.offers.is_empty(), |s| {
                let offers = item.offers.iter().enumerate();
                s.child(reach(
                    ("offers", number(&id)),
                    h_flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .children(offers.map(|(n, offer)| self.offer(id, n, offer.clone(), cx))),
                ))
            })
            .into_any_element()
    }

    fn offer(
        &self,
        id: Id,
        n: usize,
        offer: Offer,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let words = match &offer {
            Offer::OpenLink(_) => "Open link",
            Offer::Copy if self.plop.read(cx).copied == Some(id) => "Copied",
            Offer::Copy => "Copy",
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
                    (Offer::Copy, Some(transfer)) => plop.copy(&transfer, cx),
                    (Offer::OpenFolder, Some(transfer)) => plop.open_folder_of(&transfer, cx),
                    (Offer::TryAgain, _) => plop.run_and_tell(Command::Retry { transfer: id }, cx),
                    (Offer::Decline, _) => plop.run_and_tell(Command::Decline { transfer: id }, cx),
                    (Offer::Copy | Offer::OpenFolder, None) => {}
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

fn files(item: &Card, cx: &gpui::App) -> impl IntoElement + use<> {
    let p = cx.colors();
    v_flex()
        .rounded(px(12.))
        .bg(color(p.field))
        .px(px(12.))
        .py(px(8.))
        .gap(px(6.))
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
            .map(present::received)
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
                .child(logo(128))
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
                .gap(px(12.))
                .children(cards.iter().map(|item| self.card(item, now, &zone, cx)))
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
