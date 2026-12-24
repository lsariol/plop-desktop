//! What a transfer being received looks like on disk.
//!
//! Its files are made in a hidden folder on the drive where they will stay. That folder moves into
//! place in one step, once everything in it was checked. Each Plop has its own folder for these,
//! since several may share a receive folder: other accounts of this PC, or a synced one's others.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use plop_protocol::{
    Error as Invalid, Hash, Id, Manifest, Piece, Sealer, decode_piece, piece_hash,
};

use crate::engine::Core;
use crate::error::{Error, Result};
use crate::names::{Names, safe_name};
use crate::store::StoredTransfer;
use crate::transfers::Stop;
use crate::view::{Notice, TransferState, Trouble};

/// Holds a folder for each Plop, with one in it for each transfer that isn't complete.
const PARTIAL: &str = ".plop-partial";
pub(crate) const MESSAGE: &str = "message.txt";
/// Left free on the drive, so receiving never fills it to the last byte.
const SPARE_SPACE: u64 = 32 << 20;

/// Makes Windows ask before it runs a file that came from elsewhere.
const FROM_ELSEWHERE: &[u8] = b"[ZoneTransfer]\r\nZoneId=3\r\n";

/// A transfer's opened key and manifest.
pub(crate) struct Content {
    pub sealer: Sealer,
    pub manifest: Manifest,
    pub manifest_hash: Hash,
}

/// The protocol's reason for content that can't be right.
pub(crate) fn reason(error: &Invalid) -> &'static str {
    match error {
        Invalid::UnsupportedVersion => "unsupported_version",
        Invalid::UnsupportedCodec(_) => "unsupported_codec",
        Invalid::WrongSize => "wrong_size",
        Invalid::Invalid(_) => "invalid_chunk",
        _ => "cannot_open",
    }
}

pub(crate) fn remove_partial(folder: &Path) -> Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if !is_absent(&error) => return Err(Error::disk(folder)(error)),
        _ => {}
    }
    // These go too when this was the last one.
    for above in folder.ancestors().skip(1).take(2) {
        let _ = fs::remove_dir(above);
    }
    Ok(())
}

/// Removes what's left of transfers that are over, after a sign-in ended in the middle of one.
/// Nobody waits for it, since looking for a drive that's offline can take long.
pub(crate) fn sweep(core: &Arc<Core>) {
    let core = core.clone();
    std::thread::spawn(move || {
        if let Err(error) = sweep_all(&core) {
            tracing::warn!(err = %error.for_log(), "couldn't look for what's left of old transfers");
        }
    });
}

fn sweep_all(core: &Core) -> Result<()> {
    for root in core.store.roots()? {
        let shared = root.join(PARTIAL);
        let own = shared.join(&core.partials);
        // A link could lead out of Plop's own folder.
        if !is_real_folder(&shared) || !is_real_folder(&own) {
            continue;
        }
        let Ok(folders) = fs::read_dir(&own) else {
            continue;
        };
        let found: Vec<fs::DirEntry> = folders.flatten().collect();
        // Asked for after looking, so one that began meanwhile isn't taken for an old one.
        let unsettled = core.store.unsettled_transfers()?;
        let in_use: HashSet<OsString> = unsettled.iter().map(|(id, _)| hex(&id.0).into()).collect();
        for folder in found.iter().filter(|f| !in_use.contains(&f.file_name())) {
            if let Err(error) = remove_partial(&folder.path()) {
                tracing::warn!(err = %error.for_log(), "couldn't remove what's left of an old transfer");
            }
        }
    }
    Ok(())
}

fn is_real_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|found| found.is_dir())
}

pub(crate) fn partial_folder(core: &Core, root: &Path, id: &Id) -> PathBuf {
    root.join(PARTIAL).join(&core.partials).join(hex(&id.0))
}

/// The ID so that it stays unique where upper and lower case are the same.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn is_absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// A transfer's files while they're being received.
pub(crate) struct Partial {
    root: PathBuf,
    folder: PathBuf,
    names: Vec<String>,
    files: Vec<File>,
    /// Which files have pieces that aren't flushed yet.
    unflushed: Vec<AtomicBool>,
    first_chunks: Vec<u64>,
    pub content: Content,
}

impl Partial {
    /// Makes the files, or opens the ones an earlier run left if it `began`. Also returns the
    /// files that had to be made anew.
    fn open(
        core: &Core,
        root: PathBuf,
        known: &StoredTransfer,
        content: Content,
        began: bool,
    ) -> Result<(Self, Vec<bool>), Stop> {
        let id = &known.view.id;
        let folder = partial_folder(core, &root, id);
        let recorded = known.view.files.iter().map(|f| f.name.clone());
        let mut names: Vec<String> = recorded.collect();
        let sizes = content.manifest.files.iter().map(|f| f.size);
        let on_disk = |name| fs::metadata(folder.join(name)).map_or(0, |m| m.len());
        let needed: u64 = names
            .iter()
            .zip(sizes)
            .map(|(name, size)| size.saturating_sub(on_disk(name)))
            .sum();
        let free = (core.options.free_space)(&root).map_err(|e| unusable(&root, &e))?;
        if needed > 0 && free < needed.saturating_add(SPARE_SPACE) {
            return Err(Stop::Wait(Trouble::DiskFull { needed, free }, None));
        }
        if !began {
            remove_partial(&folder)?;
        }
        fs::create_dir_all(&folder).map_err(|error| match is_forbidden(&error) {
            true => unusable(&root, &error),
            false => Error::disk(&folder)(error).into(),
        })?;
        let _ = plop_os::hide(&root.join(PARTIAL));

        let there = keep_only(&folder, &names).map_err(Error::disk(&folder))?;
        let mut taken = Names::default();
        if has_message(&content.manifest) {
            taken.claim(MESSAGE);
            let path = folder.join(MESSAGE);
            let make = File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path);
            make.map_err(Error::disk(&path))?;
        }
        names.iter().for_each(|name| drop(taken.claim(name)));
        let mut files = Vec::with_capacity(names.len());
        let mut anew = Vec::with_capacity(names.len());
        let mut renamed = false;
        for (name, entry) in names.iter_mut().zip(&content.manifest.files) {
            let file = if there.contains(name) {
                File::options()
                    .read(true)
                    .write(true)
                    .open(folder.join(&name))
            } else {
                let (made, file) = make_file(&folder, name, &mut taken);
                renamed |= made != *name;
                *name = made;
                file
            };
            let open = || {
                let file = file?;
                let is_new = !there.contains(name) || file.metadata()?.len() != entry.size;
                if is_new {
                    file.set_len(entry.size)?;
                }
                Ok((file, is_new))
            };
            let (file, is_new) = open().map_err(Error::disk(&folder.join(&name)))?;
            files.push(file);
            anew.push(is_new);
        }
        if renamed {
            // Before any piece is recorded, so what's recorded is always in the file of that name.
            core.store.set_names(id, &names)?;
            core.show(id)?;
        }
        let partial = Self {
            unflushed: files.iter().map(|_| AtomicBool::new(false)).collect(),
            first_chunks: content.manifest.first_chunks(),
            root,
            folder,
            names,
            files,
            content,
        };
        Ok((partial, anew))
    }

    pub fn piece(&self, chunk: u64) -> Piece {
        self.content
            .manifest
            .piece(&self.first_chunks, chunk)
            .expect("only chunks the manifest has are asked for")
    }

    fn path(&self, file: usize) -> PathBuf {
        self.folder.join(&self.names[file])
    }

    /// Opens a chunk, checks it, and writes it where it belongs. Returns its hash and size.
    pub fn write(&self, chunk: u64, mut sealed: Vec<u8>) -> Result<(Hash, u64), Stop> {
        let piece = self.piece(chunk);
        let wrong = |error| Stop::Failed(reason(&error));
        let coded = self.content.sealer.open_chunk(&piece.place, &mut sealed);
        let data = decode_piece(
            coded.map_err(|_| Stop::Failed("invalid_chunk"))?,
            piece.size,
        );
        let data = data.map_err(wrong)?;
        let file = piece.place.file as usize;
        write_at(&self.files[file], &data, piece.offset).map_err(Error::disk(&self.path(file)))?;
        // Only now: a flush in between would leave out what was written after it.
        self.unflushed[file].store(true, Ordering::Release);
        Ok((piece_hash(&data), piece.size))
    }

    pub fn flush(&self) -> Result<()> {
        for (at, unflushed) in self.unflushed.iter().enumerate() {
            if unflushed.swap(false, Ordering::Acquire)
                && let Err(error) = self.files[at].sync_data()
            {
                unflushed.store(true, Ordering::Release);
                return Err(Error::disk(&self.path(at))(error));
            }
        }
        Ok(())
    }

    /// The pieces that aren't on disk as they were recorded.
    fn damaged(&self, pieces: &[(u64, Hash)], anew: &[bool]) -> Result<Vec<u64>> {
        let mut damaged = Vec::new();
        let mut buffer = Vec::new();
        for (chunk, hash) in pieces {
            let piece = self.piece(*chunk);
            let file = piece.place.file as usize;
            buffer.resize(piece.size as usize, 0);
            if anew[file]
                || !read_at(&self.files[file], &mut buffer, piece.offset)
                    .map_err(Error::disk(&self.path(file)))?
                || piece_hash(&buffer) != *hash
            {
                damaged.push(*chunk);
            }
        }
        Ok(damaged)
    }
}

/// Removes whatever else is in a transfer's folder, and returns which of its files are there.
///
/// What the folder lists is compared, since opening a file by its name can open another one:
/// "LONGFI~1.TXT" may also be the short name of "long file name.txt".
fn keep_only(folder: &Path, names: &[String]) -> io::Result<HashSet<String>> {
    let mut there = HashSet::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        match entry.file_name().into_string() {
            Ok(name) if names.contains(&name) => _ = there.insert(name),
            Ok(name) if name == MESSAGE => {}
            _ if entry.file_type()?.is_dir() => fs::remove_dir_all(entry.path())?,
            _ => fs::remove_file(entry.path())?,
        }
    }
    Ok(there)
}

/// Makes a file, under the next free name if this one leads to a file that's there already.
fn make_file(folder: &Path, name: &str, taken: &mut Names) -> (String, io::Result<File>) {
    let mut name = name.to_owned();
    loop {
        let mut new = File::options();
        let new = new.read(true).write(true).create_new(true);
        match new.open(folder.join(&name)) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => name = taken.claim(&name),
            made => return (name, made),
        }
    }
}

/// Safe, unique names for the files. The message's own name is taken first.
pub(crate) fn file_names(manifest: &Manifest) -> Vec<String> {
    let mut names = Names::default();
    if has_message(manifest) {
        names.claim(MESSAGE);
    }
    let files = manifest.files.iter();
    files.map(|f| names.claim(&safe_name(&f.name))).collect()
}

fn has_message(manifest: &Manifest) -> bool {
    manifest.text.as_ref().is_some_and(|t| !t.is_empty())
}

fn write_at(file: &File, mut data: &[u8], mut offset: u64) -> io::Result<()> {
    while !data.is_empty() {
        let written = file.seek_write(data, offset)?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        data = &data[written..];
        offset += written as u64;
    }
    Ok(())
}

/// Fills the buffer. False if the file ends before that.
pub(crate) fn read_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> io::Result<bool> {
    while !buffer.is_empty() {
        let read = file.seek_read(buffer, offset)?;
        if read == 0 {
            return Ok(false);
        }
        buffer = &mut buffer[read..];
        offset += read as u64;
    }
    Ok(true)
}

/// Why nothing can be received in a folder.
fn unusable(root: &Path, error: &io::Error) -> Stop {
    tracing::warn!(err = %error, "the receive folder can't be used");
    let folder = root.to_owned();
    let trouble = match is_forbidden(error) {
        true => Trouble::FolderForbidden { folder },
        false => Trouble::FolderMissing { folder },
    };
    Stop::Wait(trouble, None)
}

fn is_forbidden(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    )
}

/// Chooses the drive, makes or reopens the files, and forgets pieces that aren't in them.
pub(crate) fn prepare(
    core: &Core,
    known: &StoredTransfer,
    content: Content,
    check: bool,
) -> Result<Partial, Stop> {
    let id = &known.view.id;
    // A transfer stays where it began, unless that's gone and the person chose another folder.
    let root = match &known.root {
        Some(old) if partial_folder(core, old, id).is_dir() => old.clone(),
        _ => core.receive_folder(),
    };
    fs::create_dir_all(&root).map_err(|e| unusable(&root, &e))?;
    core.store.set_root(id, &root)?;
    let pieces = core.store.pieces(id)?;
    let (partial, anew) = Partial::open(core, root, known, content, !pieces.is_empty())?;
    if check || anew.contains(&true) {
        let damaged = partial.damaged(&pieces, &anew)?;
        core.store.remove_pieces(id, &damaged)?;
    }
    Ok(partial)
}

/// Puts the last touches on a complete transfer and moves it into place.
pub(crate) fn finish_files(core: &Core, id: &Id, partial: Arc<Partial>) -> Result<(), Stop> {
    let manifest = &partial.content.manifest;
    let staged = Staged {
        folder: partial.folder.clone(),
        text: manifest.text.clone().filter(|t| !t.is_empty()),
        files: partial
            .names
            .iter()
            .cloned()
            .zip(manifest.files.iter().map(|f| f.size))
            .collect(),
    };
    if let Some(text) = &staged.text {
        let path = staged.folder.join(MESSAGE);
        let write = || {
            fs::write(&path, text)?;
            File::options().write(true).open(&path)?.sync_all()
        };
        write().map_err(Error::disk(&path))?;
    }
    partial.flush()?;
    // Before marking, which would make an empty file where one is gone.
    staged.check()?;
    for at in 0..partial.names.len() {
        let mut mark = partial.path(at).into_os_string();
        mark.push(":Zone.Identifier");
        if let Err(error) = fs::write(&mark, FROM_ELSEWHERE) {
            // Only NTFS can carry the mark.
            tracing::debug!(err = %error, "a file couldn't be marked as received");
        }
    }
    let folder = free_folder(&delivery_folder(&partial.root, id));
    if !core.store.begin_saving(id, &folder, &partial.names)? {
        return Err(Stop::Changed);
    }
    core.show(id)?;
    // Windows doesn't move a folder with open files in it.
    drop(partial);
    move_into_place(core, id, &staged, &folder)
}

/// Goes on with a move that was interrupted or refused.
pub(crate) fn resume_saving(core: &Core, known: &StoredTransfer) -> Result<(), Stop> {
    let id = known.view.id;
    let folder = core.store.saving_to(&id)?;
    let (Some(root), Some(folder)) = (&known.root, folder) else {
        return Err(Stop::Changed);
    };
    let staged = Staged {
        folder: partial_folder(core, root, &id),
        text: known.view.text.clone().filter(|t| !t.is_empty()),
        files: known
            .view
            .files
            .iter()
            .map(|f| (f.name.clone(), f.size))
            .collect(),
    };
    if staged.folder.is_dir() {
        if !folder.exists() {
            return move_into_place(core, &id, &staged, &folder);
        }
        // Something else took the name. Receiving again finds everything already here.
    } else if folder.is_dir() {
        return arrived(core, &id, &folder);
    } else if !root.is_dir() {
        let folder = root.clone();
        return Err(Stop::Wait(Trouble::FolderMissing { folder }, None));
    }
    receive_again(core, &id)?;
    Err(Stop::Changed)
}

fn receive_again(core: &Core, id: &Id) -> Result<bool> {
    core.store
        .advance(id, TransferState::Saving, TransferState::Receiving)
}

/// A complete transfer that hasn't been moved into place yet.
struct Staged {
    folder: PathBuf,
    text: Option<String>,
    files: Vec<(String, u64)>,
}

impl Staged {
    /// Makes sure that nothing took a file away, as virus scanners do.
    fn check(&self) -> Result<(), Stop> {
        let message = self.text.iter().map(|t| (MESSAGE, t.len() as u64));
        let files = self.files.iter().map(|(name, size)| (name.as_str(), *size));
        for (name, size) in message.chain(files) {
            let path = self.folder.join(name);
            match fs::metadata(&path) {
                Ok(found) if found.is_file() && found.len() == size => {}
                Err(error) if !is_absent(&error) => return Err(Error::disk(&path)(error).into()),
                _ => return Err(Stop::Vanished(path)),
            }
        }
        Ok(())
    }
}

fn move_into_place(core: &Core, id: &Id, staged: &Staged, folder: &Path) -> Result<(), Stop> {
    let day = folder.parent().unwrap_or(folder);
    fs::create_dir_all(day).map_err(Error::disk(day))?;
    if let Err(stop) = staged.check() {
        if matches!(stop, Stop::Vanished(_)) {
            receive_again(core, id)?;
        }
        return Err(stop);
    }
    fs::rename(&staged.folder, folder).map_err(Error::disk(folder))?;
    remove_partial(&staged.folder)?;
    arrived(core, id, folder)
}

/// Records a transfer that's in its place, once the move itself is on disk: flushing any file
/// flushes that too.
fn arrived(core: &Core, id: &Id, folder: &Path) -> Result<(), Stop> {
    let mut flushed = Err(Stop::Vanished(folder.to_owned()));
    for file in fs::read_dir(folder).map_err(Error::disk(folder))?.flatten() {
        let path = file.path();
        let file = File::options().write(true).open(&path);
        flushed = file
            .and_then(|f| f.sync_all())
            .map_err(|e| Error::disk(&path)(e).into());
        if flushed.is_ok() {
            break;
        }
    }
    if matches!(flushed, Err(Stop::Vanished(_))) {
        receive_again(core, id)?;
    }
    flushed?;
    saved(core, id)
}

fn saved(core: &Core, id: &Id) -> Result<(), Stop> {
    if core.store.finish(id, TransferState::Delivered, None)? {
        core.show(id)?;
        core.tell(Notice::Received { transfer: *id });
    }
    Err(Stop::Changed)
}

/// A folder of its own for each delivery, by the day and time it arrived here.
fn delivery_folder(root: &Path, id: &Id) -> PathBuf {
    let now = jiff::ZonedDateTime::now();
    let name = format!("{}-{}", now.strftime("%H%M%S"), short_name(id));
    root.join(now.strftime("%Y").to_string())
        .join(now.strftime("%m").to_string())
        .join(now.strftime("%d").to_string())
        .join(name)
}

fn short_name(id: &Id) -> String {
    hex(&id.0[..3])
}

/// Whether a folder's name is the one `delivery_folder` gave this transfer.
pub(crate) fn is_delivery_folder(name: &str, id: &Id) -> bool {
    let name = without_number(name);
    let Some((time, rest)) = name.split_once('-') else {
        return false;
    };
    time.len() == 6 && time.bytes().all(|b| b.is_ascii_digit()) && rest == short_name(id)
}

/// The name without the " (n)" that `free_folder` may have added.
pub(crate) fn without_number(name: &str) -> &str {
    let number = |rest: &str| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    match name.strip_suffix(')').and_then(|n| n.rsplit_once(" (")) {
        Some((name, n)) if number(n) => name,
        _ => name,
    }
}

/// The folder, or "folder (2)" and so on if there is one already.
fn free_folder(folder: &Path) -> PathBuf {
    let numbered = (2..).map(|n| {
        let mut name = folder.as_os_str().to_owned();
        name.push(format!(" ({n})"));
        PathBuf::from(name)
    });
    std::iter::once(folder.to_owned())
        .chain(numbered)
        .find(|candidate| !candidate.exists())
        .expect("the numbers don't run out")
}

#[cfg(test)]
mod tests {
    use plop_protocol::{Codec, ContentKey, FileEntry, encode_piece};

    use super::*;

    #[test]
    fn a_link_isnt_a_folder_to_clean_up() {
        let base = std::env::temp_dir().join(format!("plop-test-link-{}", std::process::id()));
        let (real, link) = (base.join("real"), base.join("link"));
        fs::create_dir_all(&real).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &real])
            .output()
            .unwrap();
        assert!(made.status.success() && link.is_dir());
        assert!(is_real_folder(&real));
        assert!(!is_real_folder(&link));
        assert!(!is_real_folder(&base.join("nothing")));
        fs::remove_dir_all(&base).unwrap();
    }

    /// A flush between the mark and the write would leave the piece out for good.
    #[test]
    fn a_file_is_marked_unflushed_only_after_the_write() {
        let folder = std::env::temp_dir().join(format!("plop-test-flush-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("a");
        fs::write(&path, b"").unwrap();
        let manifest = Manifest {
            v: 1,
            created_at: 1,
            text: None,
            tags: vec![],
            chunk_size: 4 << 20,
            files: vec![FileEntry {
                name: "a".into(),
                size: 7,
                media_type: None,
                modified_at: None,
            }],
        };
        let mut partial = Partial {
            root: folder.clone(),
            folder: folder.clone(),
            names: vec!["a".into()],
            // Open for reading only, so the write fails.
            files: vec![File::open(&path).unwrap()],
            unflushed: vec![AtomicBool::new(false)],
            first_chunks: manifest.first_chunks(),
            content: Content {
                sealer: Sealer::new(Id::random(), &ContentKey::random()),
                manifest,
                manifest_hash: plop_protocol::Fixed([0; 32]),
            },
        };
        let coded = encode_piece(Codec::Zstd, b"content");
        let place = partial.piece(0).place;
        let sealed = partial.content.sealer.seal_chunk(&place, &coded);
        assert!(partial.write(0, sealed.clone()).is_err());
        assert!(!partial.unflushed[0].load(Ordering::Acquire));

        partial.files = vec![File::options().write(true).open(&path).unwrap()];
        assert!(partial.write(0, sealed).is_ok());
        assert!(partial.unflushed[0].load(Ordering::Acquire));
        partial.flush().unwrap();
        assert!(!partial.unflushed[0].load(Ordering::Acquire));
        // One that failed to flush is tried again.
        partial.unflushed[0].store(true, Ordering::Release);
        partial.files = vec![File::open(&path).unwrap()];
        assert!(partial.flush().is_err());
        assert!(partial.unflushed[0].load(Ordering::Acquire));
        drop(partial);
        fs::remove_dir_all(&folder).unwrap();
    }
}
