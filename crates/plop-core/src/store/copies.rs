//! A copy of the database from before each upgrade, in case someone has to go back to the version
//! before. It has every word the database had, so it goes as soon as anything is forgotten.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::backup::Progress;
use rusqlite::{Connection, MAIN_DB};

use crate::error::{Error, Result};

/// How long a copy is kept, in seconds.
const KEPT: u64 = 14 * 24 * 3600;
/// The copy is made only if the drive has room for this many of them, since the upgrade needs room
/// too and matters more.
const ROOM: u64 = 4;
const SPARE_SPACE: u64 = 32 << 20;

/// What the names of all copies begin with, unfinished ones included.
fn start_of_names(database: &Path) -> String {
    let name = database.file_stem().unwrap_or_default();
    format!("{}.v", name.to_string_lossy())
}

/// Copies a database that's still at `version`, whole or not at all.
pub(super) fn make(
    db: &Connection,
    database: &Path,
    version: i64,
    free_space: fn(&Path) -> io::Result<u64>,
) -> Result<()> {
    let name = format!("{}{version}.db", start_of_names(database));
    let copy = database.with_file_name(&name);
    let unfinished = database.with_file_name(format!("{name}.part"));
    let written = write(db, &unfinished, free_space)
        .and_then(|()| fs::rename(&unfinished, &copy).map_err(Error::disk(&copy)));
    if written.is_err() {
        let _ = fs::remove_file(&unfinished);
    }
    written
}

fn write(db: &Connection, to: &Path, free_space: fn(&Path) -> io::Result<u64>) -> Result<()> {
    if to.exists() {
        // An earlier try was cut off.
        fs::remove_file(to).map_err(Error::disk(to))?;
    }
    let size = "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size";
    let size: i64 = db.query_row(size, [], |row| row.get(0))?;
    let needed = size.cast_unsigned().saturating_mul(ROOM) + SPARE_SPACE;
    let folder = to.parent().unwrap_or(to);
    if free_space(folder).map_err(Error::disk(folder))? < needed {
        return Err(Error::disk(to)(io::ErrorKind::StorageFull.into()));
    }
    // Page by page, so the rows keep their numbers. VACUUM INTO could give them others.
    db.backup(MAIN_DB, to, None::<fn(Progress)>)?;
    let file = File::options().write(true).open(to);
    file.and_then(|file| file.sync_all())
        .map_err(Error::disk(to))
}

/// Every copy there is, with when it was made in Unix seconds.
fn all(database: &Path) -> io::Result<Vec<(PathBuf, u64)>> {
    let start = start_of_names(database);
    let mut copies = Vec::new();
    let folder = match fs::read_dir(database.parent().unwrap_or(database)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(copies),
        folder => folder?,
    };
    for entry in folder {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&start) {
            let made = entry.metadata()?.modified()?;
            let made = made.duration_since(UNIX_EPOCH).unwrap_or_default();
            copies.push((entry.path(), made.as_secs()));
        }
    }
    Ok(copies)
}

pub(super) fn newest(database: &Path) -> io::Result<Option<u64>> {
    Ok(all(database)?.into_iter().map(|(_, made)| made).max())
}

pub(super) fn remove_all(database: &Path) -> Result<()> {
    remove(database, |_| true)
}

/// Removes the copies that aren't needed any more, by a clock that's right. One from the future was
/// made while it was wrong, so nobody knows how old it is.
pub(super) fn remove_old(database: &Path, now: i64) -> Result<()> {
    remove(database, |made| {
        made.abs_diff(now.max(0).cast_unsigned()) > KEPT
    })
}

fn remove(database: &Path, is_done: impl Fn(u64) -> bool) -> Result<()> {
    let copies = all(database).map_err(Error::disk(database))?;
    let mut removed = Ok(());
    for (copy, _) in copies.into_iter().filter(|(_, made)| is_done(*made)) {
        removed = removed.and(fs::remove_file(&copy).map_err(Error::disk(&copy)));
    }
    removed
}
