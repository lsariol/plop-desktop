//! Comparing six digits on two devices, on both sides.

use gpui::{App, Entity, FontWeight, IntoElement, ParentElement as _, Styled as _, div, px};
use gpui_component::{h_flex, v_flex};
use plop_core::{Command, Comparison};

use super::widgets::{main_button, plain_button, soft, status_line};
use crate::app::Plop;
use crate::present::Tone;
use crate::text::plain;
use crate::theme::{Colors as _, color};

pub fn compare(plop: &Entity<Plop>, comparison: &Comparison, cx: &App) -> impl IntoElement + use<> {
    let p = cx.colors();
    let name = plain(&comparison.name);
    let run = |command: Command| {
        let plop = plop.clone();
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            plop.update(cx, |plop, cx| plop.run_and_tell(command.clone(), cx));
        }
    };
    let words = if comparison.number.is_some() {
        format!("Look at {name}. Does it show the same number?")
    } else {
        format!("Getting a number to compare with {name}.")
    };
    v_flex()
        .gap(px(14.))
        .child(div().line_height(px(22.)).child(words))
        .children(comparison.number.clone().map(|number| {
            div()
                .py(px(12.))
                .rounded(px(14.))
                .bg(color(p.field))
                .border_1()
                .border_color(color(p.border))
                .text_center()
                .text_size(px(38.))
                .line_height(px(48.))
                .font_weight(FontWeight::BOLD)
                .child(number)
        }))
        .child(match (&comparison.number, comparison.confirmed) {
            (_, true) => status_line(
                Tone::Calm,
                format!("Waiting for {name} to say the same."),
                cx,
            ),
            (None, _) => h_flex()
                .child(plain_button("stop", "Cancel", cx).on_click(run(Command::NumbersDiffer))),
            (Some(_), _) => h_flex()
                .flex_wrap()
                .gap(px(10.))
                .child(main_button("match", "They match").on_click(run(Command::NumbersMatch)))
                .child(
                    plain_button("differ", "They don't match", cx)
                        .on_click(run(Command::NumbersDiffer)),
                ),
        })
        .child(soft(
            "The same number means nobody is in between the two.",
            cx,
        ))
}
