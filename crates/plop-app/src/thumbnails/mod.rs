//! Small pictures of the files on the screen, made by another process and kept while there's room.

pub mod helper;

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{AppContext as _, Context, Entity, Global, RenderImage};
use image::Frame;

use helper::{Answer, Ask, Helper};

/// Room for about 250 tiles.
const MOST_BYTES: usize = 48 << 20;
/// One slow file shouldn't hold up all the others.
const HELPERS: usize = 2;
/// A helper nobody needs ends after this, which frees its memory.
const IDLE: Duration = Duration::from_secs(30);
/// Sizes that are asked for, in steps: a window that's made wider doesn't need new pictures at
/// every pixel.
const STEP: u32 = 64;

/// A file as pictures are kept for it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct File {
    /// None while it hasn't arrived yet.
    pub path: Option<PathBuf>,
    pub ending: String,
}

/// What to show for a file.
#[derive(Clone)]
pub enum Look {
    Picture(Arc<RenderImage>),
    Icon {
        /// None if Windows has none.
        icon: Option<Arc<RenderImage>>,
        is_missing: bool,
    },
}

impl Look {
    fn image(&self) -> Option<&Arc<RenderImage>> {
        match self {
            Self::Picture(image) => Some(image),
            Self::Icon { icon, .. } => icon.as_ref(),
        }
    }

    fn bytes(&self) -> usize {
        let image = self.image().and_then(|image| image.as_bytes(0));
        image.map_or(0, <[u8]>::len)
    }
}

struct Known {
    look: Look,
    edge: u32,
    /// The latest round it was on the screen.
    seen: u64,
}

type Start = fn() -> io::Result<Helper>;

/// How helpers start, for tests that want pictures. Others get none.
pub struct Starting(pub Start);
impl Global for Starting {}

pub struct Thumbnails {
    known: HashMap<File, Known>,
    bytes: usize,
    round: u64,
    /// What this round shows and how large, each file once.
    wanted: Vec<(File, u32)>,
    queue: Arc<Queue>,
    start: Option<Start>,
    found: UnboundedSender<(File, u32, Look)>,
}

impl Thumbnails {
    pub fn new(cx: &mut gpui::App) -> Entity<Self> {
        let start = match cx.try_global::<Starting>() {
            Some(starting) => Some(starting.0),
            None => (!cfg!(test)).then_some(Helper::start as Start),
        };
        cx.new(|cx| Self::on(start, cx))
    }

    fn on(start: Option<Start>, cx: &mut Context<Self>) -> Self {
        let (found, mut finds) = unbounded();
        cx.spawn(async move |this, cx| {
            while let Some((file, edge, look)) = finds.next().await {
                let kept = this.update(cx, |this, cx| {
                    this.keep(file, edge, look, cx);
                    cx.notify();
                });
                if kept.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            known: HashMap::new(),
            bytes: 0,
            round: 0,
            wanted: Vec::new(),
            queue: Arc::default(),
            start,
            found,
        }
    }

    /// Starts a round of `look`s for what's on the screen now.
    pub fn begin(&mut self) {
        self.round += 1;
        self.wanted.clear();
    }

    /// What's known of a file. The rest is asked for at the end of the round. `edge` is the longer
    /// side of its place on the screen, in pixels.
    pub fn look(&mut self, file: &File, edge: u32) -> Option<Look> {
        let edge = edge.clamp(1, 1024).next_multiple_of(STEP);
        match self.wanted.iter_mut().find(|(known, _)| known == file) {
            Some((_, largest)) => *largest = edge.max(*largest),
            None => self.wanted.push((file.clone(), edge)),
        }
        self.known.get_mut(file).map(|known| {
            known.seen = self.round;
            known.look.clone()
        })
    }

    /// Asks for what's wanted, instead of anything an earlier round wanted and didn't get yet.
    pub fn finish(&mut self) {
        let Some(start) = self.start else { return };
        let mut queue = self.queue.lock();
        let busy = std::mem::take(&mut queue.busy);
        let mut wanted = std::mem::take(&mut self.wanted);
        wanted.retain(|wanted| {
            let known = self.known.get(&wanted.0);
            known.is_none_or(|known| known.edge != wanted.1) && !busy.contains(wanted)
        });
        queue.busy = busy;
        // Taken from the end.
        wanted.reverse();
        queue.waiting = wanted;
        if queue.waiting.is_empty() {
            return;
        }
        while queue.workers < HELPERS {
            queue.workers += 1;
            let (queue, found) = (self.queue.clone(), self.found.clone());
            thread::spawn(move || work(&queue, start, &found));
        }
        self.queue.changed.notify_all();
    }

    fn keep(&mut self, file: File, edge: u32, look: Look, cx: &mut Context<Self>) {
        self.bytes += look.bytes();
        let seen = self.round;
        let known = Known { look, edge, seen };
        if let Some(before) = self.known.insert(file, known) {
            self.let_go(&before.look, cx);
        }
        while self.bytes > MOST_BYTES {
            let oldest = self.known.iter().min_by_key(|(_, known)| known.seen);
            let Some((file, _)) = oldest.filter(|(_, known)| known.seen < self.round) else {
                break;
            };
            let file = file.clone();
            if let Some(known) = self.known.remove(&file) {
                self.let_go(&known.look, cx);
            }
        }
    }

    fn let_go(&mut self, look: &Look, cx: &mut Context<Self>) {
        self.bytes -= look.bytes();
        if let Some(image) = look.image() {
            // The graphics card has a copy too.
            cx.drop_image(image.clone(), None);
        }
    }

    /// Looks again for files that weren't there: the person may have brought them back.
    pub fn look_again(&mut self, cx: &mut Context<Self>) {
        let is_missing = |known: &Known| {
            matches!(
                known.look,
                Look::Icon {
                    is_missing: true,
                    ..
                }
            )
        };
        let missing = self.known.extract_if(|_, known| is_missing(known));
        for (_, known) in missing.collect::<Vec<_>>() {
            self.let_go(&known.look, cx);
        }
        cx.notify();
    }
}

impl Drop for Thumbnails {
    fn drop(&mut self) {
        let mut queue = self.queue.lock();
        queue.is_closed = true;
        queue.waiting.clear();
        self.queue.changed.notify_all();
    }
}

#[derive(Default)]
struct Queue {
    line: Mutex<Line>,
    changed: Condvar,
}

#[derive(Default)]
struct Line {
    waiting: Vec<(File, u32)>,
    busy: Vec<(File, u32)>,
    workers: usize,
    is_closed: bool,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Line> {
        self.line.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next file to look at. None after a while without one, or when nobody wants any more.
    fn take(&self) -> Option<(File, u32)> {
        let line = self.lock();
        let is_idle = |line: &mut Line| line.waiting.is_empty() && !line.is_closed;
        let waited = self.changed.wait_timeout_while(line, IDLE, is_idle);
        let (mut line, _) = waited.unwrap_or_else(PoisonError::into_inner);
        let next = line.waiting.pop().filter(|_| !line.is_closed);
        match &next {
            Some(next) => line.busy.push(next.clone()),
            // Under the same lock, so whoever asks next starts another worker.
            None => line.workers -= 1,
        }
        next
    }
}

fn work(queue: &Queue, start: Start, found: &UnboundedSender<(File, u32, Look)>) {
    let mut helper = None;
    while let Some((file, edge)) = queue.take() {
        let look = find(&mut helper, start, &file, edge);
        let _ = found.unbounded_send((file.clone(), edge, look));
        let mut line = queue.lock();
        line.busy.retain(|busy| *busy != (file.clone(), edge));
    }
}

/// Asks the helper. After a file it can't cope with, another one gives that file's icon.
fn find(helper: &mut Option<Helper>, start: Start, file: &File, edge: u32) -> Look {
    let mut ask = Ask {
        path: file.path.clone(),
        ending: file.ending.clone(),
        edge,
    };
    for path in [file.path.clone(), None] {
        ask.path = path;
        if helper.is_none() {
            *helper = start()
                .inspect_err(|e| tracing::warn!(err = %e, "thumbnails can't be made"))
                .ok();
        }
        let Some(running) = helper else { break };
        if let Some(answer) = running.ask(&ask) {
            return look(answer);
        }
        // Its end is all the log gets to know.
        tracing::info!("a file's thumbnail took too long or crashed its process");
        *helper = None;
    }
    Look::Icon {
        icon: None,
        is_missing: false,
    }
}

fn look(answer: Answer) -> Look {
    let picture = answer.picture.map(Frame::new);
    let image = picture.map(|frame| Arc::new(RenderImage::new([frame])));
    match (image, answer.about) {
        (Some(image), about) if !about.is_icon => Look::Picture(image),
        (icon, about) => Look::Icon {
            icon,
            is_missing: about.is_missing,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> File {
        File {
            path: Some(name.into()),
            ending: "png".into(),
        }
    }

    fn picture(side: u32) -> Look {
        let frame = Frame::new(image::RgbaImage::new(side, side));
        Look::Picture(Arc::new(RenderImage::new([frame])))
    }

    #[gpui::test]
    fn only_what_is_on_the_screen_is_asked_for_and_kept(cx: &mut gpui::TestAppContext) {
        let thumbnails = cx.new(|cx| {
            let thumbnails = Thumbnails::on(Some(helper::beside), cx);
            // Nobody takes anything from the queue.
            thumbnails.queue.lock().workers = HELPERS;
            thumbnails
        });
        thumbnails.update(cx, |this, cx| {
            let waiting = |this: &Thumbnails| -> Vec<File> {
                let line = this.queue.lock();
                line.waiting.iter().map(|(file, _)| file.clone()).collect()
            };
            this.begin();
            assert!(this.look(&file("a"), 100).is_none());
            this.look(&file("b"), 100);
            this.finish();
            assert_eq!(waiting(this), [file("b"), file("a")]);
            // The person scrolled on.
            this.begin();
            this.look(&file("c"), 100);
            this.finish();
            assert_eq!(waiting(this), [file("c")]);

            this.keep(file("c"), 128, picture(128), cx);
            this.begin();
            assert!(this.look(&file("c"), 90).is_some(), "close enough");
            this.finish();
            assert_eq!(waiting(this), []);
            this.begin();
            assert!(this.look(&file("c"), 300).is_some(), "until there's more");
            // The same file, large and in a list below.
            this.look(&file("c"), 40);
            this.finish();
            assert_eq!(this.queue.lock().waiting, [(file("c"), 320)]);

            for number in 0..40 {
                this.begin();
                this.keep(file(&number.to_string()), 1024, picture(1024), cx);
            }
            assert!(this.bytes <= MOST_BYTES);
            assert_eq!(this.known.len(), MOST_BYTES / (1024 * 1024 * 4));
            assert!(this.known.contains_key(&file("39")));
        });
    }

    #[test]
    fn a_file_that_ends_the_helper_gets_its_icon_from_the_next() {
        /// Ends as soon as it's asked about a file, like one that crashes.
        fn fragile() -> io::Result<Helper> {
            use std::io::{BufRead as _, BufReader};
            let (asked, input) = io::pipe()?;
            let (output, answered) = io::pipe()?;
            thread::spawn(move || {
                let mut line = String::new();
                let mut asked = BufReader::new(asked);
                while asked.read_line(&mut line).is_ok_and(|read| read > 0) {
                    if !line.contains(r#""path":null"#) {
                        return;
                    }
                    helper::serve(line.as_bytes(), &answered).unwrap();
                    line.clear();
                }
            });
            Ok(Helper::on(input, output, None))
        }
        let look = find(&mut None, fragile, &file("photo.png"), 64);
        assert!(matches!(look, Look::Icon { icon: Some(_), .. }));
    }
}
