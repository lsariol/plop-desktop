//! What can be done with one thing or with several: the menu, and carrying it out.

use gpui::{
    ClickEvent, Context, DismissEvent, Entity, Focusable as _, Pixels, Point, Subscription, Window,
    point, px,
};
use gpui_component::Icon;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use plop_core::{Command, Direction, Id};

use super::{Items, Panel, Placed, Row};
use crate::app::{Asking, Plop};
use crate::present::{self, Card, Offer, Part};
use crate::removing::{self, DELETE, FORGET, Question};

pub(super) struct Menu {
    pub menu: Entity<PopupMenu>,
    pub at: Point<Pixels>,
    /// None for everything that's selected.
    about: Option<Id>,
    _closed: Subscription,
}

impl Items {
    /// Opens the menu for a thing, or for everything selected if it's among that. At the mouse, or
    /// on the thing itself.
    pub(super) fn open_menu(
        &mut self,
        id: Id,
        at: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.index_of(&id) else {
            return;
        };
        self.go_to(index);
        let at = at.unwrap_or_else(|| self.place_for_menu(index));
        let is_many = self.selected.len() > 1 || self.selecting.is_some();
        let is_one_of_many = is_many && self.selected.contains(&id);
        let why_not = self.why_not().filter(|_| is_one_of_many);
        let entries = match is_one_of_many {
            true => self.entries_for_all(),
            false => self.entries_for(id, index, cx),
        };
        let this = cx.entity().downgrade();
        let menu = PopupMenu::build(window, cx, |menu, _, _| {
            let menu = match why_not {
                Some(why) => menu.label(why).separator(),
                None => menu,
            };
            entries.into_iter().fold(menu, |menu, entry| match entry {
                None => menu.separator(),
                Some((words, act)) => {
                    let this = this.clone();
                    let act = std::rc::Rc::new(act);
                    let item = PopupMenuItem::new(words).disabled(why_not.is_some());
                    let item = match words {
                        DELETE => item.icon(Icon::empty().path("icons/trash.svg")),
                        _ => item,
                    };
                    menu.item(item.on_click(move |_: &ClickEvent, window, cx| {
                        let act = act.clone();
                        let _ = this.update(cx, |this, cx| act(this, window, cx));
                    }))
                }
            })
        });
        let closed = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.menu = None;
            // What was chosen may have moved the focus already.
            if this.details.is_none() && this.panel != Some(Panel::Tags) {
                this.focus.focus(window, cx);
            }
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.menu = Some(Menu {
            menu,
            at,
            about: (!is_one_of_many).then_some(id),
            _closed: closed,
        });
        cx.notify();
    }

    /// Closes the menu if it's about this, since what it says can't be done with it any more.
    pub(super) fn close_menu_of(&self, id: &Id, cx: &mut Context<Self>) {
        if let Some(open) = self.menu.as_ref().filter(|m| m.about.as_ref() == Some(id)) {
            open.menu.update(cx, |_, cx| cx.emit(DismissEvent));
        }
    }

    pub(super) fn entries_for(&self, id: Id, index: usize, cx: &Context<Self>) -> Vec<Entry> {
        let Some(item) = self.item(index, cx) else {
            return vec![];
        };
        let card = self.card(&item, cx);
        let mut entries = vec![entry("Details", move |this, window, cx| {
            this.open_thing(id, window, cx);
        })];
        if let [file] = &item.files[..]
            && file.may_open
            && let Some(path) = file.path.clone()
        {
            entries.push(entry("Open", move |this, _, cx| {
                let path = path.clone();
                this.plop
                    .update(cx, |plop, cx| plop.open_file(id, path, cx));
            }));
        }
        let offers = card.offers.iter();
        let offers = offers.filter(|o| **o != Offer::Pause || card.why_not_pause.is_none());
        entries.extend(offers.map(|offer| {
            let words = offer_words(offer, &card, item.file_count as usize);
            let offer = offer.clone();
            entry(words, move |this, _, cx| {
                this.plop.update(cx, |plop, cx| take(plop, id, &offer, cx));
            })
        }));
        if self.is_on_way(&id) {
            return entries;
        }
        let (favorite, read) = (item.favorite, item.read);
        entries.push(None);
        entries.push(entry("Tags…", move |this, window, cx| {
            let place = this.index_of(&id).and_then(|index| this.place_at(index));
            if let Some(place) = place {
                this.select(Some((place.thing, place.thing)), cx);
                this.is_for_tags = true;
                this.tag_selected(window, cx);
            }
        }));
        let words = match favorite {
            true => "Remove from favorites",
            false => "Add to favorites",
        };
        entries.push(entry(words, move |this, _, cx| {
            this.set_favorite(vec![id], !favorite, cx);
        }));
        if self.direction == Direction::Incoming {
            let words = if read { "Mark as new" } else { "Mark as seen" };
            entries.push(entry(words, move |this, _, cx| {
                this.set_read(vec![id], !read, cx);
            }));
        }
        entries.push(None);
        if self.direction == Direction::Incoming {
            entries.push(entry(DELETE, move |this, _, cx| {
                this.ask_about(vec![id], Asking::Delete, cx);
            }));
        }
        entries.push(entry(FORGET, move |this, _, cx| {
            this.ask_about(vec![id], Asking::Forget, cx);
        }));
        entries
    }

    fn entries_for_all(&self) -> Vec<Entry> {
        let mut entries = vec![
            entry("Tags…", Self::tag_selected),
            for_all("Add to favorites", |this, chosen, cx| {
                this.set_favorite(chosen, true, cx);
            }),
            for_all("Remove from favorites", |this, chosen, cx| {
                this.set_favorite(chosen, false, cx);
            }),
        ];
        if self.direction == Direction::Incoming {
            entries.push(for_all("Mark as seen", |this, chosen, cx| {
                this.set_read(chosen, true, cx);
            }));
            entries.push(for_all("Mark as new", |this, chosen, cx| {
                this.set_read(chosen, false, cx);
            }));
        }
        entries.push(None);
        if self.direction == Direction::Incoming {
            entries.push(for_all(DELETE, |this, chosen, cx| {
                this.ask_about(chosen, Asking::Delete, cx);
            }));
        }
        entries.push(for_all(FORGET, |this, chosen, cx| {
            this.ask_about(chosen, Asking::Forget, cx);
        }));
        entries
    }

    fn ask_about(&self, items: Vec<Id>, asking: Question, cx: &mut Context<Self>) {
        let direction = self.direction;
        self.plop
            .update(cx, |plop, cx| plop.ask_about(items, direction, asking, cx));
    }

    pub(super) fn ask_to_remove(&self, id: Id, cx: &mut Context<Self>) {
        if !self.is_on_way(&id) {
            self.ask_to_remove_all(vec![id], cx);
        }
    }

    pub(super) fn ask_to_remove_selected(&self, cx: &mut Context<Self>) {
        if let Some(chosen) = self.chosen() {
            self.ask_to_remove_all(chosen, cx);
        }
    }

    /// What the Delete key and the symbol above the list do.
    pub(super) fn ask_to_remove_all(&self, items: Vec<Id>, cx: &mut Context<Self>) {
        self.ask_about(items, removing::main_question(self.direction), cx);
    }

    pub(super) fn place_for_menu(&self, index: usize) -> Point<Pixels> {
        let origin = self.scroll.bounds().origin;
        let Some(Placed {
            top,
            height,
            row: Row::Things(first, _),
        }) = self.shelf.row_of(index)
        else {
            return origin;
        };
        let across = (index - first) as f32 * (self.shelf.width + self.shelf.gap);
        let left = self.shelf.margin + across + 24.;
        origin + point(px(left), px(top - self.top() + height.min(72.) - 24.))
    }
}

type Act = Box<dyn Fn(&mut Items, &mut Window, &mut Context<Items>)>;
/// A line of the menu. None is a line between two groups.
type Entry = Option<(&'static str, Act)>;

fn entry(
    words: &'static str,
    act: impl Fn(&mut Items, &mut Window, &mut Context<Items>) + 'static,
) -> Entry {
    Some((words, Box::new(act)))
}

/// Something to do with everything that's selected.
fn for_all(words: &'static str, act: fn(&mut Items, Vec<Id>, &mut Context<Items>)) -> Entry {
    entry(words, move |this, _, cx| {
        if let Some(chosen) = this.chosen() {
            act(this, chosen, cx);
        }
    })
}

/// Does what an offer says, with the whole thing.
pub fn take(plop: &mut Plop, id: Id, offer: &Offer, cx: &mut Context<Plop>) {
    match offer {
        Offer::OpenLink(link) => {
            plop.mark_read(vec![id]);
            cx.open_url(link);
        }
        Offer::Copy(part) => {
            let part = *part;
            plop.with_whole(id, cx, move |plop, whole, cx| {
                if let Some(transfer) = whole {
                    plop.copy(&transfer, part, cx);
                }
            });
        }
        Offer::ShowInFolder => plop.with_whole(id, cx, |plop, whole, cx| {
            if let Some(transfer) = whole {
                plop.open_folder_of(&transfer, cx);
            }
        }),
        Offer::TryAgain => plop.run_and_tell(Command::Retry { transfer: id }, cx),
        Offer::Pause => plop.run_and_tell(Command::Pause { transfer: id }, cx),
        Offer::Resume => plop.run_and_tell(Command::Resume { transfer: id }, cx),
        Offer::Redirect => plop.ask_to_redirect(id, cx),
        Offer::AllowDirect => plop.run_and_tell(Command::SetDirect { on: true }, cx),
        Offer::Decline => plop.run_and_tell(Command::Decline { transfer: id }, cx),
        Offer::Cancel => plop.run_and_tell(Command::Cancel { transfer: id }, cx),
        Offer::SendAgain => plop.send_again(id, cx),
    }
}

/// The same button for as long as it does the same, whatever else comes and goes.
pub fn offer_name(offer: &Offer) -> &'static str {
    match offer {
        Offer::OpenLink(_) => "open link",
        Offer::Copy(Part::Text) => "copy text",
        Offer::Copy(Part::Photos) => "copy photos",
        Offer::ShowInFolder => "show in folder",
        Offer::TryAgain => "try again",
        Offer::Pause | Offer::Resume => "pause",
        Offer::Redirect => "redirect",
        Offer::AllowDirect => "allow direct",
        Offer::Decline => "decline",
        Offer::Cancel => "cancel",
        Offer::SendAgain => "send again",
    }
}

pub fn offer_words(offer: &Offer, card: &Card, files: usize) -> &'static str {
    match offer {
        Offer::OpenLink(_) => "Open link",
        Offer::Copy(part) => {
            let copies = card.offers.iter().filter(|o| matches!(o, Offer::Copy(_)));
            present::copy_words(*part, files, copies.count() == 1)
        }
        Offer::ShowInFolder => "Show in folder",
        Offer::TryAgain => "Try again",
        Offer::Pause => "Pause",
        Offer::Resume => "Resume",
        Offer::Redirect if card.is_redirected => "Change where it goes…",
        Offer::Redirect => "Send to another device…",
        Offer::AllowDirect => "Allow direct connections",
        Offer::Decline => "Don't receive",
        Offer::Cancel => "Cancel",
        Offer::SendAgain => "Send again",
    }
}
