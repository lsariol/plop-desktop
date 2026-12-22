//! The small parts every page is made of.

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, img, px, svg,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::radio::Radio;
use gpui_component::{FocusableExt as _, h_flex, v_flex};

use super::scroll::{Scroll, scroll};
use crate::present::Tone;
use crate::theme::{Colors as _, color};

pub fn icon(name: &'static str, tint: u32, size: f32) -> impl IntoElement {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(px(size))
        .flex_none()
        .text_color(color(tint))
}

pub fn logo(size: u32, cx: &App) -> impl IntoElement + use<> {
    let theme = if cx.colors().is_dark { "dark" } else { "light" };
    img(SharedString::from(format!("logo/{theme}/{size}")))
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
pub fn title(words: &'static str, action: Option<Push>) -> Div {
    h_flex()
        .justify_between()
        .gap(px(12.))
        .child(big(words, 26.))
        .children(action)
}

pub fn card(cx: &App) -> Div {
    let p = cx.colors();
    v_flex()
        .p(px(20.))
        .gap(px(14.))
        .rounded(px(16.))
        .bg(color(p.surface))
        .border_1()
        .border_color(color(p.border))
}

/// One of several things below each other, with a line above it.
pub fn row(cx: &App) -> Div {
    v_flex()
        .py(px(16.))
        .gap(px(12.))
        .border_t_1()
        .border_color(color(cx.colors().border))
}

pub fn soft(words: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(14.))
        .text_color(color(cx.colors().muted))
        .child(words.into())
}

pub fn strong(words: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(words.into())
}

/// A control with Plop's ring around it while it has the focus.
#[derive(IntoElement)]
pub struct Ringed {
    id: ElementId,
    radius: f32,
    control: AnyElement,
}

/// The id is the control's own, `radius` how round it is.
pub fn ringed(id: impl Into<ElementId>, radius: f32, control: impl IntoElement) -> Ringed {
    Ringed {
        id: id.into(),
        radius,
        control: control.into_any_element(),
    }
}

impl RenderOnce for Ringed {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = ElementId::from((self.id, "ring"));
        let focus = window
            .use_keyed_state(id, cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let has_focus = focus.contains_focused(window, cx);
        let ring = has_focus.then(|| {
            div()
                .absolute()
                .inset(px(-4.))
                .border_2()
                .border_color(color(cx.colors().accent))
                .rounded(px(self.radius + 4.))
        });
        div()
            .relative()
            .flex_none()
            .track_focus(&focus)
            .child(self.control)
            .children(ring)
    }
}

/// A button with words on it.
#[derive(IntoElement)]
pub struct Push {
    id: ElementId,
    button: Button,
}

impl Push {
    fn new(id: impl Into<ElementId>, words: impl Into<SharedString>) -> Self {
        let id = id.into();
        let button = Button::new(id.clone())
            .label(words)
            .focus_ring(false)
            .font_weight(FontWeight::SEMIBOLD);
        Self { id, button }
    }

    fn look(mut self, change: impl FnOnce(Button) -> Button) -> Self {
        self.button = change(self.button);
        self
    }

    pub fn accessibility_label(self, words: impl Into<SharedString>) -> Self {
        self.look(|button| button.accessibility_label(words))
    }

    pub fn loading(self, loading: bool) -> Self {
        self.look(|button| button.loading(loading))
    }

    pub fn on_click(self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.look(|button| button.on_click(handler))
    }
}

impl RenderOnce for Push {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        ringed(self.id, 12., self.button)
    }
}

/// The one action that matters most in a view.
pub fn main_button(id: impl Into<ElementId>, words: impl Into<SharedString>) -> Push {
    Push::new(id, words).look(|button| button.primary().h(px(40.)).px(px(18.)).rounded(px(12.)))
}

pub fn plain_button(id: impl Into<ElementId>, words: impl Into<SharedString>, cx: &App) -> Push {
    let border = color(cx.colors().border);
    Push::new(id, words).look(|button| {
        button
            .h(px(40.))
            .px(px(16.))
            .rounded(px(12.))
            .border_1()
            .border_color(border)
    })
}

/// A quieter button that looks like a link.
pub fn text_button(id: impl Into<ElementId>, words: impl Into<SharedString>) -> Push {
    Push::new(id, words).look(|button| button.link().underline().px(px(0.)).h(px(28.)))
}

fn tone_look(tone: Tone, cx: &App) -> (&'static str, u32) {
    let p = cx.colors();
    match tone {
        Tone::Calm => ("clock", p.muted),
        Tone::Good => ("circle-check", p.success),
        Tone::Warning => ("triangle-alert", p.warning),
        Tone::Bad => ("circle-alert", p.error),
    }
}

/// One answer of several.
pub fn choice(id: &'static str, words: &'static str) -> Radio {
    // Room for the line around it while it has the focus.
    Radio::new(id)
        .label(words)
        .ml(px(-6.))
        .px(px(6.))
        .py(px(4.))
}

/// How something is going, in a word or two at the right of a row.
pub fn state(tone: Tone, words: impl Into<SharedString>, cx: &App) -> Div {
    let (_, tint) = tone_look(tone, cx);
    div()
        .flex_none()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color(tint))
        .child(words.into())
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
    let p = cx.colors();
    let (symbol, tint) = tone_look(tone, cx);
    h_flex()
        .id("message")
        .role(gpui::Role::Alert)
        .aria_label(words.clone())
        .items_start()
        .px(px(16.))
        .py(px(12.))
        .gap(px(10.))
        .rounded(px(16.))
        .border_1()
        .border_color(color(p.border))
        .bg(color(p.surface))
        .line_height(px(22.))
        .child(div().pt(px(2.)).child(icon(symbol, tint, 18.)))
        .child(div().min_w_0().child(words))
}

/// A page that scrolls when it's longer than the window.
pub fn page(id: &'static str, content: Div) -> Scroll {
    let content = div()
        .px(px(32.))
        .py(px(28.))
        .child(content.w_full().max_w(px(720.)).pb(px(24.)));
    scroll(id, content)
}
