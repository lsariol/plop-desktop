//! What's selected. Much of it may be far away in the list, so what the page has to know about it
//! is kept here.

use std::cell::OnceCell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use plop_core::{Cursor, Id, Item};

use crate::ui::tagging::{Worn, worn_by};

/// Something selected, as it was read last.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Chosen {
    at: i64,
    favorite: bool,
    read: bool,
    tags: Vec<Id>,
}

/// What's true for all of it.
#[derive(Debug, PartialEq, Eq)]
pub struct Sum {
    pub ids: Rc<[Id]>,
    pub all_favorite: bool,
    pub all_read: bool,
    pub worn: Vec<Worn>,
}

#[derive(Default)]
pub struct Selection {
    things: HashMap<Id, Chosen>,
    /// Worked out when it's asked for, once for each change.
    sum: OnceCell<Rc<Sum>>,
}

impl Selection {
    pub fn len(&self) -> usize {
        self.things.len()
    }

    pub fn is_empty(&self) -> bool {
        self.things.is_empty()
    }

    pub fn contains(&self, id: &Id) -> bool {
        self.things.contains_key(id)
    }

    #[cfg(test)]
    pub fn ids(&self) -> impl Iterator<Item = &Id> {
        self.things.keys()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn add(&mut self, item: &Item) {
        let chosen = Chosen {
            at: item.at,
            favorite: item.favorite,
            read: item.read,
            tags: item.tags.clone(),
        };
        self.things.insert(item.id, chosen);
        self.sum.take();
    }

    /// Takes something out. False if it wasn't there.
    pub fn remove(&mut self, id: &Id) -> bool {
        self.sum.take();
        self.things.remove(id).is_some()
    }

    /// Something started over with another ID.
    pub fn replace(&mut self, old: &Id, new: Cursor) {
        if let Some(chosen) = self.things.remove(old) {
            let chosen = Chosen {
                at: new.at,
                ..chosen
            };
            self.things.insert(new.id, chosen);
            self.sum.take();
        }
    }

    /// Adds what was found, except for what was taken out meanwhile.
    pub fn take_in(&mut self, found: Self, without: &HashSet<Id>) {
        let wanted = found.things.into_iter();
        self.things
            .extend(wanted.filter(|(id, _)| !without.contains(id)));
        self.sum.take();
    }

    /// Takes over how these are now. The ones that weren't found again aren't selected any more.
    pub fn look_again(&mut self, things: &[Cursor], found: &Self) {
        for thing in things {
            if let Entry::Occupied(mut known) = self.things.entry(thing.id) {
                match found.things.get(&thing.id) {
                    Some(now) => {
                        known.insert(now.clone());
                    }
                    None => {
                        known.remove();
                    }
                }
            }
        }
        self.sum.take();
    }

    pub fn thing(&self, id: &Id) -> Option<Cursor> {
        let at = self.things.get(id)?.at;
        Some(Cursor { at, id: *id })
    }

    /// Only what's in the library counts: the rest can't be tagged or removed yet.
    pub fn sum(&self, on_way: &[Cursor]) -> Rc<Sum> {
        let sum = self.sum.get_or_init(|| {
            let on_way: HashSet<Id> = on_way.iter().map(|thing| thing.id).collect();
            let over = self.things.iter().filter(|(id, _)| !on_way.contains(id));
            let mut ids: Vec<Id> = over.clone().map(|(id, _)| *id).collect();
            ids.sort_unstable();
            let is_any = !ids.is_empty();
            Rc::new(Sum {
                ids: ids.into(),
                all_favorite: is_any && over.clone().all(|(_, chosen)| chosen.favorite),
                all_read: is_any && over.clone().all(|(_, chosen)| chosen.read),
                worn: worn_by(over.map(|(_, chosen)| &chosen.tags[..])),
            })
        });
        sum.clone()
    }

    /// What's on its way changed.
    pub fn count_again(&mut self) {
        self.sum.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::item_of;
    use crate::present::tests::{arrived, id};

    #[test]
    fn what_is_true_for_all_is_worked_out_once_for_each_change() {
        let item = |number, favorite| {
            let mut item = item_of(&arrived(number, Some("hi"), &[]));
            (item.favorite, item.tags) = (favorite, vec![id(9)]);
            item
        };
        let mut selection = Selection::default();
        assert!(!selection.sum(&[]).all_favorite, "nothing isn't all");
        selection.add(&item(1, true));
        let sum = selection.sum(&[]);
        assert!(sum.all_favorite && sum.worn[0].by_all);
        assert!(Rc::ptr_eq(&sum, &selection.sum(&[])));
        selection.add(&item(2, false));
        assert!(!selection.sum(&[]).all_favorite);
        // One that's still on its way can't be changed yet.
        selection.count_again();
        let on_way = selection.thing(&id(2)).unwrap();
        let sum = selection.sum(&[on_way]);
        assert_eq!((&sum.ids[..], sum.all_favorite), (&[id(1)][..], true));
    }
}
