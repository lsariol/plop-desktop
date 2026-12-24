//! An account's list of tags, and the protocol's rules about changing it.

use icu_normalizer::ComposingNormalizerBorrowed;
use plop_protocol::Id;
use serde::Serialize;
use serde_json::{Map, Value, json};

const MOST_CHANGES: usize = 100;
const MOST_LIVE: usize = 500;
const LONGEST_NAME: usize = 50;

/// One of an account's tags, as the API gives it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Tag {
    pub id: Id,
    pub name: String,
    pub color: Option<String>,
    pub pinned: bool,
    pub revision: i64,
    /// `live`, `deleted` or `merged`.
    pub state: &'static str,
    pub merged_into: Option<Id>,
}

/// Why a change was refused, and the tag that's in the way.
type Refused = (&'static str, Option<Box<Tag>>);

#[derive(Clone)]
pub(crate) struct Tags {
    pub revision: i64,
    /// Changes up to this revision may be missing.
    forgotten: i64,
    pub list: Vec<Tag>,
    pub most: usize,
}

impl Default for Tags {
    fn default() -> Self {
        Self {
            revision: 0,
            forgotten: 0,
            list: vec![],
            most: MOST_LIVE,
        }
    }
}

impl Tags {
    pub fn after(&self, after: Option<i64>) -> Value {
        let known = after.filter(|after| (self.forgotten..=self.revision).contains(after));
        let is_wanted = |tag: &&Tag| match known {
            Some(after) => tag.revision > after,
            None => tag.state != "deleted",
        };
        let mut tags: Vec<&Tag> = self.list.iter().filter(is_wanted).collect();
        tags.sort_by_key(|tag| tag.revision);
        json!({"revision": self.revision, "complete": known.is_none(), "tags": tags})
    }

    /// Carries out changes in order. None if there are none, or too many at once.
    pub fn change(&mut self, changes: &[Value]) -> Option<Value> {
        if changes.is_empty() || changes.len() > MOST_CHANGES {
            return None;
        }
        let results = changes.iter().map(|change| match self.apply(change) {
            Ok(tag) => json!({ "tag": tag }),
            Err((code, tag)) => {
                let message = format!("The fake server says {code}.");
                let mut result = json!({"error": {"code": code, "message": message}});
                if let Some(tag) = tag {
                    result["tag"] = json!(tag);
                }
                result
            }
        });
        let results: Vec<Value> = results.collect();
        Some(json!({"revision": self.revision, "results": results}))
    }

    /// Drops the tags that are gone, as the server does after a while.
    pub fn forget_gone(&mut self) {
        let gone = self.list.iter().filter(|tag| tag.state != "live");
        self.forgotten = gone.map(|t| t.revision).max().unwrap_or(self.forgotten);
        self.list.retain(|tag| tag.state == "live");
    }

    pub fn forget_changes(&mut self) {
        self.revision += 1;
        self.forgotten = self.revision;
    }

    fn apply(&mut self, change: &Value) -> Result<Tag, Refused> {
        const INVALID: Refused = ("invalid_request", None);
        let change = change.as_object().ok_or(INVALID)?;
        let id = |field| {
            let id = change.get(field).ok_or(INVALID)?;
            serde_json::from_value::<Id>(id.clone()).map_err(|_| INVALID)
        };
        let (op, id, into) = (
            change.get("op").and_then(Value::as_str),
            id("id")?,
            id("into"),
        );
        let fields = match op {
            Some("create" | "change") => Fields::read(change, op == Some("create"))?,
            Some("merge") if into.as_ref().is_ok_and(|into| *into != id) => Fields::default(),
            Some("delete") => Fields::default(),
            _ => return Err(INVALID),
        };
        let known = self.list.iter().find(|tag| tag.id == id).cloned();
        let mut tag = match (op, known) {
            (Some("create"), None) => return self.create(id, fields),
            (_, None) => return Err(("not_found", None)),
            // Done before, or too late.
            (Some("create"), Some(tag)) => return Ok(tag),
            (_, Some(tag)) if tag.state != "live" => return Ok(tag),
            (_, Some(tag)) => tag,
        };
        match op {
            Some("change") => {
                let before = tag.clone();
                fields.apply_to(&mut tag);
                if tag == before {
                    return Ok(tag);
                }
                let same = self.named(&tag.name).filter(|same| same.id != tag.id);
                if same.is_some() {
                    return Err(("conflict", same.map(Box::new)));
                }
            }
            Some("merge") => {
                let find = |id| self.list.iter().find(|tag| tag.id == id);
                let into = find(into?).and_then(|into| find(into.merged_into.unwrap_or(into.id)));
                let into = into.filter(|into| into.state == "live");
                let into = into.ok_or(("not_found", None))?.id;
                if into == id {
                    return Ok(tag);
                }
                (tag.state, tag.merged_into) = ("merged", Some(into));
                let tag = self.save(tag);
                let followed = self.list.iter().filter(|t| t.merged_into == Some(id));
                for mut follower in followed.cloned().collect::<Vec<_>>() {
                    follower.merged_into = Some(into);
                    self.save(follower);
                }
                return Ok(tag);
            }
            _ => tag.state = "deleted",
        }
        Ok(self.save(tag))
    }

    fn create(&mut self, id: Id, fields: Fields) -> Result<Tag, Refused> {
        let mut tag = Tag {
            id,
            name: String::new(),
            color: None,
            pinned: false,
            revision: 0,
            state: "live",
            merged_into: None,
        };
        fields.apply_to(&mut tag);
        if let Some(same) = self.named(&tag.name) {
            return Ok(same);
        }
        if self.list.iter().filter(|tag| tag.state == "live").count() >= self.most {
            return Err(("quota_full", None));
        }
        Ok(self.save(tag))
    }

    fn named(&self, name: &str) -> Option<Tag> {
        let is_same =
            |tag: &&Tag| tag.state == "live" && tag.name.to_lowercase() == name.to_lowercase();
        self.list.iter().find(is_same).cloned()
    }

    fn save(&mut self, mut tag: Tag) -> Tag {
        self.revision += 1;
        tag.revision = self.revision;
        self.list.retain(|known| known.id != tag.id);
        self.list.push(tag.clone());
        tag
    }
}

/// What a change gives. Only a color may be null.
#[derive(Default)]
struct Fields {
    name: Option<String>,
    color: Option<Option<String>>,
    pinned: Option<bool>,
}

impl Fields {
    fn read(change: &Map<String, Value>, needs_name: bool) -> Result<Self, Refused> {
        const INVALID: Refused = ("invalid_request", None);
        let name = match change.get("name") {
            Some(Value::String(name)) => {
                let name = ComposingNormalizerBorrowed::new_nfc().normalize(name);
                let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
                let fits = (1..=LONGEST_NAME).contains(&name.chars().count());
                if !fits || name.contains(char::is_control) {
                    return Err(INVALID);
                }
                Some(name)
            }
            None if !needs_name => None,
            _ => return Err(INVALID),
        };
        let color = match change.get("color") {
            Some(Value::String(color)) => {
                let fits = (1..=20).contains(&color.len());
                if !fits || !color.bytes().all(|b| b.is_ascii_lowercase()) {
                    return Err(INVALID);
                }
                Some(Some(color.clone()))
            }
            Some(Value::Null) => Some(None),
            None => None,
            _ => return Err(INVALID),
        };
        let pinned = match change.get("pinned") {
            Some(Value::Bool(pinned)) => Some(*pinned),
            None => None,
            _ => return Err(INVALID),
        };
        Ok(Self {
            name,
            color,
            pinned,
        })
    }

    fn apply_to(self, tag: &mut Tag) {
        if let Some(name) = self.name {
            tag.name = name;
        }
        if let Some(color) = self.color {
            tag.color = color;
        }
        tag.pinned = self.pinned.unwrap_or(tag.pinned);
    }
}
