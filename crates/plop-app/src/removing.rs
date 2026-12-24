//! Taking things out of the library: the question before, and what to tell afterwards.

use std::path::PathBuf;

use gpui::{App, Context};
use plop_core::{Command, Direction, Id, Item, LeftAlone, MissingFile, Problem, Reply};

use crate::app::{Asking, Plop};
use crate::engine;
use crate::library;
use crate::present::{SHORT_NAME, Tone, problem_words};
use crate::text::{count, plain, shorten};

pub const DELETE: &str = "Delete…";
pub const FORGET: &str = "Remove from the list…";
/// What the engine calls the file it saves a message in.
const MESSAGE: &str = "message.txt";

/// Makes one of the questions about what a person chose.
pub type Question = fn(Chosen) -> Asking;

/// What a person wants to take out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chosen {
    pub items: Vec<Id>,
    pub direction: Direction,
    /// None for several.
    pub only: Option<Only>,
}

/// What a question has to know about a single thing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Only {
    pub name: String,
    pub files: usize,
    pub has_message: bool,
    /// None for a send, and for what never arrived.
    pub folder: Option<PathBuf>,
}

/// What the main way to take something out asks. What was sent has no files that Plop may touch.
pub fn main_question(direction: Direction) -> Question {
    match direction {
        Direction::Incoming => Asking::Delete,
        Direction::Outgoing => Asking::Forget,
    }
}

/// A short name in quotes. A file's ending stays, since it says what the file is.
fn quoted(name: &str) -> String {
    let (start, ending) = library::split_ending(name);
    let most = SHORT_NAME.saturating_sub(ending.chars().count());
    format!("“{}{ending}”", shorten(start, most))
}

fn capitalized(words: &str) -> String {
    let mut letters = words.chars();
    let first = letters.next().map(char::to_uppercase);
    first.into_iter().flatten().chain(letters).collect()
}

fn name_of(item: &Item) -> String {
    match item.file_count {
        0 => library::title_alone(item),
        _ => library::files_title(item),
    }
}

impl Chosen {
    fn one(item: &Item) -> Self {
        Self {
            items: vec![item.id],
            direction: item.direction,
            only: Some(Only {
                name: quoted(&name_of(item)),
                files: item.file_count as usize,
                has_message: item.text.is_some(),
                folder: item.folder.clone(),
            }),
        }
    }

    fn name(&self) -> String {
        match &self.only {
            Some(only) => only.name.clone(),
            None => count(self.items.len(), "thing", "things"),
        }
    }

    /// The title and the words of the question before deleting.
    pub fn delete_question(&self) -> (String, String) {
        const OTHERS: &str = "Your other devices keep theirs.";
        let Some(only) = &self.only else {
            let title = format!("Delete {} and their files?", self.name());
            let words = "Their files and messages go to the Recycle Bin, and they leave the list on this PC.";
            return (title, format!("{words} {OTHERS}"));
        };
        let goes = match (&only.folder, only.files, only.has_message) {
            (None, ..) => "It leaves the list on this PC.",
            (_, 0, _) => {
                "The message goes to the Recycle Bin, as message.txt, and it leaves the list on this PC."
            }
            (_, 1, false) => "The file goes to the Recycle Bin, and it leaves the list on this PC.",
            _ => "The files go to the Recycle Bin, and it leaves the list on this PC.",
        };
        (format!("Delete {}?", only.name), format!("{goes} {OTHERS}"))
    }

    /// The title and the words of the question before removing from the list only.
    pub fn forget_question(&self) -> (String, String) {
        let title = format!("Remove {} from the list?", self.name());
        let words = match (self.direction, &self.only) {
            (Direction::Incoming, None) => {
                "Their files stay in the folder, and so do the messages, as message.txt. To delete those too, choose Delete."
            }
            (Direction::Outgoing, None) => {
                "Plop forgets these messages. The original files stay where they are."
            }
            (Direction::Incoming, Some(Only { folder: None, .. })) => {
                "Nothing of it was saved on this PC."
            }
            (Direction::Incoming, Some(only)) => match (only.files, only.has_message) {
                (0, _) => {
                    "The message stays in the folder, as message.txt. To delete that too, choose Delete."
                }
                (1, false) => "Its file stays in the folder. To delete that too, choose Delete.",
                (_, false) => "Its files stay in the folder. To delete those too, choose Delete.",
                (1, true) => {
                    "Its file stays in the folder, and so does the message, as message.txt. To delete those too, choose Delete."
                }
                (_, true) => {
                    "Its files stay in the folder, and so does the message, as message.txt. To delete those too, choose Delete."
                }
            },
            (Direction::Outgoing, Some(only)) => match (only.files, only.has_message) {
                (0, _) => "Plop forgets this message.",
                (1, false) => "The original file stays where it is.",
                (_, false) => "The original files stay where they are.",
                (1, true) => "Plop forgets this message. The original file stays where it is.",
                (_, true) => "Plop forgets this message. The original files stay where they are.",
            },
        };
        (title, words.to_owned())
    }

    /// What stayed in the list, and why. None if everything left.
    fn left_words(&self, left: &[LeftAlone]) -> Option<String> {
        let first = left.first()?;
        let file = first.file.as_ref().map(|file| quoted(&plain(file)));
        let why = capitalized(first.why.strip_prefix("Disk: ").unwrap_or(&first.why));
        Some(match (&self.only, left.len(), file) {
            (Some(only), _, Some(file)) if file != only.name => {
                format!("{} stays in the list because of {file}. {why}", only.name)
            }
            (Some(only), ..) => format!("{} stays in the list. {why}", only.name),
            (None, 1, Some(file)) => format!("1 thing stays in the list, with {file}. {why}"),
            (None, 1, None) => format!("1 thing stays in the list. {why}"),
            (None, many, Some(file)) => {
                format!("{many} things stay in the list, the first with {file}. {why}")
            }
            (None, many, None) => format!("{many} things stay in the list. {why}"),
        })
    }

    /// What to tell after deleting.
    fn deleted_words(&self, outcome: &Outcome) -> (Tone, String) {
        let Outcome {
            left,
            missing,
            moved_of_left,
            has_message_file,
        } = outcome;
        let gone = self.items.len() - left.len().min(self.items.len());
        let were_missing = |many: usize| match many {
            0 => String::new(),
            1 => " 1 file was already missing.".to_owned(),
            many => format!(" {many} files were already missing."),
        };
        let went = match &self.only {
            _ if gone == 0 => None,
            None => {
                let things = count(gone, "thing was", "things were");
                let saved = "What was saved of them is in the Recycle Bin.";
                Some(format!(
                    "{things} deleted. {saved}{}",
                    were_missing(*missing)
                ))
            }
            Some(only) => {
                let is_any_there = only.files > *missing || *has_message_file;
                Some(match (&only.folder, is_any_there) {
                    (None, _) => format!("{} was removed from the list.", only.name),
                    (_, true) => {
                        let missing = were_missing(*missing);
                        format!("{} is in the Recycle Bin.{missing}", only.name)
                    }
                    (_, false) => format!(
                        "{} was removed from the list. What was saved of it was already missing.",
                        only.name
                    ),
                })
            }
        };
        let moved = match moved_of_left {
            0 => None,
            1 => Some("1 other file is in the Recycle Bin.".to_owned()),
            many => Some(format!("{many} other files are in the Recycle Bin.")),
        };
        let tone = match left.is_empty() {
            true => Tone::Good,
            false => Tone::Warning,
        };
        let words = [went, self.left_words(left), moved];
        (
            tone,
            words.into_iter().flatten().collect::<Vec<_>>().join(" "),
        )
    }
}

/// What deleting did.
#[derive(Default)]
struct Outcome {
    left: Vec<LeftAlone>,
    /// Files of what's gone now that weren't there before either.
    missing: usize,
    /// Files of what stayed that went to the Recycle Bin all the same.
    moved_of_left: usize,
    /// Whether a single thing's message was there as a file.
    has_message_file: bool,
}

/// How many of these files belong to something that stayed, or to something that didn't.
fn files_of(missing: &[MissingFile], left: &[LeftAlone], stayed: bool) -> usize {
    let has_stayed = |file: &&MissingFile| left.iter().any(|left| left.item == file.item);
    missing.iter().filter(|f| has_stayed(f) == stayed).count()
}

impl Plop {
    /// Asks about taking things out. A single one is read first, so the question can name it.
    pub fn ask_about(
        &mut self,
        items: Vec<Id>,
        direction: Direction,
        asking: Question,
        cx: &mut Context<Self>,
    ) {
        let [only] = items[..] else {
            if !items.is_empty() {
                let only = None;
                let chosen = Chosen {
                    items,
                    direction,
                    only,
                };
                self.ask_in_turn(asking(chosen), cx);
            }
            return;
        };
        let found = self.read(|engine| engine.item(only));
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| match found {
                Ok(Some(details)) => this.ask_in_turn(asking(Chosen::one(&details.item)), cx),
                Ok(None) => this.tell(Tone::Warning, "It isn't in the list any more.", cx),
                Err(problem) => this.tell(Tone::Bad, problem_words(&problem), cx),
            });
        })
        .detach();
    }

    /// Takes things off the list, and answers what to tell.
    pub fn forget(
        &self,
        chosen: Chosen,
    ) -> impl Future<Output = Result<(Tone, String), Problem>> + use<> {
        let items = chosen.items.clone();
        let answer = self.run(Command::Forget { items });
        async move {
            let words = match answer.await? {
                Reply::LeftAlone(left) => chosen.left_words(&left),
                _ => None,
            };
            Ok(match words {
                Some(words) => (Tone::Warning, words),
                None => (Tone::Good, "Removed from the list.".to_owned()),
            })
        }
    }

    /// Moves what was saved of things to the Recycle Bin, and answers what to tell.
    pub fn delete(
        &self,
        chosen: Chosen,
        cx: &App,
    ) -> impl Future<Output = Result<(Tone, String), Problem>> + use<> {
        let engine = self.engine.clone();
        let folder = chosen.only.as_ref().and_then(|only| {
            let folder = only.folder.as_ref().filter(|_| only.has_message);
            folder.map(|folder| folder.join(MESSAGE))
        });
        let has_message_file = cx
            .background_executor()
            .spawn(async move { folder.is_some_and(|message| message.is_file()) });
        async move {
            let engine = engine.ok_or_else(engine::closing)?;
            let items = chosen.items.clone();
            let has_message_file = has_message_file.await;
            // Without knowing what was missing before, there's only less to tell.
            let before = engine.missing_files(items.clone()).await;
            let before = before.unwrap_or_default();
            let left = match engine.run(Command::DeleteFiles { items }).await? {
                Reply::LeftAlone(left) => left,
                _ => Vec::new(),
            };
            let mut moved_of_left = 0;
            if !left.is_empty() {
                let stayed = left.iter().map(|left| left.item).collect();
                let after = engine.missing_files(stayed).await.unwrap_or_default();
                moved_of_left = after.len().saturating_sub(files_of(&before, &left, true));
            }
            Ok(chosen.deleted_words(&Outcome {
                missing: files_of(&before, &left, false),
                left,
                moved_of_left,
                has_message_file,
            }))
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::library::item_of;
    use crate::present::tests::{arrived, id};

    fn received(text: Option<&str>, files: &[&str]) -> Chosen {
        let mut item = item_of(&arrived(1, text, files));
        item.folder = Some(r"C:\Plop\1".into());
        Chosen::one(&item)
    }

    fn sent(text: Option<&str>, files: &[&str]) -> Chosen {
        let mut transfer = arrived(1, text, files);
        transfer.direction = Direction::Outgoing;
        Chosen::one(&item_of(&transfer))
    }

    fn several(direction: Direction) -> Chosen {
        Chosen {
            items: vec![id(1), id(2), id(3)],
            direction,
            only: None,
        }
    }

    fn left(file: Option<&str>) -> LeftAlone {
        LeftAlone {
            item: id(1),
            file: file.map(str::to_owned),
            why: "Disk: it's open.".into(),
        }
    }

    #[test]
    fn a_question_names_what_it_is_about() {
        let title = |chosen: &Chosen| chosen.delete_question().0;
        assert_eq!(
            title(&received(None, &["beach-day.mov"])),
            "Delete “beach-day.mov”?"
        );
        assert_eq!(
            title(&received(Some("Us"), &["a.jpg", "b.jpg"])),
            "Delete “2 photos”?"
        );
        assert_eq!(
            title(&received(Some("Bring milk"), &[])),
            "Delete “Bring milk”?"
        );
        let link = received(Some("https://www.example.com/a"), &[]);
        assert_eq!(title(&link), "Delete “example.com”?");
        let long = format!("{}.jpg.exe", "a".repeat(80));
        let long = title(&received(None, &[&long]));
        assert!(
            long.ends_with("….exe”?") && long.chars().count() < 50,
            "{long}"
        );
        let several = several(Direction::Incoming);
        assert_eq!(title(&several), "Delete 3 things and their files?");
        assert!(
            several
                .delete_question()
                .1
                .starts_with("Their files and messages go")
        );
        assert_eq!(
            several.forget_question().0,
            "Remove 3 things from the list?"
        );
    }

    #[test]
    fn a_question_says_what_stays() {
        let words = |chosen: Chosen| chosen.forget_question().1;
        assert_eq!(
            words(received(Some("hi"), &["a.jpg", "b.jpg"])),
            "Its files stay in the folder, and so does the message, as message.txt. To delete those too, choose Delete."
        );
        assert!(!words(received(None, &["a.jpg"])).contains("message"));
        assert!(!words(received(Some("hi"), &[])).contains("files"));
        assert_eq!(words(sent(Some("hi"), &[])), "Plop forgets this message.");
        assert!(!words(sent(None, &["a.jpg"])).contains("message"));
        assert!(words(several(Direction::Outgoing)).contains("original files"));
        // One that failed was never saved.
        let mut failed = item_of(&arrived(1, Some("hi"), &[]));
        failed.folder = None;
        let failed = Chosen::one(&failed);
        assert!(!failed.delete_question().1.contains("Recycle Bin"));
    }

    #[test]
    fn files_that_stayed_are_not_among_those_that_went() {
        let missing = |item: u8| MissingFile {
            item: id(item),
            position: 0,
        };
        let missing = [missing(1), missing(2), missing(2)];
        let left = [left(None)];
        assert_eq!(files_of(&missing, &left, true), 1);
        assert_eq!(files_of(&missing, &left, false), 2);
    }

    #[test]
    fn afterwards_it_says_what_really_happened() {
        let told = |chosen: &Chosen, outcome: Outcome| chosen.deleted_words(&outcome).1;
        let photos = received(Some("hi"), &["a.jpg", "b.jpg", "c.jpg"]);
        let there = || Outcome {
            has_message_file: true,
            ..Outcome::default()
        };
        assert_eq!(told(&photos, there()), "“3 photos” is in the Recycle Bin.");
        let missing = Outcome {
            missing: 2,
            ..there()
        };
        assert_eq!(
            told(&photos, missing),
            "“3 photos” is in the Recycle Bin. 2 files were already missing."
        );
        let missing = Outcome {
            missing: 3,
            ..Outcome::default()
        };
        assert_eq!(
            told(&photos, missing),
            "“3 photos” was removed from the list. What was saved of it was already missing."
        );
        let partly = Outcome {
            left: vec![left(Some("b.jpg"))],
            moved_of_left: 1,
            ..there()
        };
        assert_eq!(
            photos.deleted_words(&partly),
            (
                Tone::Warning,
                "“3 photos” stays in the list because of “b.jpg”. It's open. 1 other file is in the Recycle Bin.".to_owned()
            )
        );
        // An old note whose file isn't known.
        let unknown = Outcome {
            left: vec![left(None)],
            ..Outcome::default()
        };
        assert_eq!(
            told(&photos, unknown),
            "“3 photos” stays in the list. It's open."
        );
        let alone = Outcome {
            left: vec![left(Some("a.pdf"))],
            ..Outcome::default()
        };
        let paper = received(None, &["a.pdf"]);
        assert_eq!(told(&paper, alone), "“a.pdf” stays in the list. It's open.");
        let some = Outcome {
            left: vec![left(None)],
            missing: 1,
            ..Outcome::default()
        };
        assert_eq!(
            told(&several(Direction::Incoming), some),
            "2 things were deleted. What was saved of them is in the Recycle Bin. 1 file was already missing. 1 thing stays in the list. It's open."
        );
    }
}
