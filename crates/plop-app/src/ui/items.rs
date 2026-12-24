//! The pages with what arrived and with what was sent: a library of tiles or lines that's read as
//! it's looked at.

mod calendar;
mod head;
pub(super) mod menu;

use std::collections::HashSet;
use std::ops::{Range, RangeInclusive};
use std::time::Duration;

use futures::future::try_join;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent, Modifiers, MouseButton,
    MouseDownEvent, ParentElement as _, Pixels, Render, ScrollHandle, Size,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, actions, anchored,
    container_query, deferred, div, point, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::v_flex;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use plop_core::{Choices, Direction, Id, Item, Kind, LibraryChange, Query, Transfer};

use super::details::{Details, Went};
use super::shelf::{Placed, Row, Shelf, Step, TITLE};
use super::tagging::Tagging;
use super::tile::{self, Marks};
use super::widgets::{big, logo, main_button, plain_button, soft, strong};
use crate::app::{News, Page, Plop};
use crate::library::catalog::Catalog;
use crate::library::filter::Filter;
use crate::library::{self, Group, Thing, transfer_of};
use crate::preferences::View;
use crate::present::{self, Card, Offer, Part, Pasted};
use crate::theme::{Colors as _, color};
use crate::thumbnails::{Look, Thumbnails};
use calendar::Calendar;
use menu::Menu;

/// Drawn above and below what's in sight, so its pictures are there before it scrolls in.
const AHEAD: f32 = 400.;
/// Things read at first, and at once while selecting many.
const FIRST_PAGE: usize = 200;
const LONGEST_PAGE: usize = 500;
/// Waits for the next letter before it searches.
const TYPING: Duration = Duration::from_millis(120);
/// Between reading twice while a lot arrives.
const PAUSE: Duration = Duration::from_millis(300);

actions!(library, [Find, LeaveSearch]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-f", Find, None),
        KeyBinding::new("escape", LeaveSearch, Some("Library > Input")),
    ]);
}

/// What a click or a key does to a thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pressed {
    Open,
    /// Selects only this one.
    #[allow(dead_code)]
    Select,
    /// Adds it to what's selected, or takes it away.
    Toggle,
    /// Selects everything from where selecting began.
    Extend,
}

/// The one place that decides what a click does. `clicks` is 2 for the second of a double-click.
fn pressed(held: Modifiers, _clicks: usize) -> Pressed {
    match held {
        held if held.shift => Pressed::Extend,
        held if held.control => Pressed::Toggle,
        _ => Pressed::Open,
    }
}

/// What's open between the head of the page and the library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Panel {
    Filters,
    Calendar,
    /// The tags of everything selected.
    Tags,
}

/// How reading the library is going.
struct Reading {
    /// Goes up with every new question and every new answer, so an older page isn't taken.
    round: u64,
    /// Nothing was read yet for what's being looked for.
    is_new: bool,
    is_busy: bool,
    /// Something changed meanwhile.
    again: bool,
    has_page_coming: bool,
    problem: Option<String>,
    /// Ended lately. Until they were read, they stay among what's on its way.
    ended: HashSet<Id>,
}

pub struct Items {
    plop: Entity<Plop>,
    direction: Direction,
    thumbnails: Entity<Thumbnails>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// On their way, and above everything else.
    way: Vec<Id>,
    catalog: Catalog,
    reading: Reading,
    filter: Filter,
    search: Entity<InputState>,
    typing: Option<Task<()>>,
    choices: Choices,
    shows_all_tags: bool,
    panel: Option<Panel>,
    calendar: Calendar,
    tagging: Entity<Tagging>,
    groups: Vec<Group>,
    /// The day the groups were named on.
    named_on: Option<Date>,
    shelf: Shelf,
    /// The first thing in sight, and how much of its row is above.
    held: Option<(Id, f32)>,
    /// Where the keyboard is.
    current: Option<Id>,
    /// Where it's going, until that was read.
    going: Option<usize>,
    /// Where selecting several began.
    anchor: Option<Id>,
    selected: HashSet<Id>,
    /// Reads the rest of what's selected.
    selecting: Option<Task<()>>,
    /// One thing by itself.
    details: Option<Entity<Details>>,
    menu: Option<Menu>,
    _subscriptions: Vec<Subscription>,
}

fn now() -> i64 {
    Timestamp::now().as_second()
}

pub(super) fn today() -> Date {
    ZonedDateTime::now().date()
}

impl Items {
    pub fn new(
        plop: Entity<Plop>,
        thumbnails: Entity<Thumbnails>,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hint = match direction {
            Direction::Incoming => "Search what you received",
            Direction::Outgoing => "Search what you sent",
        };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let subscriptions = vec![
            cx.observe_in(&plop, window, |this, _, window, cx| {
                this.arrange(cx);
                this.show_wanted(window, cx);
                cx.notify();
            }),
            cx.subscribe(&plop, |this, _, news, cx| this.follow(news, cx)),
            cx.observe(&thumbnails, |_, _, cx| cx.notify()),
            cx.subscribe_in(&search, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.typed(cx),
                InputEvent::PressEnter { .. } => this.focus.focus(window, cx),
                _ => {}
            }),
        ];
        let tagging = cx.new(|cx| Tagging::new(plop.clone(), window, cx));
        let mut items = Self {
            plop,
            direction,
            thumbnails,
            focus: cx.focus_handle().tab_stop(true),
            scroll: ScrollHandle::new(),
            way: Vec::new(),
            catalog: Catalog::default(),
            reading: Reading {
                round: 0,
                is_new: true,
                is_busy: false,
                again: false,
                has_page_coming: false,
                problem: None,
                ended: HashSet::new(),
            },
            filter: Filter::default(),
            search,
            typing: None,
            choices: Choices::default(),
            shows_all_tags: false,
            panel: None,
            calendar: Calendar::new(cx),
            tagging,
            groups: Vec::new(),
            named_on: None,
            shelf: Shelf::default(),
            held: None,
            current: None,
            going: None,
            anchor: None,
            selected: HashSet::new(),
            selecting: None,
            details: None,
            menu: None,
            _subscriptions: subscriptions,
        };
        items.arrange(cx);
        if items.plop.read(cx).snapshot.is_some() {
            items.read_again(cx);
        }
        items.show_wanted(window, cx);
        items
    }

    // Reading

    fn view(&self, cx: &App) -> View {
        self.plop.read(cx).preferences.view
    }

    fn query(&self, cx: &App) -> Query {
        let only_pictures = self.view(cx) == View::Gallery;
        self.filter
            .query(self.direction, only_pictures, &ZonedDateTime::now())
    }

    fn follow(&mut self, news: &News, cx: &mut Context<Self>) {
        match news {
            News::Everything => self.look_anew(cx),
            News::Library(change) => {
                self.forget(change);
                self.read_again(cx);
            }
            News::Tags => {
                if self.filter.keep_tags(&self.plop.read(cx).tags) {
                    self.look_anew(cx);
                }
            }
        }
    }

    /// Lets go of what isn't in the library any more, before anything else is read.
    fn forget(&mut self, change: &LibraryChange) {
        self.reading.ended.extend(&change.added);
        let here = self.current.filter(|id| change.gone.contains(id));
        if let Some(here) = here.and_then(|id| self.index_of(&id)) {
            // The keyboard stays where it was, on what moved up there.
            let gone = change.gone.iter().filter_map(|id| self.index_of(id));
            self.going = Some(here - gone.filter(|index| *index < here).count());
        }
        self.catalog.remove(&change.gone);
        self.selected.retain(|id| !change.gone.contains(id));
        for one in [&mut self.current, &mut self.anchor] {
            *one = one.filter(|id| !change.gone.contains(id));
        }
    }

    /// Looks for something else, or in another account.
    fn look_anew(&mut self, cx: &mut Context<Self>) {
        self.reading.round += 1;
        self.reading.is_new = true;
        self.reading.is_busy = false;
        self.clear_selection();
        self.read_again(cx);
    }

    /// Reads the days and the newest things. What was there before shows until then.
    fn read_again(&mut self, cx: &mut Context<Self>) {
        if self.reading.is_busy {
            self.reading.again = true;
            return;
        }
        (self.reading.is_busy, self.reading.again) = (true, false);
        let round = self.reading.round;
        let ended = std::mem::take(&mut self.reading.ended);
        let query = self.query(cx);
        let plop = self.plop.read(cx);
        let days = plop.read(|engine| engine.days(query.clone()));
        let page = plop.read(|engine| engine.page(query, None, FIRST_PAGE));
        let found = try_join(days, page);
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let goes_on = this.update(cx, |this, cx| {
                if this.reading.round != round {
                    return false;
                }
                this.reading.round += 1;
                this.reading.has_page_coming = false;
                match found {
                    Ok((days, page)) => {
                        this.reading.problem = None;
                        if std::mem::take(&mut this.reading.is_new) {
                            this.catalog = Catalog::default();
                            (this.current, this.held, this.going) = (None, None, None);
                            this.scroll_to(0.);
                        }
                        this.catalog.renew(&days, page, &TimeZone::system());
                        this.way.retain(|id| !ended.contains(id));
                        this.arrange(cx);
                    }
                    Err(problem) => {
                        this.reading.problem = Some(present::problem_words(&problem));
                    }
                }
                cx.notify();
                true
            });
            if goes_on.unwrap_or(false) {
                cx.background_executor().timer(PAUSE).await;
                let _ = this.update(cx, |this, cx| {
                    if this.reading.round == round + 1 {
                        this.reading.is_busy = false;
                        if this.reading.again {
                            this.read_again(cx);
                        }
                    }
                });
            }
        })
        .detach();
    }

    /// Reads what's missing among the things in sight.
    fn read_more(&mut self, things: Range<usize>, cx: &mut Context<Self>) {
        let reading = &self.reading;
        if reading.has_page_coming || reading.is_new || reading.problem.is_some() {
            return;
        }
        let zone = TimeZone::system();
        let first = self.way.len();
        let things = things.start.saturating_sub(first)..things.end.saturating_sub(first);
        let Some(wanted) = self.catalog.wanted(things.clone(), &zone) else {
            return;
        };
        self.reading.has_page_coming = true;
        let round = self.reading.round;
        let mut query = self.query(cx);
        query.until = Some(query.until.map_or(wanted.until, |u| u.min(wanted.until)));
        let plop = self.plop.read(cx);
        let page = plop.read(|engine| engine.page(query, wanted.after, wanted.most));
        cx.spawn(async move |this, cx| {
            let page = page.await;
            let _ = this.update(cx, |this, cx| {
                if this.reading.round != round {
                    return;
                }
                this.reading.has_page_coming = false;
                match page {
                    Ok(page) => {
                        this.catalog.take(&wanted, page, &zone);
                        this.catalog.let_go(things);
                        this.arrange(cx);
                    }
                    Err(problem) => {
                        this.reading.problem = Some(present::problem_words(&problem));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Searches once nothing was typed for a moment.
    fn typed(&mut self, cx: &mut Context<Self>) {
        self.typing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING).await;
            let _ = this.update(cx, |this, cx| {
                let text = this.search.read(cx).value().to_string();
                if this.filter.text.trim() != text.trim() {
                    this.filter.text = text;
                    this.look_anew(cx);
                }
            });
        }));
    }

    /// Names the groups, and puts what's on its way above the rest.
    fn arrange(&mut self, cx: &App) {
        let snapshot = self.plop.read(cx).snapshot.as_ref();
        let transfers = snapshot.map_or(&[][..], |snapshot| &snapshot.transfers);
        let is_shown = |t: &&Transfer| {
            // Someone who looks for something finds only what's in the library.
            self.filter.is_empty()
                && self.view(cx) != View::Gallery
                && t.direction == self.direction
                && (!t.state.is_finished()
                    || self.way.contains(&t.id) && self.catalog.index_of(&t.id).is_none())
        };
        self.way = transfers.iter().filter(is_shown).map(|t| t.id).collect();
        let today = today();
        self.named_on = Some(today);
        self.groups.clear();
        if !self.way.is_empty() {
            self.groups.push(Group {
                title: "On the way".to_owned(),
                count: self.way.len(),
            });
        }
        let days = self.catalog.sections.iter().filter(|s| s.count > 0);
        self.groups.extend(days.map(|section| Group {
            title: library::day_title(section.date, today),
            count: section.count,
        }));
    }

    fn count(&self) -> usize {
        self.way.len() + self.catalog.len()
    }

    /// Something in the list. None if it wasn't read yet.
    fn item(&self, index: usize, cx: &App) -> Option<Item> {
        match self.way.get(index) {
            Some(id) => self.transfer(id, cx).map(library::item_of),
            None => self.catalog.get(index - self.way.len()).cloned(),
        }
    }

    /// Something on its way.
    fn transfer<'a>(&self, id: &Id, cx: &'a App) -> Option<&'a Transfer> {
        let snapshot = self.plop.read(cx).snapshot.as_ref()?;
        snapshot.transfers.iter().find(|t| t.id == *id)
    }

    fn id_of(&self, index: usize) -> Option<Id> {
        let known = self.way.get(index).copied();
        let read = || self.catalog.get(index - self.way.len());
        known.or_else(|| read().map(|item| item.id))
    }

    fn index_of(&self, id: &Id) -> Option<usize> {
        let on_way = self.way.iter().position(|known| known == id);
        on_way.or_else(|| Some(self.way.len() + self.catalog.index_of(id)?))
    }

    fn known(&self, id: &Id) -> Option<&Item> {
        self.catalog.get(self.catalog.index_of(id)?)
    }

    fn card(&self, item: &Item, cx: &App) -> Card {
        let on_way = self
            .way
            .contains(&item.id)
            .then(|| self.transfer(&item.id, cx));
        let mut card = match on_way.flatten() {
            Some(transfer) => card_of(transfer, false, &self.plop, cx),
            None => {
                let transfer = transfer_of(item, item.text.as_ref(), &item.files);
                card_of(&transfer, false, &self.plop, cx)
            }
        };
        // Only the first files are known, so the kinds have to tell whether all are photos.
        let is_photo = |kind: &Kind| matches!(kind, Kind::Image | Kind::Text | Kind::Link);
        if item.file_count as usize > item.files.len() && !item.kinds.iter().all(is_photo) {
            card.offers
                .retain(|offer| *offer != Offer::Copy(Part::Photos));
        }
        card
    }

    // Moving around

    fn top(&self) -> f32 {
        -f32::from(self.scroll.offset().y)
    }

    fn scroll_to(&self, top: f32) {
        self.scroll.set_offset(point(px(0.), px(-top.max(0.))));
    }

    /// Lays everything out for this much room, with the same thing at the top as before.
    fn fit(&mut self, room: Size<Pixels>, view: View, cx: &App) {
        let page = f32::from(room.height);
        let shelf = Shelf::new(&self.groups, view, room.width.into(), cx.text_scale());
        if shelf != self.shelf {
            self.shelf = shelf;
            if self.top() > 0.
                && let Some((id, above)) = self.held
                && let Some(index) = self.index_of(&id)
                && let Some(row) = self.shelf.row_of(index)
            {
                self.scroll_to(row.top + above.min(row.height));
            }
        }
        let last = self.count().checked_sub(1);
        self.going = self.going.and_then(|index| Some(index.min(last?)));
        if let Some(index) = self.going
            && let Some(id) = self.id_of(index)
        {
            (self.current, self.going) = (Some(id), None);
        }
        let most = (self.shelf.height - page).max(0.);
        if self.top() > most {
            self.scroll_to(most);
        }
        let top = self.top();
        let rows = &self.shelf.rows[self.shelf.within(top, top + page)];
        self.held = rows.iter().find_map(|row| match row.row {
            Row::Things(first, _) => Some((self.id_of(first)?, top - row.top)),
            Row::Title(..) => None,
        });
    }

    /// Scrolls until a thing is in sight, with some room around it.
    fn reveal(&self, index: usize) {
        let Some(row) = self.shelf.row_of(index) else {
            return;
        };
        let page = f32::from(self.scroll.bounds().size.height);
        let above = row.top - TITLE * self.shelf.scale - 8.;
        let below = row.top + row.height + self.shelf.gap.max(8.);
        if above < self.top() {
            self.scroll_to(above);
        } else if below > self.top() + page {
            self.scroll_to(below - page);
        }
    }

    /// Goes to the first thing of a day, or of the next earlier one that has any.
    fn jump_to(&mut self, date: Date, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.catalog.len().saturating_sub(1);
        let index = self.way.len() + self.catalog.start_of(date).unwrap_or(last);
        self.going = Some(index);
        if let Some(row) = self.shelf.row_of(index) {
            self.scroll_to(row.top - TITLE * self.shelf.scale);
        }
        self.panel = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn here(&self) -> usize {
        let current = self.current.and_then(|id| self.index_of(&id));
        self.going.or(current).unwrap_or(0)
    }

    fn select(&mut self, indexes: RangeInclusive<usize>, cx: &mut Context<Self>) {
        self.selecting = None;
        let mut known = Vec::new();
        known.extend(indexes.clone().map_while(|index| self.id_of(index)));
        let is_all = known.len() == indexes.clone().count();
        self.selected = known.into_iter().collect();
        if !is_all {
            self.read_selection(indexes, cx);
        }
    }

    /// Selects a range that wasn't read yet as a whole, once it was.
    fn read_selection(&mut self, indexes: RangeInclusive<usize>, cx: &mut Context<Self>) {
        let query = self.query(cx);
        let mut index = self.way.len();
        self.selecting = Some(cx.spawn(async move |this, cx| {
            let mut after = None;
            let mut found = Vec::new();
            loop {
                let Ok(page) = this.update(cx, |this, cx| {
                    let query = query.clone();
                    let plop = this.plop.read(cx);
                    plop.read(|engine| engine.page(query, after, LONGEST_PAGE))
                }) else {
                    return;
                };
                // Without an answer, nothing stays selected that wasn't meant.
                let page = page.await.unwrap_or_default();
                for item in page.items {
                    if indexes.contains(&index) {
                        found.push(item.id);
                    }
                    index += 1;
                }
                after = page.next;
                if after.is_none() || index > *indexes.end() {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.selected.extend(found);
                this.selecting = None;
                cx.notify();
            });
        }));
    }

    /// Selects everything from where selecting began, or from `start`, to `index`.
    fn select_to(&mut self, index: usize, start: usize, cx: &mut Context<Self>) {
        let from = self.anchor.and_then(|id| self.index_of(&id));
        let from = from.unwrap_or(start);
        self.anchor = self.id_of(from);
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
        if held.alt || held.platform || self.count() == 0 {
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
        let here = self.here();
        if let Some(step) = step {
            let page = f32::from(self.scroll.bounds().size.height);
            let there = self.shelf.step(here, step, page);
            if held.shift {
                self.select_to(there, here, cx);
            }
            (self.current, self.going) = (self.id_of(there), Some(there));
            self.reveal(there);
        } else {
            let Some(id) = self.id_of(here) else {
                return;
            };
            match event.keystroke.key.as_str() {
                "enter" => self.show(id, window, cx),
                "space" => self.toggle(id),
                "a" if held.control => self.select(0..=self.count() - 1, cx),
                "escape" if !self.selected.is_empty() => self.clear_selection(),
                "delete" => self.ask_to_remove(id, cx),
                "menu" => self.open_menu(id, None, window, cx),
                "f10" if held.shift => self.open_menu(id, None, window, cx),
                _ => return,
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn click(&mut self, id: Id, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.index_of(&id).unwrap_or(0);
        match pressed(event.modifiers(), event.click_count()) {
            Pressed::Open => self.show(id, window, cx),
            Pressed::Select => self.select(index..=index, cx),
            Pressed::Toggle => self.toggle(id),
            Pressed::Extend => self.select_to(index, index, cx),
        }
        (self.current, self.going) = (Some(id), None);
        cx.notify();
    }

    fn clear_selection(&mut self) {
        self.selected.clear();
        self.selecting = None;
        self.anchor = None;
        if self.panel == Some(Panel::Tags) {
            self.panel = None;
        }
    }

    // One thing by itself

    fn show(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        (self.current, self.going) = (Some(id), None);
        self.menu = None;
        let (plop, thumbnails) = (self.plop.clone(), self.thumbnails.clone());
        let details = cx.new(|cx| Details::new(plop, thumbnails, id, window, cx));
        cx.subscribe_in(&details, window, |this, details, went, window, cx| {
            // An older one's last words don't count.
            if this.details.as_ref() != Some(details) {
                return;
            }
            match went {
                Went::Back => this.go_back(window, cx),
                Went::On(forward) => this.show_next(*forward, window, cx),
            }
        })
        .detach();
        details.focus_handle(cx).focus(window, cx);
        self.details = Some(details);
        cx.notify();
    }

    /// Shows what a click on a notification was about.
    fn show_wanted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.plop.read(cx).wanted;
        if let Some((direction, id)) = wanted
            && direction == self.direction
        {
            self.plop.update(cx, |plop, _| plop.wanted = None);
            self.show(id, window, cx);
        }
    }

    /// Shows the one after or before it in the list, as far as the list was read.
    fn show_next(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.current.and_then(|id| self.index_of(&id));
        let next = here.and_then(|here| match forward {
            true => Some(here + 1),
            false => here.checked_sub(1),
        });
        if let Some(id) = next.and_then(|index| self.id_of(index)) {
            self.show(id, window, cx);
            // So the one after that is read in time.
            let near = next.unwrap_or(0);
            self.read_more(near..near + 20, cx);
        }
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.details = None;
        if let Some(index) = self.current.and_then(|id| self.index_of(&id)) {
            self.reveal(index);
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Goes to the search, from wherever the person is.
    pub fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.details = None;
        self.focus_search(window, cx);
        cx.notify();
    }

    // Drawing

    /// What's in `rows`, with its place in the list. None for what wasn't read yet.
    fn things_in(&self, rows: &[Placed], cx: &App) -> Vec<(usize, Option<Thing>)> {
        let (now, zone) = (now(), TimeZone::system());
        let things = rows.iter().flat_map(|row| match row.row {
            Row::Things(first, end) => first..end,
            Row::Title(..) => 0..0,
        });
        let tags = &self.plop.read(cx).tags;
        things
            .map(|index| {
                let item = self.item(index, cx);
                let thing = item.map(|item| {
                    let card = self.card(&item, cx);
                    library::thing(&item, card, tags, now, &zone)
                });
                (index, thing)
            })
            .collect()
    }

    /// What's known of the files that `things` show. The rest is asked for.
    fn looks_of(
        &self,
        things: &[(usize, Option<Thing>)],
        view: View,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Vec<Vec<Option<Look>>> {
        let width = self.shelf.width;
        self.thumbnails.update(cx, |thumbnails, _| {
            thumbnails.begin();
            let looks = things.iter().map(|(_, thing)| {
                let wanted = match (view, thing) {
                    (_, None) => vec![],
                    (View::Tiles, Some(thing)) => tile::wanted_by_tile(thing, width),
                    (View::Gallery, Some(thing)) => tile::wanted_by_picture(thing, width),
                    (View::List, Some(thing)) => tile::wanted_by_line(thing),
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

    fn label(&self) -> &'static str {
        match self.direction {
            Direction::Incoming => "Received",
            Direction::Outgoing => "Sent",
        }
    }

    /// The part of the library that's in sight.
    fn library(
        &mut self,
        room: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self.view(cx);
        self.fit(room, view, cx);
        let has_focus = self.focus.is_focused(window) && window.last_input_was_keyboard();
        if has_focus && self.current.is_none() {
            self.current = self.held.map(|(id, _)| id);
        }
        let (top, bottom) = (self.top(), self.top() + f32::from(room.height));
        let rows = self.shelf.within(top - AHEAD, bottom + AHEAD);
        let rows = self.shelf.rows[rows].to_vec();
        let things = self.things_in(&rows, cx);
        if let (Some((first, _)), Some((last, _))) = (things.first(), things.last()) {
            self.read_more(*first..last + 1, cx);
        }
        let looks = self.looks_of(&things, view, window.scale_factor(), cx);
        let mut things = things.into_iter().zip(looks);
        let mut drawn: Vec<AnyElement> = Vec::new();
        let margin = self.shelf.margin;
        for placed in rows {
            let place = div()
                .absolute()
                .top(px(placed.top))
                .h(px(placed.height))
                .left(px(margin))
                .right(px(margin))
                .flex();
            let place = match placed.row {
                Row::Title(group, _) => {
                    let title = self.groups[group].title.clone();
                    place.items_center().child(strong(title))
                }
                Row::Things(first, end) => {
                    let row: Vec<_> = things.by_ref().take(end - first).collect();
                    place.gap(px(self.shelf.gap)).children(
                        row.iter()
                            .map(|((index, thing), looks)| match thing {
                                Some(thing) => {
                                    self.thing(*index, thing, looks, view, has_focus, cx)
                                }
                                None => tile::empty(self.shelf.width, view, cx).into_any_element(),
                            })
                            .collect::<Vec<_>>(),
                    )
                }
            };
            drawn.push(place.into_any_element());
        }
        let label = self.label();
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id(label)
                    .role(gpui::Role::ListBox)
                    .aria_label(label)
                    .aria_size_of_set(self.count())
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
        let (width, look) = (self.shelf.width, looks.first().and_then(Option::as_ref));
        let look = match view {
            View::Tiles => tile::tile(thing, width, looks, marks, cx),
            View::Gallery => tile::only_picture(thing, width, look, marks, cx),
            View::List => tile::line(thing, width, look, marks, cx),
        };
        div()
            .id(("thing", number(&id)))
            .role(gpui::Role::ListBoxOption)
            .aria_label(thing.spoken.clone())
            .aria_selected(is_selected)
            .aria_position_in_set(index + 1)
            .aria_size_of_set(self.count())
            .when(is_current, |s| s.aria_active_descendant())
            .w(px(width))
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

    /// What the page says and offers while there's nothing to show on it.
    fn nothing(&self, cx: &mut Context<Self>) -> AnyElement {
        let page = v_flex()
            .py(px(60.))
            .px(px(32.))
            .items_center()
            .gap(px(16.))
            .text_center();
        if let Some(problem) = &self.reading.problem {
            let again = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| this.try_again(cx));
            return page
                .child(big("Plop couldn't read this list", 20.))
                .child(soft(problem.clone(), cx))
                .child(plain_button("read-again", "Try again", cx).on_click(again))
                .into_any_element();
        }
        if self.reading.is_new {
            return page.into_any_element();
        }
        if !self.filter.is_empty() {
            let clear = cx.listener(|this: &mut Self, _: &ClickEvent, window, cx| {
                this.clear_filter(window, cx);
            });
            let more = match self.view(cx) {
                View::Gallery => "The gallery has only photos and videos.",
                _ => "Try fewer words or filters.",
            };
            return page
                .child(big("Nothing matches", 20.))
                .child(soft(more, cx))
                .child(plain_button("clear-search", "Clear search and filters", cx).on_click(clear))
                .into_any_element();
        }
        let (words, more) = match (self.view(cx), self.direction) {
            (View::Gallery, _) => (
                "No photos or videos yet",
                "The gallery shows only those. Everything else is in the other views.",
            ),
            (_, Direction::Incoming) => (
                "Nothing here yet",
                "Messages, photos and files you send to this PC show up here.",
            ),
            (_, Direction::Outgoing) => (
                "Nothing sent yet",
                "What you send from this PC shows up here, with how it's going.",
            ),
        };
        let send = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
            this.plop.update(cx, |plop, cx| plop.go_to(Page::Send, cx));
        });
        page.child(logo(112, cx))
            .child(big(words, 20.))
            .child(soft(more, cx))
            .when(self.direction == Direction::Outgoing, |s| {
                s.child(main_button("start", "Send something").on_click(send))
            })
            .into_any_element()
    }

    fn try_again(&mut self, cx: &mut Context<Self>) {
        self.reading.problem = None;
        self.reading.is_busy = false;
        self.read_again(cx);
        cx.notify();
    }
}

/// How a transfer is going and what can be done about it, for whichever page shows it.
pub(super) fn card_of(transfer: &Transfer, is_alone: bool, plop: &Entity<Plop>, cx: &App) -> Card {
    let plop = plop.read(cx);
    match (&plop.snapshot, transfer.direction) {
        (Some(snapshot), Direction::Outgoing) => {
            let folder = plop.profile.pasted();
            let pasted = Pasted {
                folder: &folder,
                kept: &plop.outbox.pictures,
            };
            let zone = TimeZone::system();
            present::sent_card(transfer, snapshot, is_alone, pasted, now(), &zone)
        }
        _ => present::received_card(transfer, is_alone),
    }
}

/// A part of an ID, for the names of the elements that belong to it.
pub(super) fn number(id: &Id) -> usize {
    let [a, b, c, d, e, f, ..] = id.0;
    usize::from_be_bytes([0, 0, a, b, c, d, e, f])
}

impl Render for Items {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.named_on != Some(today()) {
            self.arrange(cx);
        }
        if let Some(details) = &self.details {
            return details.clone().into_any_element();
        }
        let this = cx.entity();
        let content = container_query(move |room, window, cx| {
            let head = this.update(cx, |this, cx| this.head(room, window, cx));
            let content = if this.read(cx).count() == 0 {
                this.update(cx, |this, cx| this.nothing(cx))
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
        });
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
        div()
            .size_full()
            .key_context("Library")
            .on_action(cx.listener(|this, _: &LeaveSearch, window, cx| {
                this.focus.focus(window, cx);
            }))
            .child(content)
            .children(menu)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
    use gpui_component::Root;
    use plop_core::Command;

    use super::super::tests::{press, start};
    use super::*;
    use crate::demo;
    use crate::library::filter::Part;

    /// Received things as tiles, three beside each other: six today, then those of other days.
    fn library(scene: &str, cx: &mut TestAppContext) -> (Entity<Items>, VisualTestContext) {
        let plop = cx.update(|cx| {
            gpui_component::init(cx);
            super::super::bind_keys(cx);
            crate::theme::refresh(cx);
            start(cx)
        });
        let mut items = None;
        let window = cx.open_window(size(px(680.), px(700.)), |window, cx| {
            let thumbnails = Thumbnails::new(cx);
            let direction = Direction::Incoming;
            let page = cx.new(|cx| Items::new(plop.clone(), thumbnails, direction, window, cx));
            items = Some(page.clone());
            Root::new(page, window, cx)
        });
        plop.update(cx, |plop, cx| demo::show(scene, plop, cx));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let items = items.unwrap();
        wait(&mut cx);
        cx.update(|window, cx| items.update(cx, |items, cx| items.focus.focus(window, cx)));
        (items, cx)
    }

    /// Lets everything finish that waits for a moment.
    fn wait(cx: &mut VisualTestContext) {
        for _ in 0..4 {
            cx.run_until_parked();
            cx.executor().advance_clock(PAUSE);
        }
        cx.run_until_parked();
    }

    /// Where the keyboard is, and what's selected.
    fn state_of(items: &Entity<Items>, cx: &mut VisualTestContext) -> (Option<usize>, Vec<usize>) {
        items.read_with(cx, |items, _| {
            let index = |id| items.index_of(id).unwrap();
            let mut selected: Vec<_> = items.selected.iter().map(index).collect();
            selected.sort();
            (items.current.as_ref().map(index), selected)
        })
    }

    fn count(items: &Entity<Items>, cx: &mut VisualTestContext) -> usize {
        items.read_with(cx, |items, _| items.count())
    }

    fn toggle(items: &Entity<Items>, part: Part, cx: &mut VisualTestContext) -> usize {
        items.update(cx, |items, cx| items.toggle_part(part, cx));
        wait(cx);
        count(items, cx)
    }

    #[gpui::test]
    fn keys_move_and_select(cx: &mut TestAppContext) {
        let (items, mut cx) = library("received", cx);
        let cx = &mut cx;
        let many = count(&items, cx);
        press("right down", cx);
        assert_eq!(state_of(&items, cx), (Some(4), vec![]));
        press("shift-left shift-up", cx);
        assert_eq!(state_of(&items, cx), (Some(0), vec![0, 1, 2, 3, 4]));
        press("shift-right", cx);
        assert_eq!(state_of(&items, cx).1, [1, 2, 3, 4]);
        press("escape space", cx);
        assert_eq!(state_of(&items, cx), (Some(1), vec![1]));
        press("ctrl-a", cx);
        assert_eq!(state_of(&items, cx).1.len(), many);
        press("end", cx);
        assert_eq!(state_of(&items, cx).0, Some(many - 1));
        assert!(items.read_with(cx, |items, _| items.top()) > 0.);
        press("home", cx);
        assert_eq!(state_of(&items, cx).0, Some(0));
        assert_eq!(items.read_with(cx, |items, _| items.top()), 0.);
    }

    #[gpui::test]
    fn enter_opens_and_the_menu_gives_the_keyboard_back(cx: &mut TestAppContext) {
        let (items, mut cx) = library("received", cx);
        let cx = &mut cx;
        press("right enter", cx);
        assert!(items.read_with(cx, |items, _| items.details.is_some()));
        // To the next one and back to the list.
        press("right", cx);
        assert_eq!(state_of(&items, cx).0, Some(2));
        press("escape right", cx);
        assert!(items.read_with(cx, |items, _| items.details.is_none()));
        assert_eq!(state_of(&items, cx).0, Some(3));
        press("shift-f10", cx);
        assert!(items.read_with(cx, |items, _| items.menu.is_some()));
        press("escape left", cx);
        assert!(items.read_with(cx, |items, _| items.menu.is_none()));
        assert_eq!(state_of(&items, cx).0, Some(2));
    }

    #[gpui::test]
    fn the_mouse_selects_with_ctrl_and_shift(cx: &mut TestAppContext) {
        let (items, mut cx) = library("received", cx);
        let cx = &mut cx;
        let click = |index: usize, held: Modifiers, cx: &mut VisualTestContext| {
            let at = items.read_with(cx, |items, _| items.place_for_menu(index));
            cx.simulate_click(at, held);
            cx.run_until_parked();
        };
        let (ctrl, shift) = (Modifiers::control(), Modifiers::shift());
        click(1, ctrl, cx);
        // What's above the library is higher now, but not what's below the mouse.
        wait(cx);
        click(4, ctrl, cx);
        assert_eq!(state_of(&items, cx), (Some(4), vec![1, 4]));
        click(2, shift, cx);
        assert_eq!(state_of(&items, cx).1, [2, 3, 4]);
        click(3, ctrl, cx);
        assert_eq!(state_of(&items, cx).1, [2, 4]);
        click(0, Modifiers::none(), cx);
        assert!(items.read_with(cx, |items, _| items.details.is_some()));
    }

    #[gpui::test]
    fn a_large_library_is_read_where_it_is_looked_at(cx: &mut TestAppContext) {
        let (items, mut cx) = library("many", cx);
        let cx = &mut cx;
        let known = |cx: &mut VisualTestContext| {
            items.read_with(cx, |items, _| items.catalog.known().count())
        };
        assert_eq!((count(&items, cx), known(cx)), (5000, FIRST_PAGE));
        press("end", cx);
        wait(cx);
        assert_eq!(state_of(&items, cx).0, Some(4999));
        assert!(known(cx) <= 3 * FIRST_PAGE, "{}", known(cx));
        // Most of what's selected was never read as a whole.
        press("ctrl-a", cx);
        wait(cx);
        items.read_with(cx, |items, _| {
            assert_eq!(items.selected.len(), 5000);
            assert!(items.selecting.is_none());
        });
        press("up shift-home", cx);
        wait(cx);
        let selected = items.read_with(cx, |items, _| items.selected.len());
        assert_eq!(
            selected,
            5000 - items.read_with(cx, |items, _| items.shelf.columns)
        );
    }

    #[gpui::test]
    fn typing_and_filters_find_things_and_can_be_cleared(cx: &mut TestAppContext) {
        let (items, mut cx) = library("received", cx);
        let cx = &mut cx;
        let all = count(&items, cx);
        press("ctrl-a", cx);
        cx.update(|window, cx| items.update(cx, |items, cx| items.find(window, cx)));
        cx.simulate_input("pancake");
        wait(cx);
        assert_eq!(count(&items, cx), 2);
        // What isn't found any more can't stay selected without being seen.
        assert!(state_of(&items, cx).1.is_empty());
        // Enter leads to what was found.
        press("enter right", cx);
        assert_eq!(state_of(&items, cx).0, Some(1));
        assert_eq!(toggle(&items, Part::Kind(Kind::Link), cx), 1);
        assert_eq!(toggle(&items, Part::Unread, cx), 0);
        cx.update(|window, cx| items.update(cx, |items, cx| items.clear_filter(window, cx)));
        wait(cx);
        assert_eq!(count(&items, cx), all);
        items.read_with(cx, |items, cx| {
            assert_eq!(items.search.read(cx).value(), "");
            assert!(items.filter.is_empty());
        });
        let tag = items.read_with(cx, |items, cx| items.plop.read(cx).tags[0].id);
        let tagged = toggle(&items, Part::Tag(tag), cx);
        assert!(tagged > 0 && tagged < all);
        // Nothing would ever be found with a tag that's gone.
        let delete = Command::DeleteTag { tag };
        items.update(cx, |items, cx| {
            items
                .plop
                .update(cx, |plop, cx| plop.run_and_tell(delete, cx));
        });
        wait(cx);
        assert_eq!(count(&items, cx), all);
    }

    #[gpui::test]
    fn what_is_on_its_way_is_above_and_only_without_a_search(cx: &mut TestAppContext) {
        let (items, mut cx) = library("receiving", cx);
        let cx = &mut cx;
        let titles = |cx: &mut VisualTestContext| {
            items.read_with(cx, |items, _| {
                let titles = items.groups.iter().map(|group| group.title.clone());
                titles.take(2).collect::<Vec<_>>()
            })
        };
        assert_eq!(titles(cx), ["On the way", "Today"]);
        toggle(&items, Part::Favorites, cx);
        assert_ne!(titles(cx)[0], "On the way");
        toggle(&items, Part::Favorites, cx);
        // Once it's over, it takes its place among the others and is there once.
        let all = count(&items, cx);
        let id = items.read_with(cx, |items, _| items.way[0]);
        items.update(cx, |items, cx| {
            let decline = Command::Decline { transfer: id };
            items
                .plop
                .update(cx, |plop, cx| plop.run_and_tell(decline, cx));
        });
        wait(cx);
        assert_eq!((titles(cx)[0].as_str(), count(&items, cx)), ("Today", all));
    }

    #[gpui::test]
    fn removing_and_marking_show_at_once(cx: &mut TestAppContext) {
        let (items, mut cx) = library("received", cx);
        let cx = &mut cx;
        let all = count(&items, cx);
        press("space shift-right", cx);
        let first = items.read_with(cx, |items, _| items.id_of(0).unwrap());
        assert!(items.read_with(cx, |items, _| !items.known(&first).unwrap().favorite));
        items.update(cx, |items, cx| {
            items.set_favorite(items.selected_ids(), true, cx)
        });
        wait(cx);
        assert!(items.read_with(cx, |items, _| items.known(&first).unwrap().favorite));
        assert_eq!(state_of(&items, cx).1, [0, 1]);
        press("delete", cx);
        let plop = items.read_with(cx, |items, _| items.plop.clone());
        let asked = plop.update(cx, |plop, _| plop.asking.take());
        let Some(crate::app::Asking::Forget(ids)) = asked else {
            panic!("nothing was asked");
        };
        assert_eq!(ids.len(), 2);
        plop.update(cx, |plop, cx| {
            plop.run_and_tell(Command::Forget { items: ids }, cx);
        });
        wait(cx);
        assert_eq!(count(&items, cx), all - 2);
        assert_eq!(state_of(&items, cx), (Some(0), vec![]));
    }

    #[gpui::test]
    fn the_calendar_leads_to_a_day(cx: &mut TestAppContext) {
        let (items, mut cx) = library("many", cx);
        let cx = &mut cx;
        let date = items.read_with(cx, |items, _| items.catalog.sections[300].date);
        cx.update(|window, cx| items.update(cx, |items, cx| items.jump_to(date, window, cx)));
        wait(cx);
        items.read_with(cx, |items, _| {
            let index = items.index_of(&items.current.unwrap()).unwrap();
            assert_eq!(items.catalog.start_of(date), Some(index));
            let row = items.shelf.row_of(index).unwrap();
            assert_eq!(items.top(), row.top - TITLE);
        });
    }

    #[gpui::test]
    fn the_gallery_has_only_pictures(cx: &mut TestAppContext) {
        let (items, mut cx) = library("received", cx);
        let cx = &mut cx;
        let all = count(&items, cx);
        items.update(cx, |items, cx| items.change_view(View::Gallery, cx));
        wait(cx);
        let pictures = count(&items, cx);
        assert!(pictures > 3 && pictures < all, "{pictures}");
        items.read_with(cx, |items, _| {
            let is_picture = |item: &Item| {
                let kinds = [Kind::Image, Kind::Video];
                item.kinds.iter().any(|kind| kinds.contains(kind))
            };
            assert!(items.catalog.known().all(is_picture));
        });
        items.update(cx, |items, cx| items.change_view(View::List, cx));
        wait(cx);
        assert_eq!(count(&items, cx), all);
    }

    #[test]
    fn a_click_opens_and_held_keys_select() {
        assert_eq!(pressed(Modifiers::none(), 1), Pressed::Open);
        assert_eq!(pressed(Modifiers::control(), 1), Pressed::Toggle);
        assert_eq!(pressed(Modifiers::shift(), 1), Pressed::Extend);
    }
}
