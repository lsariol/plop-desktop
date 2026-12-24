//! What makes two names the same tag, and what each change does to the list. The server follows
//! the same rules, but its answer counts.

use std::collections::BTreeMap;

use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use plop_protocol::Id;
use plop_protocol::limits::MAX_TAG_LENGTH;
use serde::{Deserialize, Deserializer, Serialize};

/// A name as it's stored: composed, without control characters, and with single spaces only
/// between words. It can still be empty or too long.
pub(crate) fn clean(name: &str) -> String {
    let words: Vec<String> = name
        .split_whitespace()
        .map(|word| word.chars().filter(|c| !c.is_control()).collect())
        .filter(|word: &String| !word.is_empty())
        .collect();
    let composed = ComposingNormalizerBorrowed::new_nfc();
    composed.normalize(&words.join(" ")).into_owned()
}

/// A name that came from elsewhere, cut where it's too long. None if nothing is left of it.
pub(crate) fn fit(name: &str) -> Option<String> {
    let cut: String = clean(name).chars().take(MAX_TAG_LENGTH).collect();
    let name = cut.trim_end().to_owned();
    (!name.is_empty()).then_some(name)
}

/// Cleaned names, each tag once.
pub(crate) fn unique(names: &[String]) -> Vec<String> {
    let mut unique: Vec<String> = vec![];
    for name in names.iter().map(|name| clean(name)) {
        if !name.is_empty() && !unique.iter().any(|known| key(known) == key(&name)) {
            unique.push(name);
        }
    }
    unique
}

/// Two cleaned names with the same key are the same tag.
pub(crate) fn key(name: &str) -> String {
    name.to_lowercase()
}

/// A text without case and accents, for finding things.
pub(crate) fn fold(text: &str) -> String {
    let plain = DecomposingNormalizerBorrowed::new_nfd().normalize(text);
    let is_accent = |c: &char| ('\u{300}'..='\u{36f}').contains(c);
    let plain: String = plain.chars().filter(|c| !is_accent(c)).collect();
    plain.to_lowercase()
}

/// A change the server hears about, written as the protocol does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Change {
    Create {
        id: Id,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default)]
        pinned: bool,
    },
    #[serde(rename = "change")]
    Edit {
        id: Id,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// What's left out stays, and null removes it.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "even_null"
        )]
        color: Option<Option<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pinned: Option<bool>,
    },
    Merge {
        id: Id,
        into: Id,
    },
    Delete {
        id: Id,
    },
}

fn even_null<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

impl Change {
    pub fn id(&self) -> Id {
        match self {
            Self::Create { id, .. }
            | Self::Edit { id, .. }
            | Self::Merge { id, .. }
            | Self::Delete { id } => *id,
        }
    }

    /// Whether it needs this tag to be there.
    pub fn needs(&self, tag: &Id) -> bool {
        self.id() == *tag || matches!(self, Self::Merge { into, .. } if into == tag)
    }

    /// The same change about another tag, which took the place of `old`.
    pub fn about(mut self, old: &Id, new: &Id) -> Self {
        let swap = |id: &mut Id| {
            if id == old {
                *id = *new;
            }
        };
        match &mut self {
            Self::Create { id, .. } | Self::Edit { id, .. } | Self::Delete { id } => swap(id),
            Self::Merge { id, into } => {
                swap(id);
                swap(into);
            }
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Known {
    pub name: String,
    pub color: Option<String>,
    pub pinned: bool,
    /// Itself while it's live, the tag that took its place, or none when it's deleted.
    pub stands_for: Option<Id>,
}

/// Every tag that items here may have.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct List(pub BTreeMap<Id, Known>);

impl List {
    pub fn live(&self) -> impl Iterator<Item = (&Id, &Known)> {
        self.0
            .iter()
            .filter(|(id, tag)| tag.stands_for == Some(**id))
    }

    /// The live tag an ID means now.
    pub fn live_id(&self, id: &Id) -> Option<Id> {
        self.0.get(id)?.stands_for
    }

    /// The live tag with a cleaned name.
    pub fn named(&self, name: &str) -> Option<Id> {
        let wanted = key(name);
        let mut live = self.live();
        live.find(|(_, tag)| key(&tag.name) == wanted)
            .map(|(id, _)| *id)
    }

    /// Does what the server would. One it would refuse changes nothing.
    pub fn apply(&mut self, change: &Change) {
        match change {
            Change::Create {
                id,
                name,
                color,
                pinned,
            } => {
                let stands_for = Some(self.named(name).unwrap_or(*id));
                self.0.entry(*id).or_insert(Known {
                    name: name.clone(),
                    color: color.clone(),
                    pinned: *pinned,
                    stands_for,
                });
            }
            Change::Edit {
                id,
                name,
                color,
                pinned,
            } => {
                let Some(live) = self.live_id(id) else { return };
                if let Some(name) = name
                    && self.named(name).is_some_and(|other| other != live)
                {
                    return;
                }
                let tag = self.0.get_mut(&live).expect("live tags are in the list");
                if let Some(name) = name {
                    tag.name.clone_from(name);
                }
                if let Some(color) = color {
                    tag.color.clone_from(color);
                }
                tag.pinned = pinned.unwrap_or(tag.pinned);
            }
            Change::Merge { id, into } => {
                let (Some(from), Some(into)) = (self.live_id(id), self.live_id(into)) else {
                    return;
                };
                self.replace(from, Some(into));
            }
            Change::Delete { id } => {
                if let Some(from) = self.live_id(id) {
                    self.replace(from, None);
                }
            }
        }
    }

    fn replace(&mut self, from: Id, by: Option<Id>) {
        let meant = self.0.values_mut().filter(|t| t.stands_for == Some(from));
        meant.for_each(|tag| tag.stands_for = by);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(number: u8) -> Id {
        plop_protocol::Fixed([number; 16])
    }

    fn create(number: u8, name: &str) -> Change {
        Change::Create {
            id: id(number),
            name: name.into(),
            color: None,
            pinned: false,
        }
    }

    fn rename(number: u8, name: &str) -> Change {
        Change::Edit {
            id: id(number),
            name: Some(name.into()),
            color: None,
            pinned: None,
        }
    }

    fn merge(number: u8, into: u8) -> Change {
        Change::Merge {
            id: id(number),
            into: id(into),
        }
    }

    fn list(changes: &[Change]) -> List {
        let mut list = List::default();
        changes.iter().for_each(|change| list.apply(change));
        list
    }

    fn names(list: &List) -> Vec<&str> {
        list.live().map(|(_, tag)| tag.name.as_str()).collect()
    }

    #[test]
    fn names_are_cleaned_as_the_server_does() {
        for (given, want) in [
            ("  Trip \t to\u{a0}\u{2003}Rome \n", "Trip to Rome"),
            ("Cafe\u{301}", "Café"),
            ("a\u{7}b", "ab"),
            ("\u{0} \u{1f}", ""),
        ] {
            assert_eq!(clean(given), want, "{given:?}");
        }
        assert_eq!(fit(" "), None);
        let long = format!("{} {}", "ä".repeat(49), "b".repeat(20));
        assert_eq!(fit(&long).unwrap(), "ä".repeat(49), "no space at the end");
        assert_eq!(key("CAFÉ"), key("café"));
        assert_ne!(key("Cafe"), key("Café"), "accents tell tags apart");
        assert_eq!(fold("CAFE\u{301} Ångström"), "cafe angstrom");
    }

    #[test]
    fn a_new_tag_with_a_live_name_means_the_one_thats_there() {
        let mut list = list(&[create(1, "Work"), create(2, "WORK")]);
        assert_eq!(names(&list), ["Work"]);
        assert_eq!(list.live_id(&id(2)), Some(id(1)));
        list.apply(&rename(2, "Job"));
        assert_eq!(
            names(&list),
            ["Job"],
            "whatever is done to it is done to that one"
        );
    }

    #[test]
    fn a_taken_name_changes_nothing_but_another_spelling_of_its_own_does() {
        let mut list = list(&[create(1, "Work"), create(2, "Home")]);
        list.apply(&rename(2, "work"));
        assert_eq!(names(&list), ["Work", "Home"]);
        list.apply(&rename(1, "WORK"));
        assert_eq!(names(&list), ["WORK", "Home"]);
    }

    #[test]
    fn merged_tags_follow_and_deleted_ones_stay_gone() {
        let start = [create(1, "A"), create(2, "B"), create(3, "C")];
        let mut list = list(&start);
        list.apply(&merge(1, 2));
        list.apply(&merge(2, 3));
        assert_eq!(list.live_id(&id(1)), Some(id(3)));
        list.apply(&merge(3, 3));
        assert_eq!(names(&list), ["C"], "into itself is nothing");
        list.apply(&merge(3, 9));
        assert_eq!(names(&list), ["C"], "nor into one that isn't there");
        list.apply(&Change::Delete { id: id(3) });
        assert!(names(&list).is_empty());
        assert_eq!(list.live_id(&id(1)), None);
        list.apply(&create(1, "A"));
        assert_eq!(list.live_id(&id(1)), None, "an ID never comes back");
    }

    #[test]
    fn changes_are_written_as_the_protocol_does() {
        let json = |change: &Change| serde_json::to_value(change).unwrap();
        let red = Change::Edit {
            id: id(0),
            name: None,
            color: Some(None),
            pinned: None,
        };
        let zero = "AAAAAAAAAAAAAAAAAAAAAA";
        let want = serde_json::json!({"op": "change", "id": zero, "color": null});
        assert_eq!(json(&red), want);
        assert_eq!(serde_json::from_value::<Change>(want).unwrap(), red);
        let want = serde_json::json!({"op": "create", "id": zero, "name": "A", "pinned": false});
        assert_eq!(json(&create(0, "A")), want);
        let want = serde_json::json!({"op": "merge", "id": zero, "into": zero});
        assert_eq!(json(&merge(0, 0)), want);
        assert_eq!(merge(1, 2).about(&id(2), &id(3)), merge(1, 3));
    }
}
