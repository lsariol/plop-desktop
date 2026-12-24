//! The small parts every page is made of.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, DismissEvent, Div, ElementId, Entity, Focusable as _,
    FontFeatures, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Rems,
    RenderOnce, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, img, px, svg,
};
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::popover::Popover;
use gpui_component::radio::Radio;
use gpui_component::{Disableable as _, FocusableExt as _, h_flex, v_flex};

use super::scroll::{Scroll, scroll};
use crate::present::Tone;
use crate::theme::{Colors as _, color, em};
use plop_core::TagColor;

pub fn icon(name: &'static str, tint: u32, size: f32) -> impl IntoElement {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(em(size))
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
        .text_size(em(size))
        .line_height(em(size * 1.25))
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
        .text_size(em(14.))
        .text_color(color(cx.colors().muted))
        .child(words.into())
}

pub fn strong(words: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(words.into())
}

/// Digits that are all equally wide, so a number that changes doesn't move what's beside it.
pub fn steady_digits() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

/// A control with Plop's ring around it while it has the focus.
#[derive(IntoElement)]
pub struct Ringed {
    id: ElementId,
    radius: f32,
    is_tall: bool,
    control: AnyElement,
}

impl Ringed {
    /// Takes all the height there is.
    pub fn full_height(mut self) -> Self {
        self.is_tall = true;
        self
    }
}

/// The id is the control's own, `radius` how round it is.
pub fn ringed(id: impl Into<ElementId>, radius: f32, control: impl IntoElement) -> Ringed {
    Ringed {
        id: id.into(),
        radius,
        is_tall: false,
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
            .when(self.is_tall, |s| s.h_full())
            .track_focus(&focus)
            .child(self.control)
            .children(ring)
    }
}

/// Tells a click on what shows now from the second one of a double-click, which was meant for what
/// was there before.
#[derive(Clone, Default)]
pub struct FirstClick(Rc<Cell<bool>>);

impl FirstClick {
    /// Something else shows now.
    pub fn wait(&self) {
        self.0.set(false);
    }

    pub fn guard<E: gpui::InteractiveElement>(&self, content: E) -> E {
        let has_come = self.0.clone();
        content.capture_any_mouse_down(move |event, _, cx| {
            if event.click_count < 2 {
                has_come.set(true);
            } else if !has_come.get() {
                cx.stop_propagation();
            }
        })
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

    pub fn min_width(self, width: Rems) -> Self {
        self.look(|button| button.min_w(width))
    }

    /// Can't be pressed while there's a reason, which shows when the mouse rests on it.
    pub fn unless(self, why: Option<&'static str>, words: &str) -> Self {
        match why {
            None => self,
            Some(why) => self.look(|button| {
                let button = button.accessibility_label(format!("{words}. {why}"));
                button.disabled(true).tooltip(why).opacity(0.45)
            }),
        }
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
    Push::new(id, words).look(|button| button.primary().h(em(40.)).px(px(18.)).rounded(px(12.)))
}

pub fn plain_button(id: impl Into<ElementId>, words: impl Into<SharedString>, cx: &App) -> Push {
    let border = color(cx.colors().border);
    Push::new(id, words).look(|button| {
        button
            .h(em(40.))
            .px(px(16.))
            .rounded(px(12.))
            .border_1()
            .border_color(border)
    })
}

pub fn symbol_and_words(
    id: impl Into<ElementId>,
    symbol: &'static str,
    words: &'static str,
    cx: &App,
) -> Push {
    let p = cx.colors();
    let id = id.into();
    let button = Button::new(id.clone())
        .focus_ring(false)
        .font_weight(FontWeight::SEMIBOLD)
        .accessibility_label(words)
        .h(em(40.))
        .px(px(16.))
        .rounded(px(12.))
        .border_1()
        .border_color(color(p.border))
        .child(
            h_flex()
                .gap(px(8.))
                .child(icon(symbol, p.muted, 16.))
                .child(words),
        );
    Push { id, button }
}

/// A button that shows only a symbol, and what it does when the mouse rests on it.
pub fn symbol_button(
    id: impl Into<ElementId>,
    symbol: &'static str,
    words: impl Into<SharedString>,
    cx: &App,
) -> Push {
    symbol_in(id, symbol, words, cx.colors().muted)
}

/// A symbol button that switches something on and off.
pub fn symbol_switch(
    id: impl Into<ElementId>,
    symbol: &'static str,
    words: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> Push {
    let p = cx.colors();
    let tint = if on { p.on_selected } else { p.muted };
    symbol_in(id, symbol, words, tint).look(|button| {
        let button = button.toggled(on);
        if on {
            button.bg(color(p.selected))
        } else {
            button
        }
    })
}

fn symbol_in(
    id: impl Into<ElementId>,
    symbol: &'static str,
    words: impl Into<SharedString>,
    tint: u32,
) -> Push {
    let id = id.into();
    let words = words.into();
    let button = Button::new(id.clone())
        .ghost()
        .focus_ring(false)
        .size(em(32.))
        // The button's own would cut off the symbol's edges.
        .px(px(0.))
        .rounded(px(10.))
        .child(icon(symbol, tint, 16.))
        .tooltip(words.clone())
        .accessibility_label(words);
    Push { id, button }
}

/// A tag that goes away when it's pressed.
pub fn removable_pill(id: impl Into<ElementId>, words: String, cx: &App) -> Push {
    let spoken = format!("Remove the tag {words}");
    removable(id, words, spoken, None, cx)
}

/// A word that goes away when it's pressed, with something small before it.
pub fn removable(
    id: impl Into<ElementId>,
    words: String,
    spoken: String,
    before: Option<AnyElement>,
    cx: &App,
) -> Push {
    let p = cx.colors();
    let id = id.into();
    let button = Button::new(id.clone())
        .custom(
            ButtonCustomVariant::new(cx)
                .color(color(p.selected))
                .foreground(color(p.on_selected))
                .hover(color(p.selected))
                .active(color(p.selected)),
        )
        .bg(color(p.selected))
        .focus_ring(false)
        .h(em(30.))
        .px(px(10.))
        .rounded(px(15.))
        .accessibility_label(spoken)
        .child(
            h_flex()
                .gap(px(6.))
                .children(before)
                .child(div().max_w(em(260.)).truncate().child(words))
                .child(icon("x", p.on_selected, 14.)),
        );
    Push { id, button }
}

/// A word that's switched on and off, with something small before it.
pub fn chip(
    id: impl Into<ElementId>,
    words: String,
    on: bool,
    before: Option<AnyElement>,
    cx: &App,
) -> Push {
    let p = cx.colors();
    let id = id.into();
    let tint = if on { p.on_selected } else { p.text };
    let button = Button::new(id.clone())
        .focus_ring(false)
        .h(em(34.))
        .px(px(12.))
        .rounded(px(12.))
        .border_1()
        .border_color(color(if on { p.accent } else { p.border }))
        .toggled(on)
        .accessibility_label(words.clone())
        .when(on, |button| button.bg(color(p.selected)))
        .child(
            h_flex()
                .gap(px(7.))
                .text_color(color(tint))
                // The color alone wouldn't say that it's on.
                .when(on, |s| s.child(icon("check", tint, 14.)))
                .children(before)
                .child(div().max_w(em(240.)).truncate().child(words)),
        );
    Push { id, button }
}

/// A tag's color, always beside its name or as a sign that there's a tag.
pub fn tag_dot(tint: Option<TagColor>, on_selected: bool, size: f32, cx: &App) -> Div {
    let seen = color(cx.colors().tag(tint, on_selected));
    let dot = div().flex_none().size(em(size)).rounded_full();
    match tint {
        Some(_) => dot.bg(seen),
        None => dot.border_2().border_color(seen),
    }
}

/// One of the things a [`picker`] offers.
pub struct Choice<T> {
    pub value: T,
    pub words: String,
    pub is_chosen: bool,
}

/// A button that opens a list to choose from. `label` says what for. The words can't break into
/// lines, so they should be short.
pub fn picker<T: Copy + 'static>(
    id: &'static str,
    label: &'static str,
    shown: String,
    choices: Vec<Choice<T>>,
    choose: impl Fn(T, &mut App) + 'static,
    cx: &App,
) -> Ringed {
    let p = cx.colors();
    let choose = Rc::new(choose);
    let choices = Rc::new(choices);
    let button = Button::new(id)
        .focus_ring(false)
        .h(em(40.))
        .max_w_full()
        .px(px(14.))
        .rounded(px(12.))
        .border_1()
        .border_color(color(p.muted))
        .accessibility_label(format!("{label}: {shown}"))
        .child(
            h_flex()
                .max_w_full()
                .gap(px(8.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(div().min_w_0().truncate().child(shown))
                .child(icon("chevron-down", p.muted, 16.)),
        );
    let scale = cx.text_scale();
    let list = with_menu(id, button, cx, move |menu, window| {
        let menu = menu
            .max_w(px(420. * scale))
            .max_h(window.viewport_size().height * 0.6)
            .scrollable(true);
        choices.iter().fold(menu, |menu, choice| {
            let (choose, value) = (choose.clone(), choice.value);
            menu.item(
                PopupMenuItem::new(choice.words.clone())
                    .checked(choice.is_chosen)
                    .on_click(move |_, _, cx| choose(value, cx)),
            )
        })
    });
    ringed(id, 12., list)
}

/// A button that opens a menu. The component's own can't have a border, and without one the menu
/// has no visible edge in a contrast theme.
fn with_menu(
    id: &'static str,
    button: Button,
    cx: &App,
    build: impl Fn(PopupMenu, &Window) -> PopupMenu + 'static,
) -> Popover {
    let build = Rc::new(build);
    Popover::new(format!("menu-{id}"))
        .appearance(false)
        .overlay_closable(false)
        .border_1()
        .border_color(color(cx.colors().border))
        .rounded(px(13.))
        .trigger(button)
        .content(move |_, window, cx| {
            let open = window.use_keyed_state(id, cx, |_, _| None::<Entity<PopupMenu>>);
            if let Some(menu) = open.read(cx) {
                return menu.clone();
            }
            let build = build.clone();
            let menu = PopupMenu::build(window, cx, move |menu, window, _| build(menu, window));
            open.update(cx, |open, _| *open = Some(menu.clone()));
            menu.focus_handle(cx).focus(window, cx);
            // Weak, or an open menu would keep itself alive.
            let popover = cx.entity().downgrade();
            window
                .subscribe(&menu, cx, move |_, _: &DismissEvent, window, cx| {
                    let _ = popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                })
                .detach();
            menu
        })
}

/// A quieter button that looks like a link.
pub fn text_button(id: impl Into<ElementId>, words: impl Into<SharedString>) -> Push {
    Push::new(id, words).look(|button| button.link().underline().px(px(0.)).h(em(28.)))
}

pub fn tone_look(tone: Tone, cx: &App) -> (&'static str, u32) {
    let p = cx.colors();
    match tone {
        Tone::Calm => ("clock", p.muted),
        Tone::Good => ("circle-check", p.success),
        Tone::Warning => ("triangle-alert", p.warning),
        Tone::Bad => ("circle-alert", p.error),
    }
}

/// One answer of several.
pub fn choice(id: impl Into<ElementId>, words: impl Into<SharedString>) -> Radio {
    // Room for the line around it while it has the focus.
    Radio::new(id)
        .label(words.into())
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
        .text_size(em(14.))
        .line_height(em(20.))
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
        .line_height(em(22.))
        .child(div().pt(px(2.)).child(icon(symbol, tint, 18.)))
        .child(div().min_w_0().child(words))
}

/// A page that scrolls when it's longer than the window.
pub fn page(id: &'static str, handle: &ScrollHandle, content: Div) -> Scroll {
    let content = div()
        .px(px(32.))
        .py(px(28.))
        .child(content.w_full().max_w(em(720.)).pb(px(24.)));
    scroll(id, content).handle(handle.clone())
}
