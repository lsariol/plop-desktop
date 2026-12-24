//! Moves the files of a received item to the Recycle Bin. Everything here errs on the side of
//! leaving a file where it is: nothing outside the item's own folder is touched, nothing that
//! Plop didn't put there, and nothing that a link leads to.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use plop_protocol::Id;

use crate::engine::Core;
use crate::library::{is_absent, why};
use crate::partial::{MESSAGE, is_delivery_folder, without_number};
use crate::store::Saved;

/// The file that's in the way, and what's wrong with it.
type Refusal = (Option<String>, String);

const SOMETHING_ELSE: &str =
    "Something else is in its place now. Look at it in File Explorer, then remove the item.";

const OLD_NOTE: &str = "An earlier version of Plop saved it, and its file isn't known. If you don't want to keep it, delete it in File Explorer, then remove the item.";

/// The files that sends under way still have to read.
#[derive(Default)]
pub(crate) struct InUse {
    paths: Vec<PathBuf>,
    real: OnceCell<HashSet<PathBuf>>,
}

impl InUse {
    pub fn set(&mut self, paths: Vec<PathBuf>) {
        if paths != self.paths {
            *self = Self {
                paths,
                real: OnceCell::new(),
            };
        }
    }

    fn has(&self, path: &Path) -> bool {
        // By their real paths, since one file has many ways to write its path.
        let real = self.real.get_or_init(|| {
            let real = self.paths.iter().filter_map(|p| fs::canonicalize(p).ok());
            real.collect()
        });
        !real.is_empty() && fs::canonicalize(path).is_ok_and(|path| real.contains(&path))
    }
}

/// How an item is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Folder {
    /// In a folder of its own.
    Own,
    /// As single files beside those of others, as the first Plop did for a while.
    Shared,
}

fn kind_of(folder: &Path, id: &Id) -> Folder {
    let name = folder.file_name().and_then(|name| name.to_str());
    let is_own = |name| is_delivery_folder(name, id) || old_name(without_number(name)) == Some("");
    match name.is_some_and(is_own) {
        true => Folder::Own,
        false => Folder::Shared,
    }
}

/// What follows in a name that begins as the first Plop's did, like `2025-05-01_0a1b2c3d`.
fn old_name(name: &str) -> Option<&str> {
    const PATTERN: &[u8] = b"0000-00-00_xxxxxxxx";
    let (start, rest) = name.split_at_checked(PATTERN.len())?;
    let fits = |(wanted, found): (&u8, u8)| match wanted {
        b'0' => found.is_ascii_digit(),
        b'x' => matches!(found, b'0'..=b'9' | b'a'..=b'f'),
        other => *other == found,
    };
    let fits = PATTERN.iter().zip(start.bytes()).all(fits);
    fits.then_some(rest)
}

/// Whether one of the files the first Plop put beside others is called that.
fn is_old_file(name: &str) -> bool {
    old_name(name).is_some_and(|rest| rest.starts_with(['_', '.']))
}

/// Whether the first Plop's file of a message without any files is called that.
fn is_old_note(name: &str) -> bool {
    let is_text = |ending: &str| ending.eq_ignore_ascii_case("txt");
    name.rsplit_once('.')
        .is_some_and(|(name, ending)| is_text(ending) && old_name(without_number(name)) == Some(""))
}

/// Whether a folder has such messages. Which item each is of isn't recorded.
fn has_old_note(folder: &Path) -> Result<bool, Refusal> {
    let unreadable = |error: io::Error| (None, why(&error));
    for file in fs::read_dir(folder).map_err(unreadable)? {
        let name = file.map_err(unreadable)?.file_name();
        if name.to_str().is_some_and(is_old_note) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Moves everything Plop saved of an item to the Recycle Bin. What's gone already is fine.
pub(crate) fn move_to_bin(
    core: &Core,
    id: &Id,
    saved: &Saved,
    in_use: &InUse,
) -> Result<(), Refusal> {
    let Some(folder) = &saved.folder else {
        // A send's files are the person's own, and one that failed never got any.
        return Ok(());
    };
    // While it's held, nobody can put a link in its place.
    let held = match hold(folder) {
        Err(error) if is_absent(&error) => {
            check_drive(folder)?;
            None
        }
        Err(error) => return Err((None, why(&error))),
        Ok(None) => return Err((None, SOMETHING_ELSE.into())),
        Ok(held) => held,
    };
    let kind = kind_of(folder, id);
    let recorded = saved.files.iter().filter_map(|(name, path)| {
        let path = path.clone()?;
        Some((name.clone(), path))
    });
    let mut files: Vec<(String, PathBuf)> = recorded.collect();
    if kind == Folder::Own && saved.has_message && !files.iter().any(|(name, _)| name == MESSAGE) {
        files.push((MESSAGE.into(), folder.join(MESSAGE)));
    }
    let is_unknown = kind == Folder::Shared && files.is_empty();
    // All of them before the first is moved, so most refusals leave the item as it was.
    let mut there = Vec::new();
    for (name, path) in files {
        match check(folder, kind, &path, in_use) {
            Ok(true) => there.push((name, path)),
            Ok(false) => {}
            Err(why) => return Err((Some(name), why)),
        }
    }
    if held.is_none() {
        // Whatever turned up there since isn't what Plop saved.
        return Ok(());
    }
    if is_unknown && has_old_note(folder)? {
        return Err((None, OLD_NOTE.into()));
    }
    let paths: Vec<PathBuf> = there.iter().map(|(_, path)| path.clone()).collect();
    let moved = (core.options.recycle)(&paths);
    let failed = there.into_iter().zip(moved).find_map(|((name, _), moved)| {
        let error = moved.err().filter(|error| !is_absent(error))?;
        Some((Some(name), why(&error)))
    });
    drop(held);
    if kind == Folder::Own && failed.is_none() {
        // It stays if the person put something in it.
        let _ = fs::remove_dir(folder);
    }
    failed.map_or(Ok(()), Err)
}

/// Opens a folder so that it can't be renamed or removed. None if it's a link, or no folder.
fn hold(folder: &Path) -> io::Result<Option<File>> {
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const SHARE_READ_AND_WRITE: u32 = 3;
    let held = File::options()
        .read(true)
        .share_mode(SHARE_READ_AND_WRITE)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(folder)?;
    let is_folder = held.metadata()?.is_dir();
    Ok(is_folder.then_some(held))
}

/// A folder on a drive that's away isn't gone.
fn check_drive(folder: &Path) -> Result<(), Refusal> {
    let drive = folder.ancestors().last().unwrap_or(folder);
    match drive.is_dir() {
        true => Ok(()),
        false => Err((
            None,
            "The drive it's on isn't connected. Connect it, then try again.".into(),
        )),
    }
}

/// Whether a file is there and may go. False if it's gone already.
fn check(folder: &Path, kind: Folder, path: &Path, in_use: &InUse) -> Result<bool, String> {
    let elsewhere = || {
        "It isn't in the folder Plop saved it in, so Plop leaves it alone. Delete it in File Explorer, then remove the item.".to_owned()
    };
    let inside = path.strip_prefix(folder).map_err(|_| elsewhere())?;
    let steps: Vec<Component<'_>> = inside.components().collect();
    let is_plain = |step: &Component<'_>| matches!(step, Component::Normal(_));
    if steps.is_empty() || !steps.iter().all(is_plain) {
        return Err(elsewhere());
    }
    if kind == Folder::Shared {
        let is_ours = |name: &str| steps.len() == 1 && is_old_file(name);
        if !inside.to_str().is_some_and(is_ours) {
            return Err(elsewhere());
        }
    }
    let mut at = folder.to_owned();
    for (n, step) in steps.iter().enumerate() {
        at.push(step);
        let found = match fs::symlink_metadata(&at) {
            Err(error) if is_absent(&error) => return Ok(false),
            found => found.map_err(|error| why(&error))?,
        };
        let is_last = n + 1 == steps.len();
        let is_right = if is_last {
            found.is_file()
        } else {
            found.is_dir()
        };
        if !is_right {
            return Err(SOMETHING_ELSE.into());
        }
    }
    if in_use.has(path) {
        return Err("Plop is still sending it to another device. Try again once it's sent.".into());
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_plop_made_for_an_item_are_its_own() {
        let id = plop_protocol::Fixed([0xab; 16]);
        let kind = |name: &str| kind_of(&Path::new(r"C:\Plop").join(name), &id);
        for own in [
            "120000-ababab",
            "120000-ababab (2)",
            "2025-05-01_0a1b2c3d",
            "2025-05-01_0a1b2c3d (12)",
        ] {
            assert_eq!(kind(own), Folder::Own, "{own}");
        }
        for shared in [
            "120000-abab00",
            "12000-ababab",
            "120000-ababab (x)",
            "120000-ababab ()",
            "photos",
            "2025-05-01_0a1b2c3",
            "2025-05-01_0a1b2c3d_cat.jpg",
            "2025-05-01 0a1b2c3d",
            "é025-05-01_0a1b2c3d",
        ] {
            assert_eq!(kind(shared), Folder::Shared, "{shared}");
        }
        assert_eq!(kind_of(Path::new(r"C:\"), &id), Folder::Shared);
        assert!(is_old_file("2025-05-01_0a1b2c3d_cat.jpg"));
        assert!(is_old_file("2025-05-01_0a1b2c3d.jpg"));
        assert!(!is_old_file("2025-05-01_0a1b2c3dcat.jpg"));
        assert!(!is_old_file("cat.jpg"));
        assert!(is_old_note("2025-05-01_0a1b2c3d.txt"));
        assert!(is_old_note("2025-05-01_0a1b2c3d (2).TXT"));
        assert!(!is_old_note("2025-05-01_0a1b2c3d_list.txt"));
        assert!(!is_old_note("2025-05-01_0a1b2c3d.jpg"));
        assert!(!is_old_note("list.txt"));
    }
}
