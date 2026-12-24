//! Areas that scroll, and that follow the keyboard to a control outside the visible part.

use gpui::{
    AnyElement, App, Div, ElementId, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, RenderOnce, ScrollHandle, StatefulInteractiveElement as _,
    Styled as _, WeakFocusHandle, Window, div, point, px,
};
use gpui_component::scroll::ScrollableElement as _;

/// The space kept around a control that was scrolled to.
const SPACE: Pixels = px(24.);

/// Content that scrolls when it's taller than its place, or than `max_height`.
#[derive(IntoElement)]
pub struct Scroll {
    id: ElementId,
    content: Div,
    max_height: Option<Pixels>,
    handle: Option<ScrollHandle>,
}

pub fn scroll(id: impl Into<ElementId>, content: Div) -> Scroll {
    Scroll {
        id: id.into(),
        content,
        max_height: None,
        handle: None,
    }
}

impl Scroll {
    pub fn max_height(mut self, height: Pixels) -> Self {
        self.max_height = Some(height);
        self
    }

    /// Lets whoever has the handle scroll it too.
    pub fn handle(mut self, handle: ScrollHandle) -> Self {
        self.handle = Some(handle);
        self
    }
}

#[derive(Default)]
struct Followed {
    handle: ScrollHandle,
    /// Scrolling by hand has to stay possible, so each focus is followed only once.
    last: Option<WeakFocusHandle>,
}

impl RenderOnce for Scroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_, _| Followed::default());
        let handle = self.handle.clone();
        let handle = handle.unwrap_or_else(|| state.read(cx).handle.clone());
        let follow = {
            let handle = handle.clone();
            move |_, window: &mut Window, cx: &mut App| {
                let wanted = window.take_autoscroll();
                let focused = window.focused(cx).map(|f| f.downgrade());
                let is_new = state.update(cx, |state, _| {
                    let is_new = state.last != focused;
                    state.last = focused;
                    is_new
                });
                let Some(wanted) = wanted.filter(|_| is_new && window.last_input_was_keyboard())
                else {
                    return;
                };
                let view = handle.bounds();
                let shift = shift(wanted.top(), wanted.bottom(), view.top(), view.bottom());
                if shift != px(0.) {
                    let handle = handle.clone();
                    window.on_next_frame(move |window, _| {
                        let offset = handle.offset();
                        handle.set_offset(point(offset.x, offset.y + shift));
                        window.refresh();
                    });
                }
            }
        };
        let area = div()
            .on_children_prepainted(follow)
            .id(self.id)
            .size_full()
            .flex()
            .flex_col()
            .track_scroll(&handle)
            .overflow_y_scroll()
            .child(self.content.flex_none().min_h_full());
        let area = match self.max_height {
            Some(height) => area.h_auto().max_h(height),
            None => area,
        };
        let place = div().relative().w_full();
        match self.max_height {
            Some(_) => place,
            None => place.h_full(),
        }
        .child(area)
        .vertical_scrollbar(&handle)
    }
}

/// How far the content has to move so that the wanted part shows, its top before its bottom.
fn shift(top: Pixels, bottom: Pixels, view_top: Pixels, view_bottom: Pixels) -> Pixels {
    let below = (bottom + SPACE - view_bottom).max(px(0.));
    let above = (view_top + SPACE - (top - below)).max(px(0.));
    if below > px(0.) || top < view_top + SPACE {
        above - below
    } else {
        px(0.)
    }
}

/// A part of a [`Scroll`] that is scrolled to when the focus gets into it.
#[derive(IntoElement)]
pub struct Reach {
    id: ElementId,
    content: AnyElement,
}

pub fn reach(id: impl Into<ElementId>, content: impl IntoElement) -> Reach {
    Reach {
        id: id.into(),
        content: content.into_any_element(),
    }
}

impl RenderOnce for Reach {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus: FocusHandle = window
            .use_keyed_state(self.id, cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        div()
            .on_children_prepainted({
                let focus = focus.clone();
                move |children, window, cx| {
                    if let [bounds, ..] = children[..]
                        && focus.contains_focused(window, cx)
                    {
                        window.request_autoscroll(bounds);
                    }
                }
            })
            .track_focus(&focus)
            .child(self.content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(top: f32, bottom: f32) -> Pixels {
        shift(px(top), px(bottom), px(100.), px(500.))
    }

    #[test]
    fn a_visible_part_stays_where_it_is() {
        assert_eq!(moved(200., 300.), px(0.));
        assert_eq!(moved(124., 476.), px(0.));
    }

    #[test]
    fn a_hidden_part_moves_just_into_view() {
        assert_eq!(moved(480., 520.), px(-44.));
        assert_eq!(moved(60., 110.), px(64.));
    }

    #[test]
    fn a_part_taller_than_the_view_shows_its_top() {
        assert_eq!(moved(300., 900.), px(-176.));
    }
}
