//! What a person does with something in the library, whichever window or notification it's from.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::FutureExt as _;
use gpui::{ClipboardItem, Context, PathPromptOptions};
use plop_core::{Command, Direction, Id, LeftAlone, Reply, Tag, Transfer};

use crate::app::{News, Page, Plop};
use crate::engine::{self, Engine, Found};
use crate::library;
use crate::present::{self, Part, Tone};

const COPIED_SHOWN: Duration = Duration::from_secs(2);

/// What File Explorer is asked to show.
enum Shown {
    File(PathBuf),
    Folder(PathBuf),
    /// Something that isn't there any more.
    Gone(PathBuf),
}

impl Shown {
    fn folder(folder: PathBuf) -> Self {
        match folder.is_dir() {
            true => Self::Folder(folder),
            false => Self::Gone(folder),
        }
    }
}

/// Whether a file may be opened, which its name decides and also the name of what a link leads to.
fn may_open(path: &Path) -> bool {
    let real = std::fs::canonicalize(path);
    plop_core::may_open(path) && real.is_ok_and(|real| plop_core::may_open(&real))
}

/// What to tell about things that couldn't be removed.
fn left_alone_words(left: &[LeftAlone]) -> Option<String> {
    match left {
        [] => None,
        [one] => Some(one.why.clone()),
        [first, ..] => Some(format!(
            "{} things are still here. {}",
            left.len(),
            first.why
        )),
    }
}

impl Plop {
    /// Reads from the library, away from the window's thread.
    pub fn read<T: Send + 'static>(&self, ask: impl FnOnce(&dyn Engine) -> Found<T>) -> Found<T> {
        match &self.engine {
            Some(engine) => ask(&**engine),
            None => async { Err(engine::closing()) }.boxed(),
        }
    }

    /// Tells the pages that the library changed. The tags are read first, since they're shown on
    /// everything.
    pub(crate) fn spread(&mut self, news: News, cx: &mut Context<Self>) {
        if matches!(news, News::Library(_)) {
            cx.emit(news);
            return;
        }
        if matches!(news, News::Everything) {
            cx.emit(News::Everything);
        }
        let tags = self.read(|engine| engine.tags());
        cx.spawn(async move |this, cx| {
            // Without them, everything still shows, and they're read again with the next change.
            if let Ok(tags) = tags.await {
                let _ = this.update(cx, |this, cx| {
                    this.tags = tags;
                    cx.emit(News::Tags);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn tag(&self, id: &Id) -> Option<&Tag> {
        self.tags.iter().find(|tag| tag.id == *id)
    }

    /// Hands all of a thing to `act`, with its whole message and every file. None if it's gone.
    pub(crate) fn with_whole(
        &mut self,
        id: Id,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Self, Option<Transfer>, &mut Context<Self>) + 'static,
    ) {
        let known = self.snapshot.iter().flat_map(|s| &s.transfers);
        let known = known.into_iter().find(|t| t.id == id).cloned();
        if known.as_ref().is_some_and(|t| !t.state.is_finished()) {
            return act(self, known, cx);
        }
        // The library knows better where the files are by now.
        let whole = self.read(|engine| engine.item(id));
        cx.spawn(async move |this, cx| {
            let whole = whole.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                let whole = whole.map(|details| {
                    library::transfer_of(&details.item, details.text.as_ref(), &details.files)
                });
                act(this, whole.or(known), cx);
            });
        })
        .detach();
    }

    /// Someone looked at it, which only counts for what arrived.
    pub fn mark_read(&mut self, items: Vec<Id>) {
        // Nothing depends on the answer: it's marked again when it's looked at again.
        drop(self.run(Command::SetRead { items, on: true }));
    }

    pub fn copy(&mut self, transfer: &Transfer, part: Part, cx: &mut Context<Self>) {
        let copied = (transfer.id, part);
        if transfer.direction == Direction::Incoming {
            self.mark_read(vec![transfer.id]);
        }
        if part == Part::Photos {
            let paths: Option<Vec<PathBuf>> =
                transfer.files.iter().map(|f| f.path.clone()).collect();
            let paths = paths.unwrap_or_default();
            let words = if paths.len() > 1 {
                "The photos"
            } else {
                "The photo"
            };
            let page = page_of(transfer.direction);
            let copying = cx
                .background_executor()
                .spawn(async move { plop_os::clipboard::copy_pictures(&paths) });
            cx.spawn(async move |this, cx| {
                let result = copying.await;
                let _ = this.update(cx, |this, cx| match result {
                    Ok(()) => this.show_copied(copied, cx),
                    Err(e) => {
                        tracing::warn!(err = %e, "photos couldn't be copied");
                        let why = match e.kind() {
                            io::ErrorKind::NotFound => {
                                "couldn't be copied: something was moved or deleted."
                            }
                            _ => "couldn't be copied. Try again, or open the folder.",
                        };
                        this.go_to(page, cx);
                        this.message = Some((Tone::Bad, format!("{words} {why}")));
                        this.open(None, cx);
                    }
                });
            })
            .detach();
        } else if let Some(text) = transfer.text.clone() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.show_copied(copied, cx);
        }
    }

    fn show_copied(&mut self, copied: (Id, Part), cx: &mut Context<Self>) {
        self.copied = Some(copied);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_SHOWN).await;
            let _ = this.update(cx, |this, cx| {
                if this.copied == Some(copied) {
                    this.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens a file with the program Windows has for it. Only what can't run, whatever offered it.
    pub fn open_file(&mut self, item: Id, path: PathBuf, cx: &mut Context<Self>) {
        self.mark_read(vec![item]);
        let looking = cx.background_executor().spawn(async move {
            let found = path.is_file();
            (found, found && may_open(&path), path)
        });
        cx.spawn(async move |this, cx| {
            let (found, may_open, path) = looking.await;
            let _ = this.update(cx, |this, cx| match (found, may_open) {
                (true, true) => cx.open_with_system(&path),
                (true, false) => cx.reveal_path(&path),
                (false, _) => {
                    let name = present::file_name(&path);
                    let words = format!("{name} isn't there any more. It was moved or deleted.");
                    this.tell(Tone::Bad, words, cx);
                }
            });
        })
        .detach();
    }

    pub fn show_file(&mut self, item: Id, path: PathBuf, cx: &mut Context<Self>) {
        self.mark_read(vec![item]);
        self.show_in_explorer(cx, move || {
            let folder = path.parent().map(Path::to_owned);
            match path.is_file() {
                true => Some(Shown::File(path)),
                false => folder.map(Shown::folder),
            }
        });
    }

    /// Shows a transfer's files in File Explorer. It never opens the files themselves.
    pub fn open_folder_of(&mut self, transfer: &Transfer, cx: &mut Context<Self>) {
        if transfer.direction == Direction::Incoming {
            self.mark_read(vec![transfer.id]);
        }
        let only = match &transfer.files[..] {
            [file] => file.path.clone(),
            _ => None,
        };
        // What was sent has no folder of its own: its files are wherever they were chosen.
        let first = transfer.files.first().and_then(|file| file.path.as_deref());
        let folder = transfer.folder.as_deref().or(first.and_then(Path::parent));
        let folder = folder.map(Path::to_owned);
        self.show_in_explorer(cx, move || match only.filter(|file| file.is_file()) {
            Some(file) => Some(Shown::File(file)),
            None => folder.map(Shown::folder),
        });
    }

    pub fn open_receive_folder(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let folder = snapshot.settings.receive_folder.clone();
        self.show_in_explorer(cx, move || {
            // It's made when the first file arrives, but looking earlier is fine.
            let _ = std::fs::create_dir_all(&folder);
            Some(Shown::folder(folder))
        });
    }

    /// Shows what `find` finds. It may take long, since a network drive can be out of reach.
    fn show_in_explorer(
        &mut self,
        cx: &mut Context<Self>,
        find: impl FnOnce() -> Option<Shown> + Send + 'static,
    ) {
        let finding = cx.background_executor().spawn(async move { find() });
        cx.spawn(async move |this, cx| {
            let found = finding.await;
            let _ = this.update(cx, |this, cx| match found {
                Some(Shown::File(file)) => cx.reveal_path(&file),
                Some(Shown::Folder(folder)) => cx.open_with_system(&folder),
                Some(Shown::Gone(folder)) => {
                    let words = format!("{} isn't there any more.", folder.display());
                    this.tell(Tone::Bad, words, cx);
                    this.open(None, cx);
                }
                None => {}
            });
        })
        .detach();
    }

    /// Asks where a file is that was moved.
    pub fn locate(&mut self, item: Id, position: u32, name: &str, cx: &mut Context<Self>) {
        self.message = None;
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(format!("Where is {name}?").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut files))) = chosen.await else {
                return;
            };
            let Some(path) = files.pop() else {
                return;
            };
            let command = Command::Locate {
                item,
                position,
                path,
            };
            let _ = this.update(cx, |this, cx| this.run_and_tell(command, cx));
        })
        .detach();
    }

    /// Asks where the list of everything goes, and writes it there.
    pub fn export_library(&mut self, cx: &mut Context<Self>) {
        let documents = self.snapshot.as_ref().map(|s| &s.settings.receive_folder);
        let folder = documents.and_then(|folder| folder.parent());
        let folder = folder.unwrap_or(Path::new("")).to_owned();
        let chosen = cx.prompt_for_new_path(&folder, Some("Plop library.json"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let Ok(answer) = this.update(cx, |this, cx| {
                this.tell(Tone::Calm, "Writing the list…", cx);
                this.run(Command::ExportLibrary { path })
            }) else {
                return;
            };
            let (tone, words) = match answer.await {
                Ok(Reply::Exported { items: 1 }) => {
                    (Tone::Good, "The list with 1 thing was saved.".into())
                }
                Ok(Reply::Exported { items }) => (
                    Tone::Good,
                    format!("The list with {items} things was saved."),
                ),
                Ok(_) => return,
                Err(problem) => (Tone::Bad, present::problem_words(&problem)),
            };
            let _ = this.update(cx, |this, cx| this.tell(tone, words, cx));
        })
        .detach();
    }

    /// Says what a command didn't touch, after something was removed.
    pub(crate) fn tell_left_alone(&mut self, reply: &Reply, cx: &mut Context<Self>) {
        if let Reply::LeftAlone(left) = reply
            && let Some(words) = left_alone_words(left)
        {
            self.tell(Tone::Warning, words, cx);
        }
    }

    /// Opens the window with one thing's details.
    pub(crate) fn show_thing(&mut self, id: Id, direction: Direction, cx: &mut Context<Self>) {
        self.wanted = Some((direction, id));
        self.open(Some(page_of(direction)), cx);
    }
}

pub fn page_of(direction: Direction) -> Page {
    match direction {
        Direction::Incoming => Page::Received,
        Direction::Outgoing => Page::Sent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::present::tests::id;

    #[test]
    fn only_what_cannot_run_is_opened() {
        let folder = std::env::temp_dir().join(format!("plop-test-open-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let made = |name: &str| {
            let path = folder.join(name);
            std::fs::write(&path, "x").unwrap();
            path
        };
        for name in ["a.jpg", "b.PDF", "c.txt"] {
            assert!(may_open(&made(name)), "{name}");
        }
        for name in ["photo.jpg.exe", "d.docx", "e.lnk", "f"] {
            assert!(!may_open(&made(name)), "{name}");
        }
        assert!(!may_open(&folder.join("gone.jpg")));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn what_stays_says_why() {
        let left = |number| LeftAlone {
            item: id(number),
            file: None,
            why: "a.pdf is open in another program.".into(),
        };
        assert_eq!(left_alone_words(&[]), None);
        let one = left_alone_words(&[left(1)]);
        assert_eq!(one.as_deref(), Some("a.pdf is open in another program."));
        let two = left_alone_words(&[left(1), left(2)]).unwrap();
        assert_eq!(
            two,
            "2 things are still here. a.pdf is open in another program."
        );
    }
}
