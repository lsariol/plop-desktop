//! What can be done with one thing or with several: the menu, and carrying it out.

use gpui::{
    ClickEvent, Context, DismissEvent, Entity, Focusable as _, Pixels, Point, Subscription, Window,
    point, px,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use plop_core::{Command, Direction, Id, TransferState};

use super::{Items, Panel, Placed, Row};
use crate::app::{Asking, Plop};
use crate::present::{self, Card, Offer};

pub(super) struct Menu {
    pub menu: Entity<PopupMenu>,
    pub at: Point<Pixels>,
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
        (self.current, self.going) = (Some(id), None);
        let at = at.unwrap_or_else(|| self.place_for_menu(index));
        let is_one_of_many = self.selected.len() > 1 && self.selected.contains(&id);
        let entries = match is_one_of_many {
            true => self.entries_for_all(),
            false => self.entries_for(id, index, cx),
        };
        let this = cx.entity().downgrade();
        let menu = PopupMenu::build(window, cx, |menu, _, _| {
            entries.into_iter().fold(menu, |menu, entry| match entry {
                None => menu.separator(),
                Some((words, act)) => {
                    let this = this.clone();
                    let act = std::rc::Rc::new(act);
                    menu.item(PopupMenuItem::new(words).on_click(
                        move |_: &ClickEvent, window, cx| {
                            let act = act.clone();
                            let _ = this.update(cx, |this, cx| act(this, window, cx));
                        },
                    ))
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
            _closed: closed,
        });
        cx.notify();
    }

    fn entries_for(&self, id: Id, index: usize, cx: &Context<Self>) -> Vec<Entry> {
        let Some(item) = self.item(index, cx) else {
            return vec![];
        };
        let card = self.card(&item, cx);
        let mut entries = vec![entry("Details", move |this, window, cx| {
            this.show(id, window, cx);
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
        entries.extend(card.offers.iter().map(|offer| {
            let words = offer_words(offer, &card, item.file_count as usize);
            let offer = offer.clone();
            entry(words, move |this, _, cx| {
                this.plop.update(cx, |plop, cx| take(plop, id, &offer, cx));
            })
        }));
        if self.way.contains(&id) {
            return entries;
        }
        let (favorite, read) = (item.favorite, item.read);
        entries.push(None);
        entries.push(entry("Tags…", move |this, window, cx| {
            this.selected = [id].into();
            this.anchor = Some(id);
            this.tag_selected(window, cx);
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
        entries.push(entry("Remove from the list…", move |this, _, cx| {
            this.ask(Asking::Forget(vec![id]), cx);
        }));
        if self.direction == Direction::Incoming
            && item.file_count > 0
            && item.state == TransferState::Delivered
        {
            entries.push(entry("Delete files…", move |this, _, cx| {
                this.ask(Asking::DeleteFiles(vec![id]), cx);
            }));
        }
        entries
    }

    fn entries_for_all(&self) -> Vec<Entry> {
        let mut entries = vec![
            entry("Tags…", Self::tag_selected),
            entry("Add to favorites", |this, _, cx| {
                this.set_favorite(this.selected_ids(), true, cx);
            }),
            entry("Remove from favorites", |this, _, cx| {
                this.set_favorite(this.selected_ids(), false, cx);
            }),
        ];
        if self.direction == Direction::Incoming {
            entries.push(entry("Mark as seen", |this, _, cx| {
                this.set_read(this.selected_ids(), true, cx);
            }));
            entries.push(entry("Mark as new", |this, _, cx| {
                this.set_read(this.selected_ids(), false, cx);
            }));
        }
        entries.push(None);
        entries.push(entry("Remove from the list…", |this, _, cx| {
            this.ask(Asking::Forget(this.selected_ids()), cx);
        }));
        if self.direction == Direction::Incoming {
            entries.push(entry("Delete files…", |this, _, cx| {
                this.ask(Asking::DeleteFiles(this.selected_ids()), cx);
            }));
        }
        entries
    }

    pub(super) fn ask(&self, asking: Asking, cx: &mut Context<Self>) {
        self.plop.update(cx, |plop, cx| plop.ask(Some(asking), cx));
    }

    /// Asks about removing a thing, or all that's selected.
    pub(super) fn ask_to_remove(&self, id: Id, cx: &mut Context<Self>) {
        let items = match self.selected.is_empty() {
            true if self.way.contains(&id) => return,
            true => vec![id],
            false if self.selecting.is_some() => return,
            false => self.selected_ids(),
        };
        self.ask_to_remove_all(items, cx);
    }

    pub(super) fn ask_to_remove_all(&self, items: Vec<Id>, cx: &mut Context<Self>) {
        self.ask(Asking::Forget(items), cx);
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
        Offer::Decline => plop.run_and_tell(Command::Decline { transfer: id }, cx),
        Offer::Cancel => plop.run_and_tell(Command::Cancel { transfer: id }, cx),
        Offer::SendAgain => plop.send_again(id, cx),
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
        Offer::Decline => "Don't receive",
        Offer::Cancel => "Cancel",
        Offer::SendAgain => "Send again",
    }
}
