//! This PC, the account's other devices, and those that want to join.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Entity, IntoElement as _, ParentElement as _, ScrollHandle, Styled as _, div,
    px,
};
use gpui_component::{h_flex, v_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use plop_core::{Command, Device, Id, Snapshot};

use super::compare::compare;
use super::invite;
use super::scroll::reach;
use super::widgets::{
    self, Push, card, main_button, plain_button, row, soft, state, status_line, strong, title,
};
use crate::app::{Asking, Plop};
use crate::present::{self, Tone};
use crate::text::{plain, when_in_sentence};
use crate::theme::em;

pub fn page(plop: &Entity<Plop>, handle: &ScrollHandle, cx: &App) -> AnyElement {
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
    let add = snapshot
        .invite
        .is_none()
        .then(|| plain_button("add", "Add a phone", cx).on_click(run(plop, Command::Invite)));
    widgets::page(
        "devices",
        handle,
        v_flex()
            .child(title("Devices", add).pb(px(20.)))
            .when(snapshot.invite.is_some(), |s| {
                s.child(reach("invite", invite_card(plop, cx).mb(px(20.))))
            })
            .children(waiting.iter().enumerate().map(|(n, d)| {
                let is_next = n == 0 && snapshot.comparison.is_none();
                let card = waiting_card(plop, snapshot, d, is_next, cx).mb(px(20.));
                reach(name("waiting", d), card)
            }))
            .children(this.iter().chain(&others).map(|d| {
                reach(name("device", d), device_row(plop, snapshot, d, cx))
            }))
            .when(alone, |s| {
                s.child(
                    soft(
                        "To add another PC, sign in to Plop there. It shows up here so you can approve it.",
                        cx,
                    )
                    .line_height(em(21.)),
                )
            }),
    )
    .into_any_element()
}

fn run(
    plop: &Entity<Plop>,
    command: Command,
) -> impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut App) + 'static {
    let plop = plop.clone();
    move |_, _, cx| plop.update(cx, |plop, cx| plop.run_and_tell(command.clone(), cx))
}

fn invite_card(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    card(cx)
        .child(strong("Add a phone"))
        .child(invite::code(plop, cx))
        .child(h_flex().child(
            plain_button("close-invite", "Close", cx).on_click(run(plop, Command::CancelInvite)),
        ))
}

/// `is_next` for the one to look at first.
pub fn waiting_card(
    plop: &Entity<Plop>,
    snapshot: &Snapshot,
    device: &Device,
    is_next: bool,
    cx: &App,
) -> gpui::Div {
    let id = device.id;
    let comparing = snapshot.comparison.as_ref().filter(|c| c.device == id);
    let approve: fn(_, _, &App) -> Push = if is_next {
        |id, words, _| main_button(id, words)
    } else {
        plain_button
    };
    card(cx)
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
                        .line_height(em(22.))
                        .child("Approve it only if it's yours and you're signing in on it right now. You'll compare a number on both."),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(10.))
                        .child(
                            approve(name("approve", device), "Approve", cx)
                                .on_click(run(plop, Command::Compare { device: id })),
                        )
                        .child(
                            plain_button(name("reject", device), "Turn away", cx)
                                .on_click(run(plop, Command::Reject { device: id })),
                        ),
                )
                .into_any_element(),
        })
}

fn device_row(plop: &Entity<Plop>, snapshot: &Snapshot, device: &Device, cx: &App) -> AnyElement {
    let id = device.id;
    let ask = |question: fn(&mut Plop, Id, &mut gpui::Context<Plop>)| {
        let plop = plop.clone();
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            plop.update(cx, |plop, cx| question(plop, id, cx));
        }
    };
    let approved = present::approved_by(snapshot, &device.approved_by);
    let (tone, seen) = if device.this_device {
        (Tone::Calm, "This PC".to_owned())
    } else if device.online || device.push {
        let (tone, words) = present::presence(device);
        (tone, words.to_owned())
    } else {
        let seen = device.last_seen_at.map_or("Offline".to_owned(), |at| {
            let now = Timestamp::now().as_second();
            format!(
                "Last seen {}",
                when_in_sentence(at, now, &TimeZone::system())
            )
        });
        (Tone::Calm, seen)
    };
    row(cx)
        .child(
            h_flex()
                .gap(px(16.))
                .child(
                    heading(device, plain(&device.name), cx)
                        .flex_1()
                        .children(approved.map(|words| soft(words, cx))),
                )
                .child(state(tone, seen, cx)),
        )
        .when(device.keys_refused, |s| {
            s.child(status_line(
                Tone::Bad,
                "The server gave Plop the wrong keys for this device, so nothing is sent to it. Remove it and add it again.".into(),
                cx,
            ))
        })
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
        )
        .into_any_element()
}

/// The device's name, kind and short code.
fn heading(device: &Device, words: String, cx: &App) -> gpui::Div {
    let kind = present::device_kind(device);
    v_flex()
        .min_w_0()
        .gap(px(2.))
        .child(strong(words).truncate())
        .child(soft(format!("{kind}, code {}", device.id.short()), cx))
}

fn name(what: &'static str, device: &Device) -> gpui::SharedString {
    format!("{what} {}", device.id).into()
}
