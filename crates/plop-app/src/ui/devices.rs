//! This PC, the account's other devices, and those that want to join.

use gpui::prelude::FluentBuilder as _;
use gpui::{AnyElement, App, Entity, IntoElement as _, ParentElement as _, Styled as _, div, px};
use gpui_component::{h_flex, v_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use plop_core::{Command, Device, Id, Snapshot};

use super::compare::compare;
use super::scroll::reach;
use super::widgets::{
    self, card, icon, main_button, plain_button, soft, status_line, strong, title,
};
use crate::app::{Asking, Plop};
use crate::present::{self, Tone};
use crate::text::{plain, when_in_sentence};
use crate::theme::{Colors as _, color};

pub fn page(plop: &Entity<Plop>, cx: &App) -> AnyElement {
    let Some(snapshot) = &plop.read(cx).snapshot else {
        return div().into_any_element();
    };
    let of = |wanted: fn(&&Device) -> bool| {
        snapshot
            .devices
            .iter()
            .filter(wanted)
            .collect::<Vec<&Device>>()
    };
    let waiting = of(|d| d.waiting && !d.this_device);
    let this = of(|d| d.this_device);
    let others = of(|d| !d.waiting && !d.this_device);
    let alone = others.is_empty() && waiting.is_empty();
    widgets::page(
        "devices",
        v_flex()
            .gap(px(12.))
            .child(title("Devices", None).pb(px(8.)))
            .children(waiting.iter().map(|d| reach(name("waiting", d), waiting_card(plop, snapshot, d, cx))))
            .children(this.iter().map(|d| reach(name("device", d), device_card(plop, snapshot, d, cx))))
            .children(others.iter().map(|d| reach(name("device", d), device_card(plop, snapshot, d, cx))))
            .when(alone, |s| {
                s.child(
                    soft(
                        "To add another device, sign in to Plop there. It shows up here so you can approve it.",
                        cx,
                    )
                    .line_height(px(21.)),
                )
            }),
    )
    .into_any_element()
}

fn waiting_card(plop: &Entity<Plop>, snapshot: &Snapshot, device: &Device, cx: &App) -> AnyElement {
    let p = cx.colors();
    let id = device.id;
    let comparing = snapshot.comparison.as_ref().filter(|c| c.device == id);
    let run = |command: Command| {
        let plop = plop.clone();
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            plop.update(cx, |plop, cx| plop.run_and_tell(command.clone(), cx));
        }
    };
    card(cx)
        .border_2()
        .border_color(color(p.link))
        .child(heading(
            device,
            format!("{} wants to join", plain(&device.name)),
            cx,
        ))
        .child(match comparing {
            Some(comparison) => compare(plop, comparison, cx).into_any_element(),
            None => v_flex()
                .gap(px(14.))
                .child(
                    div()
                        .line_height(px(22.))
                        .child("Approve it only if it's yours and you're signing in on it right now. You'll compare a number on both."),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(10.))
                        .child(
                            main_button(name("approve", device), "Approve")
                                .on_click(run(Command::Compare { device: id })),
                        )
                        .child(
                            plain_button(name("reject", device), "Turn away", cx)
                                .on_click(run(Command::Reject { device: id })),
                        ),
                )
                .into_any_element(),
        })
        .into_any_element()
}

fn device_card(plop: &Entity<Plop>, snapshot: &Snapshot, device: &Device, cx: &App) -> AnyElement {
    let id = device.id;
    let ask = |question: fn(&mut Plop, Id, &mut gpui::Context<Plop>)| {
        let plop = plop.clone();
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            plop.update(cx, |plop, cx| question(plop, id, cx));
        }
    };
    let approved = present::approved_by(snapshot, &device.approved_by);
    let state = if device.this_device {
        soft("This PC", cx)
    } else if device.online {
        status_line(Tone::Good, "Online".into(), cx)
    } else {
        let seen = device.last_seen_at.map_or("Offline".to_owned(), |at| {
            let now = Timestamp::now().as_second();
            format!(
                "Last seen {}",
                when_in_sentence(at, now, &TimeZone::system())
            )
        });
        soft(seen, cx)
    };
    card(cx)
        .child(
            h_flex()
                .flex_wrap()
                .gap(px(12.))
                .child(
                    heading(device, plain(&device.name), cx)
                        .flex_1()
                        .min_w(px(180.)),
                )
                .child(
                    h_flex()
                        .gap(px(10.))
                        .children(device.trusted.then(|| {
                            plain_button(name("rename", device), "Rename", cx)
                                .accessibility_label(format!("Rename {}", plain(&device.name)))
                                .on_click(ask(|plop, id, cx| {
                                    plop.ask(Some(Asking::Rename(id)), cx);
                                }))
                        }))
                        .when(!device.this_device, |s| {
                            s.child(
                                plain_button(name("remove", device), "Remove", cx)
                                    .accessibility_label(format!("Remove {}", plain(&device.name)))
                                    .on_click(ask(Plop::ask_to_remove)),
                            )
                        }),
                ),
        )
        .child(
            v_flex()
                .gap(px(4.))
                .child(state)
                .children(approved.map(|words| soft(words, cx))),
        )
        .when(device.keys_refused, |s| {
            s.child(status_line(
                Tone::Bad,
                "The server gave Plop the wrong keys for this device, so nothing is sent to it. Remove it and add it again.".into(),
                cx,
            ))
        })
        .into_any_element()
}

/// The device's picture, name, kind and short code.
fn heading(device: &Device, words: String, cx: &App) -> gpui::Div {
    let kind = present::device_kind(device);
    let picture = match kind {
        "Windows PC" | "Computer" => "monitor",
        "iPhone" | "Android phone" => "smartphone",
        _ => "globe",
    };
    h_flex()
        .gap(px(12.))
        .child(icon(picture, cx.colors().link, 22.))
        .child(
            v_flex()
                .min_w_0()
                .child(strong(words).truncate())
                .child(soft(format!("{kind}, code {}", device.id.short()), cx)),
        )
}

fn name(what: &'static str, device: &Device) -> gpui::SharedString {
    format!("{what} {}", device.id).into()
}
