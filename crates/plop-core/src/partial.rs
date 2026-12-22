//! What a transfer being received looks like on disk.
//!
//! Its files are made in a hidden folder on the drive where they will stay. That folder moves into
//! place in one step, once everything in it was checked.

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

/// Holds transfers that aren't complete, one folder each.
const PARTIAL: &str = ".plop-partial";
const MESSAGE: &str = "message.txt";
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
    // Goes too when this was the last one.
    let _ = folder.parent().map(fs::remove_dir);
    Ok(())
}

/// Removes what's left of transfers that are over, after a sign-in ended in the middle of one.
pub(crate) fn sweep(core: &Core) -> Result<()> {
    let Ok(folders) = fs::read_dir(core.receive_folder().join(PARTIAL)) else {
        return Ok(());
    };
    let found: Vec<PathBuf> = folders.flatten().map(|f| f.path()).collect();
    let unsettled = core.store.unsettled_transfers()?;
    let root = core.receive_folder();
    let in_use: Vec<PathBuf> = unsettled
        .iter()
        .map(|(id, _)| partial_folder(&root, id))
        .collect();
    for folder in found.iter().filter(|f| !in_use.contains(f)) {
        remove_partial(folder)?;
    }
    Ok(())
}

pub(crate) fn partial_folder(root: &Path, id: &Id) -> PathBuf {
    root.join(PARTIAL).join(hex(&id.0))
}

/// The ID so that it stays unique where upper and lower case are the same.
fn hex(bytes: &[u8]) -> String {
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
    folder: PathBuf,
    names: Vec<String>,
    files: Vec<File>,
    /// Which files have pieces that aren't flushed yet.
    unflushed: Vec<AtomicBool>,
    first_chunks: Vec<u64>,
    pub content: Content,
}

impl Partial {
    /// Makes the files, or opens the ones an interrupted run left. Also returns the files that
    /// had to be made anew.
    fn open(
        core: &Core,
        root: &Path,
        id: &Id,
        content: Content,
    ) -> Result<(Self, Vec<bool>), Stop> {
        let folder = partial_folder(root, id);
        let names = file_names(&content.manifest);
        let sizes = content.manifest.files.iter().map(|f| f.size);
        let on_disk = |name| fs::metadata(folder.join(name)).map_or(0, |m| m.len());
        let needed: u64 = names
            .iter()
            .zip(sizes)
            .map(|(name, size)| size.saturating_sub(on_disk(name)))
            .sum();
        let missing = |error| {
            tracing::warn!(err = %error, "the receive folder can't be used");
            Stop::Wait(
                Trouble::FolderMissing {
                    folder: root.to_owned(),
                },
                None,
            )
        };
        let free = (core.options.free_space)(root).map_err(missing)?;
        if needed > 0 && free < needed.saturating_add(SPARE_SPACE) {
            return Err(Stop::Wait(Trouble::DiskFull { needed, free }, None));
        }
        fs::create_dir_all(&folder).map_err(Error::disk(&folder))?;
        let _ = plop_os::hide(&root.join(PARTIAL));

        let mut files = Vec::with_capacity(names.len());
        let mut anew = Vec::with_capacity(names.len());
        for (name, entry) in names.iter().zip(&content.manifest.files) {
            let path = folder.join(name);
            let open = || {
                let file = File::options()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(&path)?;
                let is_new = file.metadata()?.len() != entry.size;
                if is_new {
                    file.set_len(entry.size)?;
                }
                Ok((file, is_new))
            };
            let (file, is_new) = open().map_err(Error::disk(&path))?;
            files.push(file);
            anew.push(is_new);
        }
        let partial = Self {
            unflushed: files.iter().map(|_| AtomicBool::new(false)).collect(),
            first_chunks: content.manifest.first_chunks(),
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
        self.unflushed[file].store(true, Ordering::Relaxed);
        write_at(&self.files[file], &data, piece.offset).map_err(Error::disk(&self.path(file)))?;
        Ok((piece_hash(&data), piece.size))
    }

    pub fn flush(&self) -> Result<()> {
        for (at, unflushed) in self.unflushed.iter().enumerate() {
            if unflushed.swap(false, Ordering::Relaxed) {
                self.files[at]
                    .sync_data()
                    .map_err(Error::disk(&self.path(at)))?;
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

/// Safe, unique names for the files. The message's own name is taken first.
fn file_names(manifest: &Manifest) -> Vec<String> {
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

/// Chooses the drive, makes or reopens the files, and forgets pieces that aren't in them.
pub(crate) fn prepare(
    core: &Core,
    id: &Id,
    old_root: Option<PathBuf>,
    content: Content,
    check: bool,
) -> Result<Partial, Stop> {
    let chosen = core.receive_folder();
    // A transfer stays where it began, unless that's gone and the person chose another folder.
    let root = match old_root {
        Some(old) if partial_folder(&old, id).is_dir() => old,
        _ => chosen,
    };
    if let Err(error) = fs::create_dir_all(&root) {
        tracing::warn!(err = %error, "the receive folder can't be made");
        return Err(Stop::Wait(Trouble::FolderMissing { folder: root }, None));
    }
    core.store.set_root(id, &root)?;
    let (partial, anew) = Partial::open(core, &root, id, content)?;
    if check || anew.contains(&true) {
        let damaged = partial.damaged(&core.store.pieces(id)?, &anew)?;
        core.store.remove_pieces(id, &damaged)?;
    }
    Ok(partial)
}

/// Puts the last touches on a complete transfer and moves it into place.
pub(crate) fn finish_files(core: &Core, id: &Id, partial: Arc<Partial>) -> Result<(), Stop> {
    let manifest = &partial.content.manifest;
    if has_message(manifest) {
        let path = partial.folder.join(MESSAGE);
        let text = manifest.text.as_deref().unwrap_or_default();
        let write = || {
            fs::write(&path, text)?;
            File::options().write(true).open(&path)?.sync_all()
        };
        write().map_err(Error::disk(&path))?;
    }
    for at in 0..partial.names.len() {
        let mut mark = partial.path(at).into_os_string();
        mark.push(":Zone.Identifier");
        if let Err(error) = fs::write(&mark, FROM_ELSEWHERE) {
            // Only NTFS can carry the mark.
            tracing::debug!(err = %error, "a file couldn't be marked as received");
        }
    }
    let root = partial
        .folder
        .ancestors()
        .nth(2)
        .expect("the partial folder is two below the receive folder");
    let folder = free_folder(&delivery_folder(root, id));
    if !core.store.begin_saving(id, &folder, &partial.names)? {
        return Err(Stop::Changed);
    }
    core.show(id)?;
    let staged = partial.folder.clone();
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
    let staged = partial_folder(root, &id);
    if staged.is_dir() {
        if !folder.exists() {
            return move_into_place(core, &id, &staged, &folder);
        }
        // Something else took the name. Receiving again finds everything already here.
    } else if folder.is_dir() {
        return saved(core, &id);
    } else if !root.is_dir() {
        let folder = root.clone();
        return Err(Stop::Wait(Trouble::FolderMissing { folder }, None));
    }
    let (saving, receiving) = (TransferState::Saving, TransferState::Receiving);
    core.store.advance(&id, saving, receiving)?;
    Err(Stop::Changed)
}

fn move_into_place(core: &Core, id: &Id, staged: &Path, folder: &Path) -> Result<(), Stop> {
    let day = folder.parent().unwrap_or(folder);
    fs::create_dir_all(day).map_err(Error::disk(day))?;
    fs::rename(staged, folder).map_err(Error::disk(folder))?;
    // Flushing any file also flushes the move itself, which the record below relies on.
    if let Some(file) = fs::read_dir(folder).ok().and_then(|mut f| f.next()) {
        let flushed = file.and_then(|f| File::options().write(true).open(f.path())?.sync_all());
        if let Err(error) = flushed {
            tracing::debug!(err = %error, "a saved file couldn't be flushed again");
        }
    }
    let _ = staged.parent().map(fs::remove_dir);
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
    let name = format!("{}-{}", now.strftime("%H%M%S"), hex(&id.0[..3]));
    root.join(now.strftime("%Y").to_string())
        .join(now.strftime("%m").to_string())
        .join(now.strftime("%d").to_string())
        .join(name)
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
