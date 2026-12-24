//! The pages with what arrived and with what was sent: a library of tiles or lines, and one thing
//! by itself with everything about it.

use std::collections::HashSet;
use std::ops::RangeInclusive;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, ClickEvent, Context, DismissEvent, Div, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement as _, Pixels, Point, Render, ScrollHandle, Size, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, anchored, container_query, deferred, div, point, px,
    relative,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use plop_core::{Command, Direction, Id, Transfer};

use super::scroll::reach;
use super::shelf::{GAP, MARGIN, Placed, Row, Shelf, Step};
use super::tile::{self, Marks};
use super::widgets::{
    big, logo, main_button, pill, plain_button, row, soft, state, strong, symbol_button,
    symbol_switch,
};
use crate::app::{Page, Plop};
use crate::library::{self, Group, Thing};
use crate::preferences::View;
use crate::present::{self, Card, Offer, Part, Pasted, Tone};
use crate::text;
use crate::theme::{Colors as _, color};
use crate::thumbnails::{Look, Thumbnails};

/// Drawn above and below what's in sight, so its pictures are there before it scrolls in.
const AHEAD: f32 = 400.;
/// A page with less room shows a symbol instead of words in its head.
const ROOMY: f32 = 460.;

pub struct Items {
    plop: Entity<Plop>,
    direction: Direction,
    thumbnails: Entity<Thumbnails>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// Places in the snapshot's transfers, in the order they're listed.
    order: Vec<usize>,
    groups: Vec<Group>,
    /// The day the groups were named on.
    named_on: Option<Date>,
    shelf: Shelf,
    /// The first thing in sight, and how much of its row is above.
    held: Option<(Id, f32)>,
    /// Where the keyboard is.
    current: Option<Id>,
    /// Where selecting several began.
    anchor: Option<Id>,
    selected: HashSet<Id>,
    /// Shown by itself.
    open: Option<Id>,
    menu: Option<Menu>,
    unfolded: HashSet<Id>,
    _subscriptions: Vec<Subscription>,
}

struct Menu {
    menu: Entity<PopupMenu>,
    at: Point<Pixels>,
    _closed: Subscription,
}

fn now() -> i64 {
    Timestamp::now().as_second()
}

fn today() -> Date {
    Timestamp::now()
        .to_zoned_datetime(TimeZone::system())
        .date()
}

impl Items {
    pub fn new(
        plop: Entity<Plop>,
        thumbnails: Entity<Thumbnails>,
        direction: Direction,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&plop, |this, _, cx| {
                this.arrange(cx);
                cx.notify();
            }),
            cx.observe(&thumbnails, |_, _, cx| cx.notify()),
        ];
        let mut items = Self {
            plop,
            direction,
            thumbnails,
            focus: cx.focus_handle().tab_stop(true),
            scroll: ScrollHandle::new(),
            order: Vec::new(),
            groups: Vec::new(),
            named_on: None,
            shelf: Shelf::default(),
            held: None,
            current: None,
            anchor: None,
            selected: HashSet::new(),
            open: None,
            menu: None,
            unfolded: HashSet::new(),
            _subscriptions: subscriptions,
        };
        items.arrange(cx);
        items
    }

    fn arrange(&mut self, cx: &gpui::App) {
        let snapshot = self.plop.read(cx).snapshot.as_ref();
        let transfers = snapshot.map_or(&[][..], |snapshot| &snapshot.transfers);
        let zone = TimeZone::system();
        (self.order, self.groups) = library::arrange(transfers, self.direction, now(), &zone);
        self.named_on = Some(today());
        let there: HashSet<Id> = self.order.iter().map(|at| transfers[*at].id).collect();
        self.selected.retain(|id| there.contains(id));
        for one in [&mut self.current, &mut self.anchor, &mut self.open] {
            *one = one.filter(|id| there.contains(id));
        }
    }

    fn transfer<'a>(&self, index: usize, cx: &'a gpui::App) -> Option<&'a Transfer> {
        let transfers = &self.plop.read(cx).snapshot.as_ref()?.transfers;
        transfers.get(*self.order.get(index)?)
    }

    fn id_of(&self, index: usize, cx: &gpui::App) -> Option<Id> {
        self.transfer(index, cx).map(|transfer| transfer.id)
    }

    fn index_of(&self, id: &Id, cx: &gpui::App) -> Option<usize> {
        let transfers = &self.plop.read(cx).snapshot.as_ref()?.transfers;
        let mut order = self.order.iter();
        order.position(|at| transfers.get(*at).is_some_and(|t| t.id == *id))
    }

    fn card(&self, transfer: &Transfer, cx: &gpui::App) -> Card {
        let plop = self.plop.read(cx);
        let unfolded = self.unfolded.contains(&transfer.id);
        match (&plop.snapshot, self.direction) {
            (Some(snapshot), Direction::Outgoing) => {
                let folder = plop.profile.pasted();
                let pasted = Pasted {
                    folder: &folder,
                    kept: &plop.outbox.pictures,
                };
                let zone = TimeZone::system();
                present::sent_card(transfer, snapshot, unfolded, pasted, now(), &zone)
            }
            _ => present::received_card(transfer, unfolded),
        }
    }

    // Moving around

    fn top(&self) -> f32 {
        -f32::from(self.scroll.offset().y)
    }

    fn scroll_to(&self, top: f32) {
        self.scroll.set_offset(point(px(0.), px(-top.max(0.))));
    }

    /// Lays everything out for this much room, with the same thing at the top as before.
    fn fit(&mut self, room: Size<Pixels>, view: View, cx: &gpui::App) {
        let page = f32::from(room.height);
        let shelf = Shelf::new(&self.groups, view, room.width.into());
        if shelf != self.shelf {
            self.shelf = shelf;
            if self.top() > 0.
                && let Some((id, above)) = self.held
                && let Some(index) = self.index_of(&id, cx)
                && let Some(row) = self.shelf.row_of(index)
            {
                self.scroll_to(row.top + above.min(row.height));
            }
        }
        let most = (self.shelf.height - page).max(0.);
        if self.top() > most {
            self.scroll_to(most);
        }
        let top = self.top();
        let rows = &self.shelf.rows[self.shelf.within(top, top + page)];
        self.held = rows.iter().find_map(|row| match row.row {
            Row::Things(first, _) => Some((self.id_of(first, cx)?, top - row.top)),
            Row::Title(..) => None,
        });
    }

    /// Scrolls until a thing is in sight, with some room around it.
    fn reveal(&self, index: usize) {
        const TITLE: f32 = 52.;
        let Some(row) = self.shelf.row_of(index) else {
            return;
        };
        let page = f32::from(self.scroll.bounds().size.height);
        let (above, below) = (row.top - TITLE, row.top + row.height + GAP);
        if above < self.top() {
            self.scroll_to(above);
        } else if below > self.top() + page {
            self.scroll_to(below - page);
        }
    }

    fn select(&mut self, indexes: RangeInclusive<usize>, cx: &gpui::App) {
        self.selected = indexes.filter_map(|index| self.id_of(index, cx)).collect();
    }

    /// Selects everything from where selecting began, or from `start`, to `index`.
    fn select_to(&mut self, index: usize, start: usize, cx: &gpui::App) {
        let from = self.anchor.and_then(|id| self.index_of(&id, cx));
        let from = from.unwrap_or(start);
        self.anchor = self.id_of(from, cx);
        self.select(from.min(index)..=from.max(index), cx);
    }

    fn toggle(&mut self, id: Id) {
        if !self.selected.remove(&id) {
            self.selected.insert(id);
        }
        self.anchor = Some(id);
    }

    fn press(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let held = event.keystroke.modifiers;
        if held.alt || held.platform || self.order.is_empty() {
            return;
        }
        let step = match event.keystroke.key.as_str() {
            "left" => Some(Step::Left),
            "right" => Some(Step::Right),
            "up" => Some(Step::Up),
            "down" => Some(Step::Down),
            "pageup" => Some(Step::PageUp),
            "pagedown" => Some(Step::PageDown),
            "home" => Some(Step::First),
            "end" => Some(Step::Last),
            _ => None,
        };
        let here = self.current.and_then(|id| self.index_of(&id, cx));
        let here = here.unwrap_or(0);
        let Some(id) = self.id_of(here, cx) else {
            return;
        };
        if let Some(step) = step {
            let page = f32::from(self.scroll.bounds().size.height);
            let there = self.shelf.step(here, step, page);
            if held.shift {
                self.select_to(there, here, cx);
            }
            self.current = self.id_of(there, cx);
            self.reveal(there);
        } else {
            match event.keystroke.key.as_str() {
                "enter" => self.show(id, window, cx),
                "space" => self.toggle(id),
                "a" if held.control => self.select(0..=self.order.len() - 1, cx),
                "escape" if !self.selected.is_empty() => self.clear_selection(),
                "menu" => self.open_menu(id, None, window, cx),
                "f10" if held.shift => self.open_menu(id, None, window, cx),
                _ => return,
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn click(&mut self, id: Id, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let held = event.modifiers();
        let index = self.index_of(&id, cx);
        match index {
            Some(index) if held.shift => self.select_to(index, index, cx),
            _ if held.control => self.toggle(id),
            _ => self.show(id, window, cx),
        }
        self.current = Some(id);
        cx.notify();
    }

    fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    /// Shows one thing by itself.
    fn show(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        (self.current, self.open) = (Some(id), Some(id));
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    // What can be done with a thing

    /// Opens a thing's menu, at the mouse or on the thing itself.
    fn open_menu(
        &mut self,
        id: Id,
        at: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.index_of(&id, cx) else {
            return;
        };
        let Some(card) = self.transfer(index, cx).map(|t| self.card(t, cx)) else {
            return;
        };
        self.current = Some(id);
        let at = at.unwrap_or_else(|| self.place_for_menu(index));
        let this = cx.entity();
        let menu = PopupMenu::build(window, cx, |menu, _, _| {
            let details = menu_item("Details", &this, move |this, window, cx| {
                this.show(id, window, cx);
            });
            card.offers.iter().fold(menu.item(details), |menu, offer| {
                let (words, offer) = (offer_words(offer, &card), offer.clone());
                menu.item(menu_item(words, &this, move |this, _, cx| {
                    this.take(id, &offer, cx);
                }))
            })
        });
        let closed = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.menu = None;
            this.focus.focus(window, cx);
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.menu = Some(Menu {
            menu,
            at,
            _closed: closed,
        });
        cx.notify();
    }

    fn place_for_menu(&self, index: usize) -> Point<Pixels> {
        let origin = self.scroll.bounds().origin;
        let Some(Placed {
            top,
            height,
            row: Row::Things(first, _),
        }) = self.shelf.row_of(index)
        else {
            return origin;
        };
        let left = MARGIN + (index - first) as f32 * (self.shelf.width + GAP) + 24.;
        origin + point(px(left), px(top - self.top() + height.min(72.) - 24.))
    }

    /// Does what an offer says.
    fn take(&mut self, id: Id, offer: &Offer, cx: &mut Context<Self>) {
        self.plop.update(cx, |plop, cx| {
            let transfer = plop
                .snapshot
                .as_ref()
                .and_then(|s| s.transfers.iter().find(|t| t.id == id).cloned());
            match (offer, transfer) {
                (Offer::OpenLink(link), _) => cx.open_url(link),
                (Offer::Copy(part), Some(transfer)) => plop.copy(&transfer, *part, cx),
                (Offer::OpenFolder, Some(transfer)) => plop.open_folder_of(&transfer, cx),
                (Offer::TryAgain, _) => plop.run_and_tell(Command::Retry { transfer: id }, cx),
                (Offer::Decline, _) => plop.run_and_tell(Command::Decline { transfer: id }, cx),
                (Offer::Cancel, _) => plop.run_and_tell(Command::Cancel { transfer: id }, cx),
                (Offer::SendAgain, _) => plop.send_again(id, cx),
                (Offer::Copy(_) | Offer::OpenFolder, None) => {}
            }
        });
    }

    // Drawing

    /// What's in `rows`, with its place in the list.
    fn things_in(&self, rows: &[Placed], cx: &gpui::App) -> Vec<(usize, Thing)> {
        let (now, zone) = (now(), TimeZone::system());
        let things = rows.iter().flat_map(|row| match row.row {
            Row::Things(first, end) => first..end,
            Row::Title(..) => 0..0,
        });
        things
            .filter_map(|index| {
                let transfer = self.transfer(index, cx)?;
                let card = self.card(transfer, cx);
                Some((index, library::thing(transfer, card, now, &zone)))
            })
            .collect()
    }

    /// What's known of the files that `things` show. The rest is asked for.
    fn looks_of(
        &self,
        things: &[(usize, Thing)],
        view: View,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Vec<Vec<Option<Look>>> {
        let width = self.shelf.width;
        self.thumbnails.update(cx, |thumbnails, _| {
            thumbnails.begin();
            let looks = things.iter().map(|(_, thing)| {
                let wanted = match view {
                    View::Tiles => tile::wanted_by_tile(thing, width),
                    View::List => tile::wanted_by_line(thing),
                };
                let looks = wanted
                    .into_iter()
                    .map(|(shot, side)| thumbnails.look(&shot.file, (side * scale).ceil() as u32));
                looks.collect()
            });
            let looks = looks.collect();
            thumbnails.finish();
            looks
        })
    }

    /// The part of the library that's in sight.
    fn library(
        &mut self,
        room: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self.plop.read(cx).preferences.view;
        self.fit(room, view, cx);
        let has_focus = self.focus.is_focused(window) && window.last_input_was_keyboard();
        if has_focus && self.current.is_none() {
            self.current = self.held.map(|(id, _)| id);
        }
        let (top, bottom) = (self.top(), self.top() + f32::from(room.height));
        let rows = self.shelf.within(top - AHEAD, bottom + AHEAD);
        let rows = self.shelf.rows[rows].to_vec();
        let things = self.things_in(&rows, cx);
        let looks = self.looks_of(&things, view, window.scale_factor(), cx);
        let mut things = things.into_iter().zip(looks);
        let mut drawn: Vec<AnyElement> = Vec::new();
        for placed in rows {
            let place = div()
                .absolute()
                .top(px(placed.top))
                .h(px(placed.height))
                .left(px(MARGIN))
                .right(px(MARGIN))
                .flex();
            let place = match placed.row {
                Row::Title(group, _) => {
                    let title = self.groups[group].title.clone();
                    place.items_center().child(strong(title))
                }
                Row::Things(first, end) => {
                    let row: Vec<_> = things.by_ref().take(end - first).collect();
                    place.gap(px(GAP)).children(
                        row.iter()
                            .map(|((index, thing), looks)| {
                                self.thing(*index, thing, looks, view, has_focus, cx)
                            })
                            .collect::<Vec<_>>(),
                    )
                }
            };
            drawn.push(place.into_any_element());
        }
        let menu = self.menu.as_ref().map(|open| {
            // The menu has no edge of its own that shows in a contrast theme.
            let menu = div()
                .border_1()
                .border_color(color(cx.colors().border))
                .rounded(px(13.))
                .child(open.menu.clone());
            deferred(
                anchored()
                    .position(open.at)
                    .snap_to_window_with_margin(px(8.))
                    .child(menu),
            )
        });
        let label = match self.direction {
            Direction::Incoming => "Received",
            Direction::Outgoing => "Sent",
        };
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id(label)
                    .role(gpui::Role::ListBox)
                    .aria_label(label)
                    .aria_size_of_set(self.order.len())
                    .track_focus(&self.focus)
                    .size_full()
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .on_key_down(cx.listener(Self::press))
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(self.shelf.height))
                            .children(drawn),
                    ),
            )
            .vertical_scrollbar(&self.scroll)
            .children(menu)
            .into_any_element()
    }

    /// A tile or a line that answers to the mouse and to screen readers.
    fn thing(
        &self,
        index: usize,
        thing: &Thing,
        looks: &[Option<Look>],
        view: View,
        has_focus: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = thing.id;
        let is_current = self.current == Some(id);
        let is_selected = self.selected.contains(&id);
        let copied = self.plop.read(cx).copied;
        let marks = Marks {
            has_focus: has_focus && is_current,
            is_selected,
            is_copied: copied.is_some_and(|(copied, _)| copied == id),
        };
        let look = match view {
            View::Tiles => tile::tile(thing, self.shelf.width, looks, marks, cx),
            View::List => tile::line(thing, looks.first().and_then(Option::as_ref), marks, cx),
        };
        div()
            .id(("thing", number(&id)))
            .role(gpui::Role::ListBoxOption)
            .aria_label(thing.spoken.clone())
            .aria_selected(is_selected)
            .aria_position_in_set(index + 1)
            .aria_size_of_set(self.order.len())
            .when(is_current, |s| s.aria_active_descendant())
            .w(px(self.shelf.width))
            .h_full()
            .flex_none()
            .cursor_pointer()
            .child(look)
            .on_click(cx.listener(move |this, event, window, cx| this.click(id, event, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_menu(id, Some(event.position), window, cx);
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }

    /// The page's title, and how it's shown.
    fn head(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let view = self.plop.read(cx).preferences.view;
        let switch = |to: View, id, symbol, words, cx: &mut Context<Self>| {
            let change = cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                let plop = &this.plop;
                plop.update(cx, |plop, cx| plop.change(cx, |p| p.view = to));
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
            .child(switch(View::List, "list", "list", "Show as a list", cx));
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
        let title = match (self.selected.len(), self.direction) {
            (0, Direction::Incoming) => "Received".to_owned(),
            (0, Direction::Outgoing) => "Sent".to_owned(),
            (selected, _) => format!("{selected} selected"),
        };
        let clear = (!self.selected.is_empty()).then(|| {
            plain_button("clear", "Clear", cx).on_click(cx.listener(|this, _, window, cx| {
                this.clear_selection();
                this.focus.focus(window, cx);
                cx.notify();
            }))
        });
        h_flex()
            .px(px(MARGIN))
            .pt(px(24.))
            .pb(px(8.))
            .min_h(px(72.))
            .gap(px(12.))
            .child(big(title, 26.).flex_1().min_w_0().truncate())
            .when(!self.order.is_empty(), |s| s.child(views))
            .children(clear.or(folder))
    }

    /// One thing by itself.
    fn details(&self, transfer: &Transfer, cx: &mut Context<Self>) -> AnyElement {
        let card = self.card(transfer, cx);
        let back = plain_button("back", "Back", cx)
            .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx)));
        let content = v_flex()
            .gap(px(20.))
            .child(reach("back row", h_flex().child(back)))
            .child(self.row(&card, now(), &TimeZone::system(), cx));
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.go_back(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(super::widgets::page("details", content))
            .into_any_element()
    }

    fn row(&self, item: &Card, now: i64, zone: &TimeZone, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.colors();
        let id = item.id;
        let (tone, words) = item.state.clone();
        let state = state(tone, words, cx)
            .when(item.progress.is_some() && tone == Tone::Calm, |s| {
                s.text_color(color(p.text))
            });
        let mut detail = item.peer.clone();
        if !item.files.is_empty() {
            detail += &format!(", {}", text::size(item.bytes));
        }
        detail += &format!(", {}", text::when_in_sentence(item.at, now, zone));
        row(cx)
            .child(
                h_flex()
                    .gap(px(16.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(strong(item.name.clone()).truncate())
                            .child(soft(detail, cx).line_clamp(2)),
                    )
                    .child(state),
            )
            .children(
                item.progress
                    .map(|done| progress(self.direction, &id, done, cx)),
            )
            .children(item.why.clone().map(|why| soft(why, cx)))
            .children(
                item.text
                    .as_ref()
                    .map(|words| div().line_height(px(22.)).child(words.clone())),
            )
            .when(item.is_cut, |s| {
                let words = match item.offers.contains(&Offer::Copy(Part::Text)) {
                    true => "This is only the beginning. Copy takes the whole message.",
                    false => "This is only the beginning.",
                };
                s.child(soft(words, cx))
            })
            .when_some(item.folded, |s, folded| {
                let words = if folded { "Show all" } else { "Show less" };
                let fold = plain_button(("fold", number(&id)), words, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if !this.unfolded.remove(&id) {
                            this.unfolded.insert(id);
                        }
                        cx.notify();
                    },
                ));
                s.child(reach(("fold row", number(&id)), h_flex().child(fold)))
            })
            .when(item.files.len() > 1, |s| s.child(files(item, cx)))
            .when(!item.tags.is_empty(), |s| s.child(tags(&item.tags, cx)))
            .when(!item.offers.is_empty(), |s| {
                let offers = item.offers.iter().enumerate();
                s.child(reach(
                    ("offers", number(&id)),
                    h_flex().flex_wrap().gap(px(8.)).children(
                        offers.map(|(n, offer)| self.offer(id, n, offer.clone(), item, cx)),
                    ),
                ))
            })
            .into_any_element()
    }

    fn offer(
        &self,
        id: Id,
        n: usize,
        offer: Offer,
        item: &Card,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let words = match &offer {
            Offer::Copy(part) if self.plop.read(cx).copied == Some((id, *part)) => "Copied",
            offer => offer_words(offer, item),
        };
        let key = number(&id) * 8 + n;
        plain_button(("offer", key), words, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.take(id, &offer, cx)))
    }
}

fn menu_item(
    words: &'static str,
    items: &Entity<Items>,
    act: impl Fn(&mut Items, &mut Window, &mut Context<Items>) + 'static,
) -> PopupMenuItem {
    let items = items.downgrade();
    PopupMenuItem::new(words).on_click(move |_, window, cx| {
        let _ = items.update(cx, |items, cx| act(items, window, cx));
    })
}

fn offer_words(offer: &Offer, item: &Card) -> &'static str {
    match offer {
        Offer::OpenLink(_) => "Open link",
        Offer::Copy(part) => {
            let copies = item.offers.iter().filter(|o| matches!(o, Offer::Copy(_)));
            let files = item.files.len() + item.more_files;
            present::copy_words(*part, files, copies.count() == 1)
        }
        Offer::OpenFolder => "Open folder",
        Offer::TryAgain => "Try again",
        Offer::Decline => "Don't receive",
        Offer::Cancel => "Cancel",
        Offer::SendAgain => "Send again",
    }
}

/// A part of a transfer's ID, for the names of the elements that belong to it.
fn number(id: &Id) -> usize {
    let [a, b, c, d, e, f, ..] = id.0;
    usize::from_be_bytes([0, 0, a, b, c, d, e, f])
}

/// How much has moved, from 0 to 1.
fn progress(direction: Direction, id: &Id, done: f32, cx: &gpui::App) -> impl IntoElement + use<> {
    let p = cx.colors();
    let label = match direction {
        Direction::Incoming => "Arrived so far",
        Direction::Outgoing => "Sent so far",
    };
    div()
        .id(("progress", number(id)))
        .role(gpui::Role::ProgressIndicator)
        .aria_label(label)
        .aria_min_numeric_value(0.)
        .aria_max_numeric_value(100.)
        .aria_numeric_value(f64::from(done * 100.))
        .h(px(6.))
        .rounded_full()
        .bg(color(p.track))
        // A contrast theme has no color of its own for the track.
        .when(p.track == p.background, |s| {
            s.border_1().border_color(color(p.border))
        })
        .child(
            div()
                .h_full()
                .w(relative(done))
                .rounded_full()
                .bg(color(p.primary)),
        )
}

fn files(item: &Card, cx: &gpui::App) -> impl IntoElement + use<> {
    v_flex()
        .gap(px(4.))
        .children(item.files.iter().map(|(name, size)| {
            h_flex()
                .gap(px(12.))
                .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                .child(soft(size.clone(), cx).flex_none())
        }))
        .when(item.more_files > 0, |s| {
            s.child(soft(format!("and {} more", item.more_files), cx))
        })
}

fn tags(tags: &[String], cx: &gpui::App) -> impl IntoElement + use<> {
    h_flex()
        .flex_wrap()
        .gap(px(6.))
        .children(tags.iter().map(|tag| pill(tag.clone(), cx)))
}

/// What the page says and offers while there's nothing on it.
fn nothing(plop: &Entity<Plop>, direction: Direction, cx: &gpui::App) -> AnyElement {
    let (words, more) = match direction {
        Direction::Incoming => (
            "Nothing here yet",
            "Messages, photos and files you send to this PC show up here.",
        ),
        Direction::Outgoing => (
            "Nothing sent yet",
            "What you send from this PC shows up here, with how it's going.",
        ),
    };
    let plop = plop.clone();
    v_flex()
        .py(px(70.))
        .items_center()
        .gap(px(16.))
        .child(logo(112, cx))
        .child(big(words, 20.))
        .child(soft(more, cx).text_center())
        .when(direction == Direction::Outgoing, |s| {
            s.child(
                main_button("start", "Send something").on_click(move |_, _, cx| {
                    plop.update(cx, |plop, cx| plop.go_to(Page::Send, cx));
                }),
            )
        })
        .into_any_element()
}

impl Render for Items {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.named_on != Some(today()) {
            self.arrange(cx);
        }
        let open = self.open.and_then(|id| self.index_of(&id, cx));
        if let Some(transfer) = open.and_then(|index| self.transfer(index, cx)).cloned() {
            return self.details(&transfer, cx);
        }
        let this = cx.entity();
        container_query(move |room, _, cx| {
            let head = this.update(cx, |this, cx| this.head(room.width.into(), cx));
            let is_empty = this.read(cx).order.is_empty();
            let content = if is_empty {
                let items = this.read(cx);
                nothing(&items.plop, items.direction, cx)
            } else {
                container_query(move |room, window, cx| {
                    this.update(cx, |this, cx| this.library(room, window, cx))
                })
                .into_any_element()
            };
            v_flex()
                .size_full()
                .child(head)
                .child(div().flex_1().min_h_0().child(content))
        })
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext, size};
    use gpui_component::Root;

    use super::super::tests::{press, start};
    use super::*;
    use crate::demo;

    /// Received things as tiles, three beside each other: six today, then those of other days.
    fn library(cx: &mut TestAppContext) -> (Entity<Items>, VisualTestContext) {
        let plop = cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::refresh(cx);
            start(cx)
        });
        let mut items = None;
        let window = cx.open_window(size(px(680.), px(700.)), |window, cx| {
            let thumbnails = Thumbnails::new(cx);
            let page = cx.new(|cx| Items::new(plop.clone(), thumbnails, Direction::Incoming, cx));
            items = Some(page.clone());
            Root::new(page, window, cx)
        });
        plop.update(cx, |plop, cx| demo::show("received", plop, cx));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        // "Tiles", "List", "Open received files", and then the library.
        cx.update(|window, cx| window.focus_next(cx));
        press("tab tab tab", &mut cx);
        (items.unwrap(), cx)
    }

    /// Where the keyboard is, and what's selected.
    fn state_of(items: &Entity<Items>, cx: &mut VisualTestContext) -> (Option<usize>, Vec<usize>) {
        items.read_with(cx, |items, cx| {
            let index = |id| items.index_of(id, cx).unwrap();
            let mut selected: Vec<_> = items.selected.iter().map(index).collect();
            selected.sort();
            (items.current.as_ref().map(index), selected)
        })
    }

    #[gpui::test]
    fn keys_move_and_select(cx: &mut TestAppContext) {
        let (items, mut cx) = library(cx);
        let cx = &mut cx;
        let count = items.read_with(cx, |items, _| items.order.len());
        press("right down", cx);
        assert_eq!(state_of(&items, cx), (Some(4), vec![]));
        press("shift-left shift-up", cx);
        assert_eq!(state_of(&items, cx), (Some(0), vec![0, 1, 2, 3, 4]));
        press("shift-right", cx);
        assert_eq!(state_of(&items, cx).1, [1, 2, 3, 4]);
        press("escape space", cx);
        assert_eq!(state_of(&items, cx), (Some(1), vec![1]));
        press("ctrl-a", cx);
        assert_eq!(state_of(&items, cx).1.len(), count);
        press("end", cx);
        assert_eq!(state_of(&items, cx).0, Some(count - 1));
        assert!(items.read_with(cx, |items, _| items.top()) > 0.);
        press("home", cx);
        assert_eq!(state_of(&items, cx).0, Some(0));
        assert_eq!(items.read_with(cx, |items, _| items.top()), 0.);
    }

    #[gpui::test]
    fn enter_opens_and_the_menu_gives_the_keyboard_back(cx: &mut TestAppContext) {
        let (items, mut cx) = library(cx);
        let cx = &mut cx;
        press("right enter", cx);
        assert!(items.read_with(cx, |items, _| items.open.is_some()));
        press("escape right", cx);
        assert!(items.read_with(cx, |items, _| items.open.is_none()));
        assert_eq!(state_of(&items, cx).0, Some(2));
        press("shift-f10", cx);
        assert!(items.read_with(cx, |items, _| items.menu.is_some()));
        press("escape right", cx);
        assert!(items.read_with(cx, |items, _| items.menu.is_none()));
        assert_eq!(state_of(&items, cx).0, Some(3));
    }

    #[gpui::test]
    fn the_mouse_selects_with_ctrl_and_shift(cx: &mut TestAppContext) {
        let (items, mut cx) = library(cx);
        let cx = &mut cx;
        let click = |index: usize, held: Modifiers, cx: &mut VisualTestContext| {
            let at = items.read_with(cx, |items, _| items.place_for_menu(index));
            cx.simulate_click(at, held);
            cx.run_until_parked();
        };
        let (ctrl, shift) = (Modifiers::control(), Modifiers::shift());
        click(1, ctrl, cx);
        click(4, ctrl, cx);
        assert_eq!(state_of(&items, cx), (Some(4), vec![1, 4]));
        click(2, shift, cx);
        assert_eq!(state_of(&items, cx).1, [2, 3, 4]);
        click(3, ctrl, cx);
        assert_eq!(state_of(&items, cx).1, [2, 4]);
        click(0, Modifiers::none(), cx);
        assert!(items.read_with(cx, |items, _| items.open.is_some()));
    }
}
