//! What's above the library: its title, how it's shown, searching, and what's looked for.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Focusable as _, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, Size, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use gpui_component::input::Input;
use gpui_component::{FocusableExt as _, h_flex, v_flex};
use plop_core::{Command, Direction, Id, TagColor};

use super::{Items, Panel};
use crate::app::Plop;
use crate::library::filter::{KINDS, PERIODS, Part, kind_words, tag_name};
use crate::preferences::View;
use crate::present::Tone;
use crate::text::{self, count};
use crate::theme::{Colors as _, color, em};
use crate::ui::scroll::{reach, scroll};
use crate::ui::shelf::MARGIN;
use crate::ui::tagging::worn_by;
use crate::ui::widgets::{
    Push, big, chip, icon, plain_button, removable, ringed, soft, status_line, strong,
    symbol_button, symbol_switch, tag_dot, text_button,
};

/// A page with less room shows a symbol instead of words in its head.
const ROOMY: f32 = 620.;
/// With even less, the title has a line of its own.
const NARROW: f32 = 370.;
/// Tags the filters show before all of them are asked for.
const FEW_TAGS: usize = 16;
const LONGEST_NAME: usize = 32;

impl Items {
    pub(super) fn head(
        &mut self,
        room: Size<Pixels>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let width = f32::from(room.width) / cx.text_scale();
        let top = match self.selected.is_empty() && self.selecting.is_none() {
            true => self.title(width, cx),
            false => self.selection(cx),
        };
        let has_library = self.count() > 0 || !self.filter.is_empty() || self.panel.is_some();
        // The library keeps some room even in the smallest window.
        let most = room.height * 0.55;
        let panel = self.panel.map(|panel| {
            let content = match panel {
                Panel::Filters => self.filters(cx),
                Panel::Calendar => self.calendar(width, cx),
                Panel::Tags => self.tags_of_selected(cx),
            };
            div()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.panel = None;
                        this.focus.focus(window, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .child(scroll("panel", content).max_height(most))
        });
        let trouble = self.reading.problem.clone().filter(|_| self.count() > 0);
        v_flex()
            .px(px(MARGIN))
            .pt(px(24.))
            .pb(px(8.))
            .gap(px(12.))
            .child(top)
            .when(has_library, |s| s.child(self.search_row(width, cx)))
            .when(self.filter.has_parts() || self.has_words(), |s| {
                s.child(self.looked_for(cx))
            })
            .children(panel)
            .children(trouble.map(|words| {
                let again =
                    cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| this.try_again(cx));
                h_flex()
                    .justify_between()
                    .gap(px(12.))
                    .child(status_line(Tone::Bad, words, cx))
                    .child(plain_button("read-again", "Try again", cx).on_click(again))
            }))
    }

    fn has_words(&self) -> bool {
        !self.filter.text.trim().is_empty()
    }

    /// The page's title, and how it's shown.
    fn title(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let view = self.view(cx);
        let switch = |to: View, id, symbol, words, cx: &mut Context<Self>| {
            let change = cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                this.change_view(to, cx);
            });
            symbol_switch(id, symbol, words, view == to, cx).on_click(change)
        };
        let views = h_flex()
            .gap(px(4.))
            .child(switch(
                View::Tiles,
                "tiles",
                "layout-grid",
                "Show as tiles",
                cx,
            ))
            .child(switch(View::List, "list", "list", "Show as a list", cx))
            .child(switch(
                View::Gallery,
                "gallery",
                "image",
                "Show photos and videos only",
                cx,
            ));
        let open = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
            this.plop.update(cx, Plop::open_receive_folder);
        });
        const FOLDER: &str = "Open received files";
        let folder = match self.direction {
            Direction::Outgoing => None,
            Direction::Incoming if width >= ROOMY => {
                Some(plain_button("folder", FOLDER, cx).on_click(open))
            }
            Direction::Incoming => {
                Some(symbol_button("folder", "folder-open", FOLDER, cx).on_click(open))
            }
        };
        let title = big(self.label(), 26.);
        let row = h_flex().min_h(em(40.)).gap(px(12.));
        match width >= NARROW {
            true => row
                .child(title.flex_1().min_w_0().truncate())
                .child(views)
                .children(folder),
            false => v_flex()
                .gap(px(8.))
                .child(title)
                .child(row.child(views).children(folder)),
        }
    }

    pub(super) fn change_view(&mut self, to: View, cx: &mut Context<Self>) {
        let before = self.view(cx);
        if before == to {
            return;
        }
        self.plop
            .update(cx, |plop, cx| plop.change(cx, |p| p.view = to));
        // The gallery leaves out what the others show.
        if before == View::Gallery || to == View::Gallery {
            self.look_anew(cx);
        }
    }

    /// What can be done with everything that's selected.
    fn selection(&self, cx: &mut Context<Self>) -> Div {
        let act = |id,
                   symbol,
                   words: String,
                   cx: &mut Context<Self>,
                   act: fn(&mut Self, &mut Context<Self>)| {
            symbol_button(id, symbol, words, cx)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| act(this, cx)))
        };
        let is_ready = self.selecting.is_none();
        let all_favorites = self.all_selected(|item| item.favorite);
        let all_read = self.all_selected(|item| item.read);
        let (star, favorite) = match all_favorites {
            true => ("star-off", "Remove from favorites"),
            false => ("star", "Add to favorites"),
        };
        let (letter, read) = match all_read {
            true => ("mail", "Mark as new"),
            false => ("mail-open", "Mark as seen"),
        };
        let words = match is_ready {
            true => format!("{} selected", self.selected.len()),
            false => "Selecting…".to_owned(),
        };
        let clear = cx.listener(|this: &mut Self, _: &ClickEvent, window, cx| {
            this.clear_selection();
            this.focus.focus(window, cx);
            cx.notify();
        });
        h_flex()
            .min_h(em(40.))
            .gap(px(8.))
            .child(big(words, 26.).flex_1().min_w_0().truncate())
            .when(is_ready, |s| {
                let tags = cx.listener(|this: &mut Self, _: &ClickEvent, window, cx| {
                    match this.panel == Some(Panel::Tags) {
                        true => this.panel = None,
                        false => this.tag_selected(window, cx),
                    }
                    cx.notify();
                });
                let is_open = self.panel == Some(Panel::Tags);
                s.child(symbol_switch("tags", "tag", "Tags", is_open, cx).on_click(tags))
                    .child(act("favorite", star, favorite.into(), cx, |this, cx| {
                        let on = !this.all_selected(|item| item.favorite);
                        this.set_favorite(this.selected_ids(), on, cx);
                    }))
                    .when(self.direction == Direction::Incoming, |s| {
                        s.child(act("read", letter, read.into(), cx, |this, cx| {
                            let on = !this.all_selected(|item| item.read);
                            this.set_read(this.selected_ids(), on, cx);
                        }))
                    })
                    .child(act(
                        "remove",
                        "trash",
                        "Remove…".into(),
                        cx,
                        |this, cx| {
                            this.ask_to_remove_all(this.selected_ids(), cx);
                        },
                    ))
            })
            .child(plain_button("clear", "Clear", cx).on_click(clear))
    }

    fn tags_of_selected(&self, cx: &mut Context<Self>) -> Div {
        let known = self.selected.iter().filter_map(|id| self.known(id));
        let worn = worn_by(known);
        let items = self.selected_ids();
        self.tagging
            .update(cx, |tagging, cx| tagging.show(items, worn, cx));
        panel_card(cx).child(self.tagging.clone())
    }

    /// Opens the tags of what's selected, ready to type one.
    pub(super) fn tag_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = Some(Panel::Tags);
        self.tagging.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn selected_ids(&self) -> Vec<Id> {
        let is_over = |id: &&Id| !self.way.contains(id);
        let mut ids: Vec<Id> = self.selected.iter().filter(is_over).copied().collect();
        ids.sort();
        ids
    }

    /// Whether something is true for everything selected, as far as it was read.
    fn all_selected(&self, is: impl Fn(&plop_core::Item) -> bool) -> bool {
        let mut known = self
            .selected
            .iter()
            .filter_map(|id| self.known(id))
            .peekable();
        known.peek().is_some() && known.all(is)
    }

    pub(super) fn set_favorite(&mut self, items: Vec<Id>, on: bool, cx: &mut Context<Self>) {
        let command = Command::SetFavorite { items, on };
        self.plop
            .update(cx, |plop, cx| plop.run_and_tell(command, cx));
    }

    pub(super) fn set_read(&mut self, items: Vec<Id>, on: bool, cx: &mut Context<Self>) {
        let command = Command::SetRead { items, on };
        self.plop
            .update(cx, |plop, cx| plop.run_and_tell(command, cx));
    }

    fn search_row(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let p = cx.colors();
        let field = Input::new(&self.search)
            .aria_label(match self.direction {
                Direction::Incoming => "Search what you received",
                Direction::Outgoing => "Search what you sent",
            })
            .prefix(icon("search", p.muted, 16.))
            .cleanable(true)
            .min_h(em(40.))
            .bg(color(p.surface))
            .rounded(px(12.))
            .focus_ring(false);
        let parts = self.filter.parts().len();
        let panel = |panel: Panel, id, symbol, words: &str, cx: &mut Context<Self>| -> Push {
            let is_open = self.panel == Some(panel);
            let open = cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                this.open_panel(panel, cx);
            });
            match width >= ROOMY {
                true => chip(
                    id,
                    words.to_owned(),
                    is_open,
                    Some(icon(symbol, p.muted, 16.).into_any_element()),
                    cx,
                ),
                false => symbol_switch(id, symbol, words.to_owned(), is_open, cx),
            }
            .on_click(open)
        };
        let words = match parts {
            0 => "Filters".to_owned(),
            parts => format!("Filters ({parts})"),
        };
        h_flex()
            .gap(px(10.))
            .child(div().flex_1().min_w_0().child(ringed("search", 12., field)))
            .child(panel(Panel::Filters, "filters", "list-filter", &words, cx))
            .child(panel(
                Panel::Calendar,
                "calendar",
                "calendar-days",
                "Calendar",
                cx,
            ))
    }

    fn open_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.panel = (self.panel != Some(panel)).then_some(panel);
        if self.panel == Some(Panel::Filters) {
            let choices = self.plop.read(cx).read(|engine| engine.choices());
            cx.spawn(async move |this, cx| {
                // Without them, the filters only have no devices to offer.
                if let Ok(choices) = choices.await {
                    let _ = this.update(cx, |this, cx| {
                        this.choices = choices;
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn device_name(&self, id: &Id, cx: &App) -> String {
        let snapshot = self.plop.read(cx).snapshot.as_ref();
        let mut devices = snapshot.iter().flat_map(|s| &s.devices);
        let known = devices.find(|device| device.id == *id).map(|d| &d.name);
        let mut choices = self.choices.devices.iter();
        let name = known.or_else(|| choices.find(|d| d.id == *id).map(|d| &d.name));
        let name = name.map_or("Another device".to_owned(), |name| text::plain(name));
        text::shorten(&name, LONGEST_NAME)
    }

    fn part_words(&self, part: Part, cx: &App) -> String {
        match part {
            Part::Kind(kind) => kind_words(kind).to_owned(),
            Part::Device(id) => match self.direction {
                Direction::Incoming => format!("From {}", self.device_name(&id, cx)),
                Direction::Outgoing => format!("To {}", self.device_name(&id, cx)),
            },
            Part::Tag(id) => text::shorten(&tag_name(&id, &self.plop.read(cx).tags), LONGEST_NAME),
            Part::Untagged => "Without a tag".to_owned(),
            Part::Favorites => "Favorites".to_owned(),
            Part::Unread => "New".to_owned(),
            Part::Dates(dates) => dates.words(),
        }
    }

    pub(super) fn toggle_part(&mut self, part: Part, cx: &mut Context<Self>) {
        self.filter.toggle(part);
        self.look_anew(cx);
        cx.notify();
    }

    pub(super) fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = Default::default();
        self.typing = None;
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.focus.focus(window, cx);
        self.look_anew(cx);
        cx.notify();
    }

    /// How much was found, and each filter with a way to take it off.
    fn looked_for(&self, cx: &mut Context<Self>) -> Div {
        let found = match self.reading.is_new {
            true => "Searching…".to_owned(),
            false => match self.catalog.len() {
                0 => "Nothing found".to_owned(),
                many => format!("{} found", count(many, "thing", "things")),
            },
        };
        let found = div()
            .id("found")
            .debug_selector(|| "found".into())
            .role(gpui::Role::Status)
            .aria_label(found.clone())
            .child(strong(found));
        let parts = self.filter.parts().into_iter().enumerate();
        let parts: Vec<_> = parts
            .map(|(n, part)| {
                let words = self.part_words(part, cx);
                let spoken = format!("Remove the filter {words}");
                removable(("part", n), words, spoken, self.part_dot(part, cx), cx).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_part(part, cx)),
                )
            })
            .collect();
        let clear = cx.listener(|this: &mut Self, _: &ClickEvent, window, cx| {
            this.clear_filter(window, cx);
        });
        h_flex()
            .flex_wrap()
            .gap(px(8.))
            .child(found)
            .children(parts)
            .child(text_button("clear-all", "Clear all").on_click(clear))
    }

    fn part_dot(&self, part: Part, cx: &App) -> Option<AnyElement> {
        match part {
            Part::Tag(id) => {
                let tag = self.plop.read(cx).tag(&id)?;
                Some(tag_dot(tag.color, 10., cx).into_any_element())
            }
            _ => None,
        }
    }

    /// Everything the library can be narrowed down by.
    fn filters(&self, cx: &mut Context<Self>) -> Div {
        let plop = self.plop.read(cx);
        let tags: Vec<(Id, Option<TagColor>)> = plop
            .tags
            .iter()
            .filter(|tag| tag.count > 0 || self.filter.tags.contains(&tag.id))
            .map(|tag| (tag.id, tag.color))
            .collect();
        let few = match self.shows_all_tags {
            true => usize::MAX,
            false => FEW_TAGS,
        };
        let hidden = tags.len().saturating_sub(few);
        let chosen = |(_, (id, _)): &(usize, &(Id, _))| self.filter.tags.contains(id);
        let shown = tags.iter().enumerate();
        let shown = shown.filter(|tag| tag.0 < few || chosen(tag));
        let mut tag_parts: Vec<Part> = shown.map(|(_, (id, _))| Part::Tag(*id)).collect();
        if !tags.is_empty() {
            tag_parts.push(Part::Untagged);
        }
        let kinds = KINDS.map(|(kind, _)| Part::Kind(kind)).to_vec();
        let devices = self.choices.devices.iter().take(12);
        let devices: Vec<Part> = devices.map(|device| Part::Device(device.id)).collect();
        let mut others = vec![Part::Favorites];
        if self.direction == Direction::Incoming {
            others.push(Part::Unread);
        }
        let more = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
            this.shows_all_tags = true;
            cx.notify();
        });
        let from = match self.direction {
            Direction::Incoming => "From",
            Direction::Outgoing => "To",
        };
        panel_card(cx)
            .child(self.choice_row("Kind", kinds, cx))
            .child(self.choice_row("When", PERIODS.map(Part::Dates).to_vec(), cx))
            .when(!devices.is_empty(), |s| {
                s.child(self.choice_row(from, devices, cx))
            })
            .when(!tag_parts.is_empty(), |s| {
                s.child(
                    self.choice_row("Tags", tag_parts, cx)
                        .when(hidden > 0, |s| {
                            let words = format!("Show {hidden} more tags");
                            s.child(h_flex().child(text_button("more-tags", words).on_click(more)))
                        }),
                )
            })
            .child(self.choice_row("Only", others, cx))
    }

    fn choice_row(&self, name: &'static str, parts: Vec<Part>, cx: &mut Context<Self>) -> Div {
        let chips: Vec<_> = parts
            .into_iter()
            .enumerate()
            .map(|(n, part)| {
                let words = match part {
                    Part::Device(id) => self.device_name(&id, cx),
                    part => self.part_words(part, cx),
                };
                let is_on = self.filter.has(part);
                chip((name, n), words, is_on, self.part_dot(part, cx), cx).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_part(part, cx)),
                )
            })
            .collect();
        v_flex()
            .gap(px(8.))
            .child(soft(name, cx).font_weight(gpui::FontWeight::SEMIBOLD))
            .child(reach(
                name,
                h_flex().flex_wrap().gap(px(8.)).children(chips),
            ))
    }

    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.focus_handle(cx).focus(window, cx);
    }
}

/// What a panel's content is on.
pub(super) fn panel_card(cx: &App) -> Div {
    let p = cx.colors();
    v_flex()
        .p(px(16.))
        .gap(px(16.))
        .rounded(px(16.))
        .bg(color(p.surface))
        .border_1()
        .border_color(color(p.border))
}
