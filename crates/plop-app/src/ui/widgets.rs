//! The small parts every page is made of.

use gpui::{
    App, Div, ElementId, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, img, px, svg,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{h_flex, v_flex};

use super::scroll::{Scroll, scroll};
use crate::present::Tone;
use crate::theme::{Colors as _, color, faint};

pub fn icon(name: &'static str, tint: u32, size: f32) -> impl IntoElement {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(px(size))
        .flex_none()
        .text_color(color(tint))
}

pub fn logo(size: u32) -> impl IntoElement {
    img(SharedString::from(format!("logo/{size}")))
        .size(px(size as f32))
        .flex_none()
}

pub fn big(words: impl Into<SharedString>, size: f32) -> Div {
    div()
        .text_size(px(size))
        .line_height(px(size * 1.25))
        .font_weight(FontWeight::BOLD)
        .child(words.into())
}

/// The page's title, with an action beside it.
pub fn title(words: &'static str, action: Option<Button>) -> Div {
    h_flex()
        .justify_between()
        .gap(px(12.))
        .child(big(words, 26.))
        .children(action)
}

pub fn card(cx: &App) -> Div {
    let p = cx.colors();
    v_flex()
        .p(px(16.))
        .gap(px(12.))
        .rounded(px(16.))
        .bg(color(p.card))
        .border_1()
        .border_color(color(p.border))
}

pub fn soft(words: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(14.))
        .text_color(color(cx.colors().soft))
        .child(words.into())
}

pub fn strong(words: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::BOLD).child(words.into())
}

/// The one action that matters most, in the color of the drop.
pub fn main_button(id: impl Into<ElementId>, words: impl Into<SharedString>) -> Button {
    Button::new(id)
        .primary()
        .label(words)
        .h(px(42.))
        .px(px(20.))
        .rounded(px(12.))
        .font_weight(FontWeight::BOLD)
}

pub fn plain_button(id: impl Into<ElementId>, words: impl Into<SharedString>, cx: &App) -> Button {
    let p = cx.colors();
    Button::new(id)
        .label(words)
        .h(px(38.))
        .px(px(16.))
        .rounded(px(11.))
        .border_1()
        .border_color(color(p.edge()))
        .bg(color(p.field))
        .text_color(color(p.text))
        .font_weight(FontWeight::SEMIBOLD)
}

fn tone_look(tone: Tone, cx: &App) -> (&'static str, u32) {
    let p = cx.colors();
    match tone {
        Tone::Calm => ("clock", p.soft),
        Tone::Good => ("circle-check", p.ok),
        Tone::Bad => ("circle-alert", p.bad),
    }
}

/// How something is going: a symbol and words, so the color isn't needed to understand it.
pub fn status_line(tone: Tone, words: String, cx: &App) -> Div {
    let (symbol, tint) = tone_look(tone, cx);
    h_flex()
        .items_start()
        .gap(px(8.))
        .text_size(px(14.))
        .line_height(px(20.))
        .text_color(color(tint))
        .child(div().pt(px(2.)).child(icon(symbol, tint, 16.)))
        .child(div().min_w_0().child(words))
}

/// Something to tell at the top of a page.
pub fn banner(tone: Tone, words: String, cx: &App) -> impl IntoElement + use<> {
    let (_, tint) = tone_look(tone, cx);
    div()
        .id("message")
        .role(gpui::Role::Alert)
        .aria_label(words.clone())
        .px(px(14.))
        .py(px(10.))
        .rounded(px(12.))
        .border_1()
        .border_color(color(tint))
        .bg(faint(tint, 0.10))
        .child(status_line(tone, words, cx))
}

/// A page that scrolls when it's longer than the window.
pub fn page(id: &'static str, content: Div) -> Scroll {
    let content = div()
        .px(px(28.))
        .py(px(24.))
        .child(content.w_full().max_w(px(720.)).pb(px(24.)));
    scroll(id, content)
}
