//! Puts tags on one thing or on several, and takes them off again.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, Focusable, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Task, Window, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{FocusableExt as _, h_flex, v_flex};
use plop_core::{Command, Id, Reply, Tag};

use super::scroll::reach;
use super::widgets::{chip, removable, ringed, soft, status_line, tag_dot};
use crate::app::{News, Plop};
use crate::present::{self, Tone};
use crate::text::plain;
use crate::theme::{Colors as _, color, em};

/// Waits for the next letter before it looks for tags.
const TYPING: Duration = Duration::from_millis(80);

/// A tag that's on something, and whether it's on everything that's shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Worn {
    pub tag: Id,
    pub by_all: bool,
}

/// The tags on several things, those on all of them first.
pub fn worn_by<'a>(things: impl Iterator<Item = &'a [Id]>) -> Vec<Worn> {
    let mut counts: Vec<(Id, usize)> = Vec::new();
    let mut places: HashMap<Id, usize> = HashMap::new();
    let mut all = 0;
    for tags in things {
        all += 1;
        for tag in tags {
            let place = *places.entry(*tag).or_insert_with(|| {
                counts.push((*tag, 0));
                counts.len() - 1
            });
            counts[place].1 += 1;
        }
    }
    let mut worn: Vec<Worn> = counts
        .into_iter()
        .map(|(tag, count)| Worn {
            tag,
            by_all: count == all,
        })
        .collect();
    worn.sort_by_key(|worn| !worn.by_all);
    worn
}

pub struct Tagging {
    plop: Entity<Plop>,
    items: Rc<[Id]>,
    worn: Vec<Worn>,
    typed: Entity<InputState>,
    /// The tags used most, or those that fit what's typed.
    offered: Vec<Tag>,
    typing: Option<Task<()>>,
    is_busy: bool,
    problem: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for Tagging {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.typed.focus_handle(cx)
    }
}

impl Tagging {
    pub fn new(plop: Entity<Plop>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let typed = cx.new(|cx| InputState::new(window, cx).placeholder("Add a tag"));
        let subscriptions = vec![
            cx.subscribe_in(&typed, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.look(TYPING, cx),
                InputEvent::PressEnter { .. } => this.enter(window, cx),
                _ => {}
            }),
            cx.subscribe(&plop, |this, _, news, cx| {
                if matches!(news, News::Tags) {
                    this.look(Duration::ZERO, cx);
                }
            }),
        ];
        let mut tagging = Self {
            plop,
            items: Rc::default(),
            worn: Vec::new(),
            typed,
            offered: Vec::new(),
            typing: None,
            is_busy: false,
            problem: None,
            _subscriptions: subscriptions,
        };
        tagging.look(Duration::ZERO, cx);
        tagging
    }

    /// Says what it's about now.
    pub fn show(&mut self, items: Rc<[Id]>, worn: &[Worn], cx: &mut Context<Self>) {
        let is_same = Rc::ptr_eq(&self.items, &items) || self.items == items;
        if !is_same || self.worn != worn {
            if !is_same {
                self.problem = None;
            }
            (self.items, self.worn) = (items, worn.to_vec());
            cx.notify();
        }
    }

    fn words(&self, cx: &App) -> String {
        self.typed.read(cx).value().trim().to_owned()
    }

    /// Asks which tags to offer, after a pause.
    fn look(&mut self, pause: Duration, cx: &mut Context<Self>) {
        self.typing = Some(cx.spawn(async move |this, cx| {
            if !pause.is_zero() {
                cx.background_executor().timer(pause).await;
            }
            let Ok(offered) = this.update(cx, |this, cx| {
                let words = this.words(cx);
                let plop = this.plop.read(cx);
                match words.is_empty() {
                    true => plop.read(|engine| engine.quick_tags()),
                    false => plop.read(|engine| engine.suggest_tags(words)),
                }
            }) else {
                return;
            };
            // Without suggestions, a tag can still be typed.
            let offered = offered.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.offered = offered;
                cx.notify();
            });
        }));
    }

    /// Puts on the tag that's typed, and makes it if there's none.
    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.words(cx);
        if name.is_empty() || self.is_busy || self.items.is_empty() {
            return;
        }
        self.is_busy = true;
        self.problem = None;
        let plop = self.plop.clone();
        let items = self.items.to_vec();
        let made = plop.read(cx).run(Command::CreateTag { name, color: None });
        cx.spawn_in(window, async move |this, cx| {
            let mut done = made.await;
            if let Ok(Reply::Tag(tag)) = done {
                let command = Command::SetTags {
                    items,
                    add: vec![tag],
                    remove: vec![],
                };
                done = plop.read_with(cx, |plop, _| plop.run(command)).await;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.is_busy = false;
                match done {
                    Ok(_) => this
                        .typed
                        .update(cx, |typed, cx| typed.set_value("", window, cx)),
                    Err(problem) => this.problem = Some(present::problem_words(&problem)),
                }
                this.look(Duration::ZERO, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn change(&mut self, add: Vec<Id>, remove: Vec<Id>, cx: &mut Context<Self>) {
        self.problem = None;
        let command = Command::SetTags {
            items: self.items.to_vec(),
            add,
            remove,
        };
        let answer = self.plop.read(cx).run(command);
        cx.spawn(async move |this, cx| {
            if let Err(problem) = answer.await {
                let _ = this.update(cx, |this, cx| {
                    this.problem = Some(present::problem_words(&problem));
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

impl Render for Tagging {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let plop = self.plop.read(cx);
        let worn: Vec<(Id, String, _)> = self
            .worn
            .iter()
            .filter_map(|worn| {
                let tag = plop.tag(&worn.tag)?;
                let name = plain(&tag.name);
                let words = match worn.by_all {
                    true => name,
                    false => format!("{name}, on some"),
                };
                Some((tag.id, words, tag.color))
            })
            .collect();
        let is_worn = |tag: &Tag| self.worn.iter().any(|w| w.tag == tag.id && w.by_all);
        let offered = self.offered.iter().filter(|tag| !is_worn(tag));
        let offered: Vec<Tag> = offered.take(8).cloned().collect();
        let typed = self.words(cx);
        let has_name = |tag: &Tag| tag.name.to_lowercase() == typed.to_lowercase();
        let is_new = !typed.is_empty() && !plop.tags.iter().any(has_name);
        let pills: Vec<_> = worn
            .into_iter()
            .enumerate()
            .map(|(n, (id, words, tint))| {
                let dot = tag_dot(tint, true, 10., cx).into_any_element();
                let spoken = format!("Remove the tag {words}");
                removable(("worn", n), words, spoken, Some(dot), cx).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.change(vec![], vec![id], cx);
                    },
                ))
            })
            .collect();
        let chips: Vec<_> = offered
            .into_iter()
            .enumerate()
            .map(|(n, tag)| {
                let dot = tag_dot(tag.color, false, 10., cx).into_any_element();
                let id = tag.id;
                let name = plain(&tag.name);
                chip(("offered", n), name.clone(), false, Some(dot), cx)
                    .accessibility_label(format!("Add the tag {name}"))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.typed
                            .update(cx, |typed, cx| typed.set_value("", window, cx));
                        this.change(vec![id], vec![], cx);
                    }))
            })
            .collect();
        let field = Input::new(&self.typed)
            .aria_label("Add a tag")
            .min_h(em(38.))
            .bg(color(cx.colors().surface))
            .rounded(px(12.))
            .focus_ring(false);
        v_flex()
            .gap(px(10.))
            .when(!pills.is_empty(), |s| {
                s.child(reach(
                    "worn",
                    h_flex().flex_wrap().gap(px(8.)).children(pills),
                ))
            })
            .child(reach(
                "new tag",
                h_flex().child(
                    gpui::div()
                        .w_full()
                        .max_w(em(320.))
                        .child(ringed("tag-name", 12., field)),
                ),
            ))
            .when(is_new, |s| {
                s.child(soft(format!("Enter makes the tag “{typed}”."), cx))
            })
            .children(
                self.problem
                    .clone()
                    .map(|words| status_line(Tone::Bad, words, cx)),
            )
            .when(!chips.is_empty(), |s| {
                s.child(reach(
                    "offered",
                    h_flex().flex_wrap().gap(px(8.)).children(chips),
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::present::tests::id;

    #[test]
    fn tags_on_everything_come_first() {
        let tags = |tags: &[u8]| tags.iter().map(|tag| id(*tag)).collect::<Vec<_>>();
        let things = [tags(&[1, 2]), tags(&[2, 3]), tags(&[2])];
        let worn = worn_by(things.iter().map(Vec::as_slice));
        let worn: Vec<_> = worn.iter().map(|w| (w.tag, w.by_all)).collect();
        assert_eq!(worn, [(id(2), true), (id(1), false), (id(3), false)]);
    }
}
