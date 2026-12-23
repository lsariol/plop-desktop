//! The pages with what arrived and with what was sent. Both show their items the same way.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};
use gpui_component::{h_flex, v_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use plop_core::{Command, Direction, Id};

use super::scroll::reach;
use super::widgets::{big, logo, main_button, pill, plain_button, row, soft, state, strong, title};
use crate::app::{Page, Plop};
use crate::present::{self, Card, Offer, Part, Pasted, Tone};
use crate::text;
use crate::theme::{Colors as _, color};

pub struct Items {
    plop: Entity<Plop>,
    direction: Direction,
    unfolded: HashSet<Id>,
}

impl Items {
    pub fn new(plop: Entity<Plop>, direction: Direction) -> Self {
        Self {
            plop,
            direction,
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
        let mut detail = item.peer.clone();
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
            .children(
                item.progress
                    .map(|done| progress(self.direction, &id, done, cx)),
            )
            .children(item.why.clone().map(|why| soft(why, cx)))
            .children(
                item.text
                    .as_ref()
                    .map(|words| div().line_height(px(22.)).child(words.clone())),
            )
            .when(item.is_cut, |s| {
                let words = match item.offers.contains(&Offer::Copy(Part::Text)) {
                    true => "This is only the beginning. Copy takes the whole message.",
                    false => "This is only the beginning.",
                };
                s.child(soft(words, cx))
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
            .when(!item.tags.is_empty(), |s| s.child(tags(&item.tags, cx)))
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
            Offer::Cancel => "Cancel",
            Offer::SendAgain => "Send again",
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
                    (Offer::Cancel, _) => plop.run_and_tell(Command::Cancel { transfer: id }, cx),
                    (Offer::SendAgain, _) => {
                        plop.run_and_tell(Command::SendAgain { transfer: id }, cx);
                    }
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

/// How much has moved, from 0 to 1.
fn progress(direction: Direction, id: &Id, done: f32, cx: &gpui::App) -> impl IntoElement + use<> {
    let p = cx.colors();
    let label = match direction {
        Direction::Incoming => "Arrived so far",
        Direction::Outgoing => "Sent so far",
    };
    div()
        .id(("progress", number(id)))
        .role(gpui::Role::ProgressIndicator)
        .aria_label(label)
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

fn tags(tags: &[String], cx: &gpui::App) -> impl IntoElement + use<> {
    h_flex()
        .flex_wrap()
        .gap(px(6.))
        .children(tags.iter().map(|tag| pill(tag.clone(), cx)))
}

/// What the page says and offers while there's nothing on it.
fn nothing(plop: &Entity<Plop>, direction: Direction, cx: &gpui::App) -> AnyElement {
    let (words, more) = match direction {
        Direction::Incoming => (
            "Nothing here yet",
            "Messages, photos and files you send to this PC show up here.",
        ),
        Direction::Outgoing => (
            "Nothing sent yet",
            "What you send from this PC shows up here, with how it's going.",
        ),
    };
    let plop = plop.clone();
    v_flex()
        .py(px(70.))
        .items_center()
        .gap(px(16.))
        .child(logo(112, cx))
        .child(big(words, 20.))
        .child(soft(more, cx).text_center())
        .when(direction == Direction::Outgoing, |s| {
            s.child(
                main_button("start", "Send something").on_click(move |_, _, cx| {
                    plop.update(cx, |plop, cx| plop.go_to(Page::Send, cx));
                }),
            )
        })
        .into_any_element()
}

impl Render for Items {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Timestamp::now().as_second();
        let zone = TimeZone::system();
        let plop = self.plop.read(cx);
        let snapshot = plop.snapshot.as_ref();
        let cards = snapshot.map_or(vec![], |snapshot| match self.direction {
            Direction::Incoming => present::received(snapshot, &self.unfolded),
            Direction::Outgoing => {
                let folder = plop.profile.pasted();
                let pasted = Pasted {
                    folder: &folder,
                    kept: &plop.outbox.pictures,
                };
                present::sent(snapshot, &self.unfolded, pasted, now, &zone)
            }
        });
        let folder = plain_button("folder", "Open received files", cx).on_click(cx.listener(
            |this, _, _, cx| {
                this.plop.update(cx, Plop::open_receive_folder);
            },
        ));
        let (id, words, action) = match self.direction {
            Direction::Incoming => ("received", "Received", Some(folder)),
            Direction::Outgoing => ("sent", "Sent", None),
        };
        let content = if cards.is_empty() {
            nothing(&self.plop, self.direction, cx)
        } else {
            v_flex()
                .children(cards.iter().map(|item| self.row(item, now, &zone, cx)))
                .into_any_element()
        };
        super::widgets::page(
            id,
            v_flex()
                .gap(px(20.))
                .child(reach("title", title(words, action)))
                .child(content),
        )
    }
}
