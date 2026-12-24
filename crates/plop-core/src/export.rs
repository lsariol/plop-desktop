//! Writes the library's records to a file, for reading them without Plop.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use plop_protocol::Id;
use serde::Serialize;

use crate::engine::Core;
use crate::error::{Error, Result};
use crate::partial::hex;
use crate::tags;
use crate::view::{Direction, Item, ItemDetails, Query, Tag, TagColor, TransferState};

/// Goes up when something in the file changes its meaning.
const VERSION: u32 = 1;
const AT_ONCE: usize = 200;

#[derive(Serialize)]
struct ExportedTag<'a> {
    name: &'a str,
    color: Option<TagColor>,
    pinned: bool,
}

#[derive(Serialize)]
struct ExportedItem<'a> {
    id: Id,
    direction: Direction,
    device: &'a str,
    state: TransferState,
    reason: Option<&'a str>,
    at: Timestamp,
    text: Option<&'a str>,
    files: Vec<ExportedFile<'a>>,
    folder: Option<&'a Path>,
    tags: Vec<&'a str>,
    favorite: bool,
    read: bool,
}

#[derive(Serialize)]
struct ExportedFile<'a> {
    name: &'a str,
    size: u64,
    path: Option<&'a Path>,
}

/// Writes every item, oldest first, and returns how many. A file that's there already is replaced
/// only once the new one is complete.
pub(crate) fn library(core: &Core, path: &Path) -> Result<u64> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(Error::refused(
            "Choose a file to export to, by its full path.",
        ));
    }
    if path.starts_with(&core.options.data_folder) {
        return Err(Error::refused(
            "That folder holds Plop's own data. Choose another one.",
        ));
    }
    let mut unfinished = path.as_os_str().to_owned();
    unfinished.push(format!(".{}.part", hex(&Id::random().0[..4])));
    let unfinished = PathBuf::from(unfinished);
    let written = write(core, &unfinished).and_then(|count| {
        fs::rename(&unfinished, path).map_err(Error::disk(path))?;
        Ok(count)
    });
    if written.is_err() {
        let _ = fs::remove_file(&unfinished);
    }
    written
}

fn write(core: &Core, path: &Path) -> Result<u64> {
    let file = File::create_new(path).map_err(Error::disk(path))?;
    let mut out = BufWriter::new(file);
    let all_tags = tags::all(core)?;
    let exported: Vec<ExportedTag<'_>> = all_tags.iter().map(exported_tag).collect();
    let start = format!(
        "{{\"version\":{VERSION},\"exported_at\":{},\"tags\":{},\"items\":[",
        json(&Timestamp::from_second(crate::store::now()).unwrap_or_default()),
        json(&exported)
    );
    out.write_all(start.as_bytes()).map_err(Error::disk(path))?;
    let query = Query {
        order: crate::view::Order::OldestFirst,
        ..Query::default()
    };
    let (mut after, mut count) = (None, 0);
    loop {
        let (items, next) = core.store.find_items(&query, after, AT_ONCE)?;
        for item in items {
            // Gone since the page was read.
            let Some(details) = core.store.item_details(&item.id)? else {
                continue;
            };
            let comma = if count == 0 { "\n" } else { ",\n" };
            let line = format!("{comma}{}", json(&exported_item(&details, &all_tags)));
            out.write_all(line.as_bytes()).map_err(Error::disk(path))?;
            count += 1;
        }
        let Some(next) = next else { break };
        after = Some(next);
    }
    out.write_all(b"\n]}\n").map_err(Error::disk(path))?;
    let file = out
        .into_inner()
        .map_err(|e| Error::disk(path)(e.into_error()))?;
    file.sync_all().map_err(Error::disk(path))?;
    Ok(count)
}

fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("the engine only keeps paths and names that are text")
}

fn exported_tag(tag: &Tag) -> ExportedTag<'_> {
    ExportedTag {
        name: &tag.name,
        color: tag.color,
        pinned: tag.pinned,
    }
}

fn exported_item<'a>(details: &'a ItemDetails, tags: &'a [Tag]) -> ExportedItem<'a> {
    let ItemDetails {
        item, text, files, ..
    } = details;
    let Item {
        tags: tagged,
        peer_name,
        ..
    } = item;
    let files = files.iter().map(|file| ExportedFile {
        name: &file.name,
        size: file.size,
        path: file.path.as_deref(),
    });
    let named = tags.iter().filter(|tag| tagged.contains(&tag.id));
    ExportedItem {
        id: item.id,
        direction: item.direction,
        device: peer_name,
        state: item.state,
        reason: item.reason.as_deref(),
        at: Timestamp::from_second(item.at).unwrap_or_default(),
        text: text.as_deref(),
        files: files.collect(),
        folder: item.folder.as_deref(),
        tags: named.map(|tag| tag.name.as_str()).collect(),
        favorite: item.favorite,
        read: item.read,
    }
}
