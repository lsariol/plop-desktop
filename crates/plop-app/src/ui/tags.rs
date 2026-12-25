//! The page with the account's tags: their names and colors, and which ones are offered first.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, px,
};
use gpui_component::{h_flex, v_flex};
use plop_core::{Command, Id, Tag, TagChange, TagColor};

use super::items::number;
use super::scroll::reach;
use super::widgets::{
    self, Choice, big, chip, icon, main_button, picker, plain_button, row, soft, tag_dot,
    text_button, title,
};
use crate::app::{Asking, Plop};
use crate::present::SHORT_NAME;
use crate::text::{count, plain, shorten};
use crate::theme::{Colors as _, color};

/// Tags listed at first, and how many more each time.
const TAGS_SHOWN: usize = 50;

pub const COLORS: [(Option<TagColor>, &str); 9] = [
    (None, "No color"),
    (Some(TagColor::Red), "Red"),
    (Some(TagColor::Orange), "Orange"),
    (Some(TagColor::Yellow), "Yellow"),
    (Some(TagColor::Green), "Green"),
    (Some(TagColor::Teal), "Teal"),
    (Some(TagColor::Blue), "Blue"),
    (Some(TagColor::Purple), "Purple"),
    (Some(TagColor::Pink), "Pink"),
];

pub struct Tags {
    plop: Entity<Plop>,
    /// The one that's being changed.
    open: Option<Id>,
    shown: usize,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl Tags {
    pub fn new(plop: Entity<Plop>, scroll: ScrollHandle, cx: &mut Context<Self>) -> Self {
        Self {
            _subscription: cx.observe(&plop, |_, _, cx| cx.notify()),
            plop,
            open: None,
            shown: TAGS_SHOWN,
            scroll,
        }
    }

    /// Closes the tag that's being changed, and answers whether there was one.
    pub fn close(&mut self, cx: &mut Context<Self>) -> bool {
        cx.notify();
        self.open.take().is_some()
    }

    fn change(&self, tag: Id, change: TagChange, cx: &mut Context<Self>) {
        let command = Command::ChangeTag { tag, change };
        self.plop
            .update(cx, |plop, cx| plop.run_and_tell(command, cx));
    }

    fn ask(&self, asking: Asking, cx: &mut Context<Self>) {
        self.plop.update(cx, |plop, cx| plop.ask(Some(asking), cx));
    }

    fn tag(&self, tag: &Tag, all: &[Tag], cx: &mut Context<Self>) -> AnyElement {
        let p = cx.colors();
        let id = tag.id;
        let is_open = self.open == Some(id);
        let name = plain(&tag.name);
        let things = match tag.count {
            0 => "Not used on this PC".to_owned(),
            things => count(things as usize, "thing", "things"),
        };
        let spoken = match tag.pinned {
            true => format!("{name}, {things}, pinned"),
            false => format!("{name}, {things}"),
        };
        let head = div()
            .id(("tag", number(&id)))
            .role(gpui::Role::Button)
            .aria_label(spoken)
            .aria_expanded(is_open)
            .tab_index(0)
            .cursor_pointer()
            .p(px(8.))
            .rounded(px(12.))
            .border_2()
            .border_color(gpui::transparent_black())
            .focus_visible(|s| s.border_color(color(p.accent)))
            .hover(|s| s.bg(color(p.surface)))
            .child(
                h_flex()
                    .gap(px(12.))
                    .child(tag_dot(tag.color, false, 14., cx))
                    .child(widgets::strong(name).flex_1().min_w_0().truncate())
                    .when(tag.pinned, |s| s.child(icon("pin", p.accent, 16.)))
                    .child(soft(things, cx).flex_none())
                    .child(icon(
                        if is_open {
                            "chevron-up"
                        } else {
                            "chevron-down"
                        },
                        p.muted,
                        16.,
                    )),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.open = (this.open != Some(id)).then_some(id);
                cx.notify();
            }));
        let entry = v_flex()
            .border_t_1()
            .border_color(color(p.border))
            .py(px(4.))
            .child(reach(("tag row", number(&id)), head))
            .when(is_open, |s| s.child(self.changes(tag, all, cx)));
        entry.into_any_element()
    }

    /// Everything that can be changed about a tag.
    fn changes(&self, tag: &Tag, all: &[Tag], cx: &mut Context<Self>) -> AnyElement {
        let id = tag.id;
        let colors = COLORS.into_iter().enumerate().map(|(n, (tint, name))| {
            let dot = tag_dot(tint, tag.color == tint, 12., cx).into_any_element();
            chip(
                ("color", n),
                name.to_owned(),
                tag.color == tint,
                Some(dot),
                cx,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.change(id, TagChange::Color(tint), cx);
            }))
        });
        let colors: Vec<_> = colors.collect();
        let (pin, pinned) = match tag.pinned {
            true => ("Unpin", false),
            false => ("Pin", true),
        };
        let others = all.iter().filter(|other| other.id != id);
        let others: Vec<Choice<Id>> = others
            .map(|other| Choice {
                value: other.id,
                words: shorten(&plain(&other.name), SHORT_NAME),
                is_chosen: false,
            })
            .collect();
        let merge = (!others.is_empty()).then(|| {
            let this = cx.entity();
            picker(
                "merge",
                "Other tag",
                "Merge with another tag".to_owned(),
                others,
                move |into, cx| {
                    let merging = Asking::MergeTag { tag: id, into };
                    this.update(cx, |this, cx| this.ask(merging, cx));
                },
                cx,
            )
        });
        let buttons = h_flex()
            .flex_wrap()
            .gap(px(8.))
            .child(plain_button("rename-tag", "Rename", cx).on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.ask(Asking::RenameTag(id), cx)),
            ))
            .child(plain_button("pin-tag", pin, cx).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.change(id, TagChange::Pinned(pinned), cx);
                },
            )))
            .children(merge)
            .child(plain_button("delete-tag", "Delete", cx).on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.ask(Asking::DeleteTag(id), cx)),
            ));
        v_flex()
            .px(px(8.))
            .pt(px(8.))
            .pb(px(16.))
            .gap(px(14.))
            .child(reach(
                "colors",
                h_flex().flex_wrap().gap(px(8.)).children(colors),
            ))
            .child(reach("tag buttons", buttons))
            .into_any_element()
    }
}

/// A button that asks for the name of a new tag.
fn new_tag(plop: &Entity<Plop>, id: &'static str) -> widgets::Push {
    let plop = plop.clone();
    main_button(id, "New tag").on_click(move |_, _, cx: &mut App| {
        plop.update(cx, |plop, cx| plop.ask(Some(Asking::NewTag), cx));
    })
}

impl Render for Tags {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tags = self.plop.read(cx).tags.clone();
        let hidden = tags.len().saturating_sub(self.shown);
        let shown = tags.iter().take(self.shown);
        let rows: Vec<_> = shown.map(|tag| self.tag(tag, &tags, cx)).collect();
        let content = match tags.is_empty() {
            true => v_flex()
                .py(px(60.))
                .items_center()
                .text_center()
                .gap(px(16.))
                .child(big("No tags yet", 20.))
                .child(soft(
                    "Tags help you find things again. They're the same on all your devices.",
                    cx,
                ))
                .child(new_tag(&self.plop, "first-tag")),
            false => v_flex()
                .child(title("Tags", Some(new_tag(&self.plop, "new-tag"))))
                .child(
                    soft(
                        "They're the same on all your devices. Pinned ones are offered first.",
                        cx,
                    )
                    .pt(px(6.))
                    .pb(px(18.)),
                )
                .children(rows)
                .when(hidden > 0, |s| {
                    let words = format!("Show {} more", hidden.min(TAGS_SHOWN));
                    let more = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
                        this.shown += TAGS_SHOWN;
                        cx.notify();
                    });
                    s.child(
                        row(cx)
                            .child(h_flex().child(text_button("more-tags", words).on_click(more))),
                    )
                }),
        };
        widgets::page("tags", &self.scroll, content)
    }
}
