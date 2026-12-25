//! Quick Send: the composer in a small window of its own.

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Render, ScrollHandle, Styled as _, Subscription, Window, actions, div,
};

use super::composer::{Composer, drop_area};
use super::look_like_plop;
use crate::app::Plop;
use crate::drafts::Place;
use crate::theme::{Colors as _, color, em};

actions!(quick_send, [Dismiss]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, Some("QuickSend")),
        KeyBinding::new("escape", Dismiss, Some("QuickSend > Input")),
    ]);
}

pub struct QuickSend {
    plop: Entity<Plop>,
    composer: Entity<Composer>,
    _subscriptions: Vec<Subscription>,
}

impl QuickSend {
    pub fn new(plop: Entity<Plop>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.on_window_should_close(cx, {
            let plop = plop.clone();
            move |_, cx| {
                plop.update(cx, Plop::close_quick_send);
                // When Windows closes it, GPUI keeps the window and its graphics card for good.
                false
            }
        });
        look_like_plop(window, cx);
        let scroll = ScrollHandle::new();
        let composer = cx.new(|cx| Composer::new(plop.clone(), Place::Quick, scroll, window, cx));
        composer.read(cx).message_focus(cx).focus(window, cx);
        let subscriptions = vec![
            cx.on_focus_lost(window, |this, window, cx| {
                this.composer.read(cx).message_focus(cx).focus(window, cx);
            }),
            cx.observe_window_appearance(window, |_, window, cx| look_like_plop(window, cx)),
            // A file may have changed while the person was elsewhere.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    look_like_plop(window, cx);
                    this.plop
                        .update(cx, |plop, cx| plop.look_at_files(Place::Quick, cx));
                }
            }),
        ];
        Self {
            plop,
            composer,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for QuickSend {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.colors();
        let plop = self.plop.clone();
        let add = move |files, _: &mut Window, cx: &mut App| {
            plop.update(cx, |plop, cx| plop.add_files(Place::Quick, files, cx));
        };
        div()
            .key_context("QuickSend")
            .size_full()
            .bg(color(p.background))
            .text_color(color(p.text))
            .text_size(em(15.))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| {
                this.plop.update(cx, Plop::close_quick_send);
            }))
            .child(drop_area("quick-send", self.composer.clone(), add, cx))
    }
}
