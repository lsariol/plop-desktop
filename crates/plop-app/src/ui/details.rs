//! One thing by itself: a large picture or the whole message, every file, and what can be done.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, KeyDownEvent, ObjectFit, ParentElement as _,
    Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _, StyledImage as _,
    Subscription, Window, container_query, div, img, point, px, relative,
};
use gpui_component::{h_flex, v_flex};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use plop_core::{Command, Direction, Id, ItemDetails, ItemFile, Kind, Transfer, TransferState};

use super::items::card_of;
use super::items::menu::{offer_name, offer_words, take};
use super::scroll::{reach, scroll};
use super::shelf::MARGIN;
use super::tagging::{Tagging, worn_by};
use super::widgets::{
    self, big, icon, main_button, plain_button, soft, state, steady_digits, strong,
    symbol_and_words, symbol_button, symbol_switch, text_button,
};
use crate::app::{Asking, InSight, News, Plop};
use crate::dates;
use crate::library::{self, Face, details_of, transfer_of};
use crate::pace;
use crate::present::{self, Card, Offer, Part, Tone};
use crate::removing::{self, DELETE, FORGET, Question};
use crate::text::{self, plain};
use crate::theme::{Colors as _, color, em};
use crate::thumbnails::{Look, Thumbnails};

/// Files listed at first, and how many more each time.
const FILES_SHOWN: usize = 50;
/// A page with more room has the facts beside the picture.
const TWO_COLUMNS: f32 = 900.;
const SMALL_PICTURE: f32 = 44.;

/// What the page with the list has to do.
pub enum Went {
    Back,
    /// To the next one, or the one before.
    On(bool),
}

struct Whole {
    details: ItemDetails,
    transfer: Transfer,
    /// Not on its way any more, so the library has it.
    is_over: bool,
}

pub struct Details {
    plop: Entity<Plop>,
    thumbnails: Entity<Thumbnails>,
    id: Id,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// None until it was read.
    whole: Option<Whole>,
    is_reading: bool,
    /// Why there's nothing to show.
    problem: Option<String>,
    /// Files that aren't where they were saved.
    missing: HashSet<u32>,
    /// The file that's shown large, by its place among all.
    chosen: usize,
    files_shown: usize,
    tagging: Entity<Tagging>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Went> for Details {}

impl Focusable for Details {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn is_picture(file: &ItemFile) -> bool {
    matches!(file.kind, Kind::Image | Kind::Video)
}

fn moment(at: i64) -> DateTime {
    let time = Timestamp::from_second(at).unwrap_or_default();
    time.to_zoned_datetime(TimeZone::system()).datetime()
}

fn day_and_time(at: i64) -> String {
    let at = moment(at);
    let day = dates::weekday_and_date(at.date());
    format!("{day}, {}", dates::time(at.time()))
}

fn state_words(state: TransferState, direction: Direction) -> &'static str {
    match state {
        TransferState::Delivered if direction == Direction::Incoming => "Arrived",
        TransferState::Delivered => "Delivered",
        TransferState::Receiving => "Began to arrive",
        TransferState::Saving => "Saved",
        TransferState::Sending => "Sending began",
        TransferState::Sent => "Reached your server",
        TransferState::Declined => "Declined",
        TransferState::Canceled => "Canceled",
        TransferState::Expired => "Expired",
        TransferState::Failed => "Failed",
    }
}

impl Details {
    pub fn new(
        plop: Entity<Plop>,
        thumbnails: Entity<Thumbnails>,
        id: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&plop, |this, _, cx| {
                this.follow(cx);
                cx.notify();
            }),
            cx.subscribe(&plop, |this, _, news, cx| match news {
                News::Library(change) if change.gone.contains(&this.id) => cx.emit(Went::Back),
                News::Library(change) => {
                    if change.changed.contains(&this.id) || change.added.contains(&this.id) {
                        this.read(cx);
                    }
                }
                News::Everything => this.read(cx),
                News::Replaced { old, new } if *old == this.id => {
                    this.id = *new;
                    this.follow(cx);
                }
                News::Replaced { .. } => {}
                News::Tags => {}
            }),
            cx.observe(&thumbnails, |_, _, cx| cx.notify()),
            // What had the keyboard is gone, such as "Cancel" once it's over.
            cx.on_focus_lost(window, |this, window, cx| {
                let plop = this.plop.read(cx);
                if plop.asking.is_none() && plop.in_sight == InSight::Thing(this.id) {
                    this.focus.focus(window, cx);
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.look_for_files(cx);
                }
            }),
        ];
        let mut details = Self {
            tagging: cx.new(|cx| Tagging::new(plop.clone(), window, cx)),
            plop,
            thumbnails,
            id,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            whole: None,
            is_reading: false,
            problem: None,
            missing: HashSet::new(),
            chosen: 0,
            files_shown: FILES_SHOWN,
            _subscriptions: subscriptions,
        };
        details.follow(cx);
        details
    }

    pub fn id(&self) -> Id {
        self.id
    }

    fn in_snapshot(&self, cx: &App) -> Option<Transfer> {
        let snapshot = self.plop.read(cx).snapshot.as_ref()?;
        snapshot.transfers.iter().find(|t| t.id == self.id).cloned()
    }

    /// Shows how it's going while it's on its way, and reads it once it's over.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let moving = self.in_snapshot(cx).filter(|t| !t.state.is_finished());
        if let Some(transfer) = moving {
            self.whole = Some(Whole {
                details: details_of(&transfer),
                transfer,
                is_over: false,
            });
        } else if !self.whole.as_ref().is_some_and(|whole| whole.is_over) && !self.is_reading {
            self.read(cx);
        }
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        self.is_reading = true;
        let id = self.id;
        let found = self.plop.read(cx).read(|engine| engine.item(id));
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.is_reading = false;
                match found {
                    Ok(Some(details)) => this.take(details, cx),
                    Ok(None) => match this.in_snapshot(cx) {
                        Some(transfer) => {
                            this.whole = Some(Whole {
                                details: details_of(&transfer),
                                transfer,
                                is_over: false,
                            });
                        }
                        None if this.whole.is_some() => cx.emit(Went::Back),
                        None => {
                            this.problem = Some("This isn't in the list any more.".to_owned());
                        }
                    },
                    Err(problem) => this.problem = Some(present::problem_words(&problem)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn take(&mut self, details: ItemDetails, cx: &mut Context<Self>) {
        self.problem = None;
        if !details.item.read {
            self.plop
                .update(cx, |plop, _| plop.mark_read(vec![details.item.id]));
        }
        if self.whole.is_none() {
            let first = details.files.iter().position(is_picture);
            self.chosen = first.unwrap_or(0);
        }
        let worn = worn_by(std::iter::once(&details.item.tags[..]));
        self.tagging.update(cx, |tagging, cx| {
            tagging.show([details.item.id].into(), &worn, cx)
        });
        let transfer = Transfer {
            route: details.route,
            saved_bytes: details.saved_bytes,
            retries: details.retries,
            ..transfer_of(&details.item, details.text.as_ref(), &details.files)
        };
        self.whole = Some(Whole {
            transfer,
            details,
            is_over: true,
        });
        self.look_for_files(cx);
    }

    fn look_for_files(&mut self, cx: &mut Context<Self>) {
        let id = self.id;
        let missing = self
            .plop
            .read(cx)
            .read(|engine| engine.missing_files(vec![id]));
        cx.spawn(async move |this, cx| {
            // Without an answer, opening a file still says that it's gone.
            if let Ok(missing) = missing.await {
                let _ = this.update(cx, |this, cx| {
                    this.missing = missing.iter().map(|file| file.position).collect();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn press(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if event.is_held && matches!(key, "escape" | "delete") {
            return cx.stop_propagation();
        }
        if key == "escape" {
            cx.emit(Went::Back);
            return cx.stop_propagation();
        }
        // In a text box or on a button, the other keys have a meaning of their own.
        if event.keystroke.modifiers.modified() || !self.focus.is_focused(window) {
            return;
        }
        let page = f32::from(self.scroll.bounds().size.height);
        let by = match key {
            "left" | "right" => {
                cx.emit(Went::On(key == "right"));
                return cx.stop_propagation();
            }
            "up" => 60.,
            "down" => -60.,
            "pageup" => page * 0.9,
            "pagedown" | "space" => page * -0.9,
            "delete" => {
                self.ask_about(removing::main_question, cx);
                return cx.stop_propagation();
            }
            "home" => f32::MAX,
            "end" => f32::MIN,
            _ => return,
        };
        let most = f32::from(self.scroll.max_offset().y);
        let to = (f32::from(self.scroll.offset().y) + by).clamp(-most, 0.);
        self.scroll.set_offset(point(px(0.), px(to)));
        cx.stop_propagation();
        cx.notify();
    }

    /// Asks about removing it, once it's in the library.
    fn ask_about(&self, question: fn(Direction) -> Question, cx: &mut Context<Self>) {
        if let Some(whole) = self.whole.as_ref().filter(|whole| whole.is_over) {
            let direction = whole.details.item.direction;
            self.plop.update(cx, |plop, cx| {
                plop.ask_about(vec![self.id], direction, question(direction), cx);
            });
        }
    }

    // Drawing

    /// What can always be pressed, however far the rest is scrolled.
    fn bar(&self, cx: &mut Context<Self>) -> Div {
        let go = |to: fn() -> Went, cx: &Context<Self>| {
            let this = cx.entity();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                this.update(cx, |_, cx| cx.emit(to()));
            }
        };
        let favorite = self
            .whole
            .as_ref()
            .filter(|whole| whole.is_over)
            .map(|whole| {
                let (id, on) = (self.id, whole.details.item.favorite);
                let words = match on {
                    true => "Remove from favorites",
                    false => "Add to favorites",
                };
                let symbol = if on { "star-fill" } else { "star" };
                symbol_switch("favorite", symbol, words, on, cx).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        let command = Command::SetFavorite {
                            items: vec![id],
                            on: !on,
                        };
                        this.plop
                            .update(cx, |plop, cx| plop.run_and_tell(command, cx));
                    },
                ))
            });
        let is_scrolled = self.scroll.offset().y < px(0.);
        h_flex()
            .debug_selector(|| "bar".into())
            .flex_none()
            .px(px(MARGIN))
            .pt(px(20.))
            .pb(px(12.))
            .gap(px(8.))
            .border_b_1()
            .border_color(match is_scrolled {
                true => color(cx.colors().border),
                false => gpui::transparent_black(),
            })
            .child(plain_button("back", "Back", cx).on_click(go(|| Went::Back, cx)))
            .child(div().flex_1())
            .children(favorite)
            .child(
                symbol_button("before", "chevron-left", "The one before", cx)
                    .on_click(go(|| Went::On(false), cx)),
            )
            .child(
                symbol_button("after", "chevron-right", "The next one", cx)
                    .on_click(go(|| Went::On(true), cx)),
            )
    }

    /// What's known of a file that's shown `side` pixels large.
    fn look(&self, thumbnails: &mut Thumbnails, file: &ItemFile, side: f32) -> Option<Look> {
        thumbnails.look(&library::shot(file).file, side.ceil() as u32)
    }

    fn preview(&self, file: &ItemFile, look: Option<&Look>, height: f32, cx: &App) -> Div {
        let p = cx.colors();
        let place = v_flex()
            .relative()
            .w_full()
            .h(px(height))
            .items_center()
            .justify_center()
            .gap(px(10.))
            .rounded(px(16.))
            .overflow_hidden()
            .bg(color(p.surface))
            .border_1()
            .border_color(color(p.border));
        let is_missing = self.missing.contains(&file.position)
            || matches!(
                look,
                Some(Look::Icon {
                    is_missing: true,
                    ..
                })
            );
        let place = match look {
            _ if is_missing => place.child(icon("file-question-mark", p.muted, 56.)),
            None => place,
            Some(Look::Picture(image)) => place
                .child(
                    img(image.clone())
                        .size_full()
                        .rounded(px(15.))
                        .object_fit(ObjectFit::Contain),
                )
                .when(file.kind == Kind::Video, |s| {
                    s.child(super::tile::play_mark(200., cx))
                }),
            Some(Look::Icon { icon: found, .. }) => match found {
                Some(found) => place.child(
                    img(found.clone())
                        .size(px(96.))
                        .object_fit(ObjectFit::Contain),
                ),
                None => place.child(icon("file", p.muted, 72.)),
            },
        };
        let name = div()
            .max_w_full()
            .px(px(20.))
            .truncate()
            .child(plain(&file.name));
        place.when(!matches!(look, Some(Look::Picture(_))) || is_missing, |s| {
            s.child(name)
                .when(is_missing, |s| s.child(soft("Moved or deleted", cx)))
        })
    }

    /// The buttons for one file: opening it, showing it, or finding it again.
    fn file_buttons(
        &self,
        file: &ItemFile,
        has_words: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let id = self.id;
        let position = file.position;
        let name = plain(&file.name);
        let Some(path) = file.path.clone() else {
            return vec![];
        };
        if self.missing.contains(&position) {
            let find = cx.listener({
                let name = name.clone();
                move |this: &mut Self, _: &ClickEvent, _, cx| {
                    this.plop
                        .update(cx, |plop, cx| plop.locate(id, position, &name, cx));
                }
            });
            let button = plain_button(("locate", position as usize), "Find it…", cx)
                .accessibility_label(format!("Say where {name} is now"));
            return vec![button.on_click(find).into_any_element()];
        }
        let open = file.may_open.then(|| {
            let path = path.clone();
            let open = cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                let path = path.clone();
                this.plop
                    .update(cx, |plop, cx| plop.open_file(id, path, cx));
            });
            let key = ("open", position as usize);
            match has_words {
                true => main_button(key, "Open").on_click(open),
                false => {
                    symbol_button(key, "external-link", format!("Open {name}"), cx).on_click(open)
                }
            }
            .into_any_element()
        });
        let show = cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
            let path = path.clone();
            this.plop
                .update(cx, |plop, cx| plop.show_file(id, path, cx));
        });
        let key = ("show", position as usize);
        let show = match has_words {
            true => plain_button(key, "Show in folder", cx).on_click(show),
            false => symbol_button(key, "folder-open", format!("Show {name} in its folder"), cx)
                .on_click(show),
        };
        open.into_iter().chain([show.into_any_element()]).collect()
    }

    /// Everything that can be done with it as a whole.
    fn actions(&self, whole: &Whole, card: &Card, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = self.id;
        let files = &whole.details.files;
        let is_one = whole.is_over && files.len() == 1;
        let mut buttons = match &files[..] {
            [file] if is_one => self.file_buttons(file, true, cx),
            _ => vec![],
        };
        let offers = card.offers.iter().filter(|offer| match offer {
            // A single file's own buttons know whether it's still there.
            Offer::ShowInFolder => !is_one,
            Offer::Copy(Part::Photos) => self.missing.is_empty(),
            _ => true,
        });
        let copied = self.plop.read(cx).copied;
        buttons.extend(offers.map(|offer| {
            let words = match offer {
                Offer::Copy(part) if copied == Some((id, *part)) => "Copied",
                offer => offer_words(offer, card, files.len()),
            };
            let offer = offer.clone();
            let name = offer_name(&offer);
            let why_not = card.why_not_pause.filter(|_| offer == Offer::Pause);
            let button = plain_button(name, words, cx).unless(why_not, words);
            // Room for "Resume" too, so what's next to it stays where it is.
            let button = match name {
                "pause" => button.min_width(em(100.)),
                _ => button,
            };
            let button = button.on_click(cx.listener(move |this, click: &ClickEvent, _, cx| {
                // Pausing and going on share a button, so a double-click would do both.
                if click.click_count() > 1 && matches!(offer, Offer::Pause | Offer::Resume) {
                    return;
                }
                this.plop.update(cx, |plop, cx| take(plop, id, &offer, cx));
            }));
            div()
                .debug_selector(|| name.into())
                .child(button)
                .into_any_element()
        }));
        let row = h_flex().flex_wrap().gap(px(8.)).children(buttons);
        (!card.offers.is_empty() || !files.is_empty())
            .then(|| reach("actions", row).into_any_element())
    }

    fn file_row(
        &self,
        at: usize,
        file: &ItemFile,
        look: Option<&Look>,
        moved: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.colors();
        let is_chosen = self.chosen == at;
        let name = plain(&file.name);
        let is_missing = self.missing.contains(&file.position);
        let small = div()
            .flex_none()
            .size(px(SMALL_PICTURE))
            .flex()
            .items_center()
            .justify_center();
        let small = match look {
            Some(Look::Picture(image)) => small.child(
                img(image.clone())
                    .size_full()
                    .rounded(px(8.))
                    .object_fit(ObjectFit::Cover),
            ),
            Some(Look::Icon {
                icon: Some(found),
                is_missing,
            }) => small.child(
                img(found.clone())
                    .size(px(32.))
                    .object_fit(ObjectFit::Contain)
                    .when(*is_missing, |s| s.opacity(0.45)),
            ),
            Some(Look::Icon { icon: None, .. }) => small.child(icon("file", p.muted, 28.)),
            None => small,
        };
        let detail = match is_missing {
            true => "Moved or deleted".to_owned(),
            false => file_words(file.size, moved),
        };
        let words = if is_chosen { p.on_selected } else { p.text };
        let choose = div()
            .id(("file", at))
            .role(gpui::Role::Button)
            .aria_label(format!("{name}, {detail}. Show it large."))
            .tab_index(0)
            .cursor_pointer()
            .flex_1()
            .min_w_0()
            .p(px(4.))
            .rounded(px(12.))
            .border_2()
            .border_color(gpui::transparent_black())
            .focus_visible(|s| s.border_color(color(p.accent)))
            .when(is_chosen, |s| s.bg(color(p.selected)))
            .child(
                h_flex().gap(px(12.)).child(small).child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .text_color(color(words))
                        .child(super::tile::name(&name))
                        .child(
                            soft(detail, cx)
                                .font_features(steady_digits())
                                .when(is_chosen, |s| s.text_color(color(words))),
                        ),
                ),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.chosen = at;
                this.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }));
        let row = h_flex()
            .gap(px(8.))
            .child(choose)
            .children(self.file_buttons(file, false, cx));
        reach(("file row", at), row).into_any_element()
    }

    fn links(&self, card: &Card, cx: &mut Context<Self>) -> Option<Div> {
        let p = cx.colors();
        let id = self.id;
        let rows: Vec<_> = card
            .links
            .iter()
            .take(30)
            .enumerate()
            .map(|(n, link)| {
                let to = link.clone();
                let row = div()
                    .id(("link", n))
                    .role(gpui::Role::Link)
                    .aria_label(format!("Open {link}"))
                    .tab_index(0)
                    .cursor_pointer()
                    .p(px(6.))
                    .rounded(px(10.))
                    .border_2()
                    .border_color(gpui::transparent_black())
                    .focus_visible(|s| s.border_color(color(p.accent)))
                    .hover(|s| s.bg(color(p.pressed)))
                    .child(
                        h_flex()
                            .items_start()
                            .gap(px(10.))
                            .child(icon("globe", p.accent, 18.))
                            // The whole address, however long, so nobody is surprised by it.
                            .child(div().flex_1().min_w_0().underline().child(link.clone())),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let offer = Offer::OpenLink(to.clone());
                        this.plop.update(cx, |plop, cx| take(plop, id, &offer, cx));
                    }));
                reach(("link row", n), row)
            })
            .collect();
        (!rows.is_empty()).then(|| v_flex().gap(px(2.)).children(rows))
    }

    fn message(&self, card: &Card, cx: &App) -> Option<Div> {
        let p = cx.colors();
        let words = card.text.clone()?;
        let more = card.is_cut.then(|| {
            soft(
                match card.offers.contains(&Offer::Copy(Part::Text)) {
                    true => "This is only the beginning. Copy takes the whole message.",
                    false => "This is only the beginning.",
                },
                cx,
            )
        });
        Some(
            v_flex()
                .p(px(20.))
                .gap(px(12.))
                .rounded(px(16.))
                .bg(color(p.surface))
                .border_1()
                .border_color(color(p.border))
                .text_size(em(16.))
                .line_height(em(24.))
                .child(words)
                .children(more),
        )
    }

    /// How it's going or how it went. None for what simply arrived.
    fn standing(&self, whole: &Whole, card: &Card, cx: &App) -> Option<Div> {
        let direction = whole.details.item.direction;
        let (tone, how) = card.state.clone();
        if tone == Tone::Good && direction == Direction::Incoming {
            return None;
        }
        let shown = state(tone, how, cx)
            .font_features(steady_digits())
            .when(tone == Tone::Calm, |s| {
                s.text_color(color(cx.colors().text))
            });
        let progress = card.progress.map(|done| progress(direction, done, cx));
        // Its place is there all the while something moves, so nothing jumps when it's known.
        let pace = card.progress.filter(|_| card.why.is_none()).map(|_| {
            let words = match card.is_paused {
                true => present::percent(&whole.transfer),
                false => {
                    let known = [&card.rate, &card.time_left].into_iter().flatten();
                    known.cloned().collect::<Vec<_>>().join(", ")
                }
            };
            soft(words, cx)
                .debug_selector(|| "pace".into())
                .font_features(steady_digits())
                .line_height(em(20.))
                .min_h(em(20.))
        });
        let why = card.why.clone();
        let why = why.map(|why| soft(why, cx).line_height(em(20.)));
        Some(
            v_flex()
                .debug_selector(|| "standing".into())
                .gap(px(6.))
                .child(shown)
                .children(progress)
                .children(pace)
                .children(why),
        )
    }

    /// Who, when, how much and what happened.
    fn facts(&self, whole: &Whole, cx: &App) -> Div {
        let item = &whole.details.item;
        let direction = item.direction;
        let fact = |name: &'static str, what: AnyElement| {
            v_flex()
                .gap(px(1.))
                .child(soft(name, cx).text_size(em(13.)))
                .child(what)
        };
        let words = |words: String| div().min_w_0().child(words).into_any_element();
        let from = match direction {
            Direction::Incoming => "From",
            Direction::Outgoing => "To",
        };
        let also = present::also_received(&whole.details.also_received_by);
        let steps = (whole.details.history.len() > 1).then(|| {
            let rows = whole.details.history.iter().map(|step| {
                h_flex()
                    .gap(px(12.))
                    .justify_between()
                    .text_size(em(14.))
                    .child(state_words(step.state, direction))
                    .child(soft(dates::time_with_seconds(moment(step.at).time()), cx))
            });
            fact(
                "What happened",
                v_flex().gap(px(2.)).children(rows).into_any_element(),
            )
        });
        v_flex()
            .gap(px(14.))
            .child(
                fact(from, words(plain(&item.peer_name))).children(also.map(|words| {
                    let line = soft(words, cx);
                    line.debug_selector(|| "also received".into())
                })),
            )
            .child(fact("When", words(day_and_time(item.at))))
            .when(item.file_count > 0, |s| {
                let files = text::count(item.file_count as usize, "file", "files");
                let size = format!("{files}, {}", text::size(item.total_bytes));
                s.child(fact("Size", words(size)))
            })
            .children(item.folder.as_ref().map(|folder| {
                let place = fact("Saved in", words(folder.display().to_string()));
                place.debug_selector(|| "saved in".into())
            }))
            .children(steps)
    }

    /// How it goes or went in full, for someone who asks. None when nothing is known of it.
    fn transfer(&self, whole: &Whole, cx: &mut Context<Self>) -> Option<AnyElement> {
        let facts = pace::facts(&whole.transfer);
        if facts.is_empty() {
            return None;
        }
        let is_open = self.plop.read(cx).preferences.shows_transfer;
        let (symbol, spoken) = match is_open {
            true => ("chevron-up", "Hide the transfer details"),
            false => ("chevron-down", "Show the transfer details"),
        };
        let button = symbol_and_words("transfer", symbol, "Transfer details", cx)
            .accessibility_label(spoken)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.plop.update(cx, |plop, cx| {
                    plop.change(cx, |p| p.shows_transfer = !is_open);
                });
            }));
        let rows = facts.into_iter().map(|(name, words)| {
            h_flex()
                .items_start()
                .gap(px(12.))
                .text_size(em(14.))
                .line_height(em(20.))
                .child(soft(name, cx).flex_none().w(em(124.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_features(steady_digits())
                        .child(words),
                )
        });
        let list = is_open.then(|| {
            v_flex()
                .debug_selector(|| "transfer details".into())
                .gap(px(4.))
                .children(rows)
        });
        let content = v_flex()
            .gap(px(12.))
            .child(h_flex().child(button))
            .children(list);
        Some(reach("transfer", content).into_any_element())
    }

    fn removing(&self, whole: &Whole, cx: &mut Context<Self>) -> AnyElement {
        let is_received = whole.details.item.direction == Direction::Incoming;
        let delete = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
            this.ask_about(|_| Asking::Delete, cx);
        });
        let forget = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
            this.ask_about(|_| Asking::Forget, cx);
        });
        let row = h_flex()
            .flex_wrap()
            .gap(px(20.))
            .when(is_received, |s| {
                s.child(symbol_and_words("delete", "trash", DELETE, cx).on_click(delete))
            })
            .child(text_button("forget", FORGET).on_click(forget));
        reach("removing", row).into_any_element()
    }

    fn content(&self, width: f32, window: &Window, cx: &mut Context<Self>) -> Div {
        let Some(whole) = &self.whole else {
            return v_flex().children(
                self.problem
                    .clone()
                    .map(|words| widgets::status_line(Tone::Bad, words, cx)),
            );
        };
        let scale = window.scale_factor();
        let files = &whole.details.files;
        let card = card_of(&whole.transfer, true, &self.plop, cx);
        let item = &whole.details.item;
        let tags = &self.plop.read(cx).tags;
        let thing = library::thing(item, card.clone(), tags, item.at, &TimeZone::system());
        let title = match &thing.face {
            Face::Words { .. } => thing.title.clone(),
            Face::Link { site, .. } => site.clone(),
            // The message has its own place below.
            Face::Files { .. } => library::files_title(item),
        };
        let has_columns = width >= TWO_COLUMNS * cx.text_scale();
        let room = f32::from(window.viewport_size().height);
        let height = (room * 0.55).clamp(200., 640.);
        let chosen = files.get(self.chosen);
        let shown = files.iter().take(self.files_shown).enumerate();
        let shown = shown.filter(|_| files.len() > 1);
        let thumbnails = self.thumbnails.clone();
        let (large, small) = thumbnails.update(cx, |thumbnails, _| {
            thumbnails.begin();
            let large = chosen.and_then(|file| self.look(thumbnails, file, 1024.));
            let small: Vec<_> = shown
                .clone()
                .map(|(_, file)| self.look(thumbnails, file, SMALL_PICTURE * scale))
                .collect();
            thumbnails.finish();
            (large, small)
        });
        let preview = chosen.map(|file| self.preview(file, large.as_ref(), height, cx));
        let rows: Vec<_> = shown
            .zip(&small)
            .map(|((at, file), look)| {
                let moving = whole.transfer.files.get(at).filter(|_| !whole.is_over);
                let moved = moving.map(|file| file.done_bytes);
                self.file_row(at, file, look.as_ref(), moved, cx)
            })
            .collect();
        let hidden = files.len().saturating_sub(self.files_shown);
        let more = (hidden > 0).then(|| {
            let words = format!("Show {} more", hidden.min(FILES_SHOWN));
            let show = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
                this.files_shown += FILES_SHOWN;
                cx.notify();
            });
            h_flex()
                .gap(px(12.))
                .child(soft(format!("and {hidden} more"), cx))
                .child(text_button("more-files", words).on_click(show))
        });
        let left = v_flex()
            .min_w_0()
            .gap(px(16.))
            .children(preview)
            // A lone link is right below.
            .when(!matches!(thing.face, Face::Link { .. }), |s| {
                s.children(self.message(&card, cx))
            })
            .children(self.links(&card, cx))
            .when(!rows.is_empty(), |s| {
                s.child(v_flex().gap(px(4.)).children(rows).children(more))
            });
        let tags = whole.is_over.then(|| {
            v_flex()
                .gap(px(10.))
                .child(strong("Tags"))
                .child(self.tagging.clone())
        });
        // What's still on its way is looked at for how it goes, so that never needs scrolling.
        let is_above = !has_columns && !whole.is_over;
        let (above, beside) = match self.standing(whole, &card, cx) {
            standing if is_above => (standing, None),
            standing => (None, standing),
        };
        let facts = v_flex()
            .gap(px(14.))
            .children(beside)
            .child(self.facts(whole, cx));
        let right = v_flex()
            .min_w_0()
            .gap(px(24.))
            .child(facts)
            .children(self.transfer(whole, cx))
            .children(tags)
            .when(whole.is_over, |s| s.child(self.removing(whole, cx)));
        let title = v_flex()
            .gap(px(14.))
            .child(big(title, 22.).line_clamp(2).text_ellipsis())
            .children(self.actions(whole, &card, cx))
            .children(above);
        let content = v_flex().gap(px(20.)).child(title);
        match has_columns {
            true => content.child(
                h_flex()
                    .items_start()
                    .gap(px(32.))
                    .child(left.flex_1())
                    .child(right.flex_none().w(em(290.))),
            ),
            false => content.child(left).child(right.pt(px(8.))),
        }
    }
}

/// A file's size, and while it's on its way how much of it has moved.
fn file_words(size: u64, moved: Option<u64>) -> String {
    let words = text::size(size);
    match moved {
        None | Some(0) => words,
        Some(moved) if moved >= size => format!("{words}, done"),
        Some(moved) => {
            let part = u128::from(moved) * 100 / u128::from(size);
            format!("{words}, {part}%")
        }
    }
}

/// How much has moved, from 0 to 1.
fn progress(direction: Direction, done: f32, cx: &App) -> impl IntoElement + use<> {
    let p = cx.colors();
    let label = match direction {
        Direction::Incoming => "Arrived so far",
        Direction::Outgoing => "Sent so far",
    };
    div()
        .id("progress")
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

impl Render for Details {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let content = container_query(move |room, window, cx| {
            this.update(cx, |this, cx| {
                let width = f32::from(room.width) - 2. * MARGIN;
                let content = v_flex()
                    .px(px(MARGIN))
                    .pt(px(8.))
                    .pb(px(32.))
                    .child(this.content(width, window, cx));
                scroll("all of it", content).handle(this.scroll.clone())
            })
        });
        v_flex()
            .id("details")
            .debug_selector(|| "details".into())
            .size_full()
            .role(gpui::Role::Group)
            .aria_label("Details")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::press))
            .child(self.bar(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::file_words;

    #[test]
    fn a_file_says_how_much_of_it_has_moved() {
        assert_eq!(file_words(2048, None), "2.0 KB");
        assert_eq!(file_words(2048, Some(0)), "2.0 KB");
        assert_eq!(file_words(2048, Some(2047)), "2.0 KB, 99%");
        assert_eq!(file_words(2048, Some(2048)), "2.0 KB, done");
        assert_eq!(file_words(u64::MAX, Some(u64::MAX / 2)), "16777216 TB, 49%");
        assert_eq!(file_words(0, Some(0)), "0 bytes");
    }
}
