//! The process that makes the pictures: `plop --thumbnails`. A broken file can hang or crash
//! whatever looks inside it, so that's never Plop itself. Each line on its input asks for a
//! picture, and each answer is a line about the picture and then its pixels.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use image::RgbaImage;
use image::imageops::thumbnail;
use plop_os::process::Leash;
use plop_os::thumbnail::{Bitmap, Explorer};
use serde::{Deserialize, Serialize};

pub const ARGUMENT: &str = "--thumbnails";
/// Reading a whole photo of 100 megapixels takes 400 MB.
const MOST_MEMORY: usize = 1 << 30;
/// Longer than a slow drive needs, and short enough that the other pictures still come.
const PATIENCE: Duration = Duration::from_secs(8);
/// No picture that was asked for has a longer side.
const LONGEST: u32 = 4096;

/// Files that only point to something else. Looking inside one could reach out to a server that
/// whoever made it chose.
const POINTERS: [&str; 13] = [
    "appref-ms",
    "deskthemepack",
    "lnk",
    "library-ms",
    "msstyles",
    "pif",
    "scf",
    "search-ms",
    "searchconnector-ms",
    "theme",
    "themepack",
    "url",
    "website",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    /// None for only the icon of its kind.
    pub path: Option<PathBuf>,
    pub ending: String,
    /// The picture will fill a square with sides of this many pixels.
    pub edge: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct About {
    width: u32,
    height: u32,
    /// Windows' icon for this kind of file, as there's no picture of what's in it.
    pub is_icon: bool,
    /// The file isn't there any more.
    pub is_missing: bool,
}

#[derive(Debug)]
pub struct Answer {
    pub about: About,
    /// Blue, green, red and how opaque it is. None if there isn't even an icon.
    pub picture: Option<RgbaImage>,
}

/// Answers until the input ends.
pub fn serve(input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let explorer = Explorer::new()?;
    for line in input.lines() {
        let ask: Ask = serde_json::from_str(&line?)?;
        let (about, pixels) = answer(&explorer, &ask);
        writeln!(output, "{}", serde_json::to_string(&about)?)?;
        output.write_all(&pixels)?;
        output.flush()?;
    }
    Ok(())
}

/// What `plop --thumbnails` does. It ends together with the Plop that started it.
pub fn run() -> io::Result<()> {
    // Without a message from Windows.
    plop_os::process::on_crash(|| {});
    serve(io::stdin().lock(), io::stdout().lock())
}

fn answer(explorer: &Explorer, ask: &Ask) -> (About, Vec<u8>) {
    let ending = ask.ending.to_ascii_lowercase();
    let found = match &ask.path {
        None => Err(io::ErrorKind::Unsupported.into()),
        Some(path) if POINTERS.contains(&ending.as_str()) => {
            Err(match path.symlink_metadata().map_err(|e| e.kind()) {
                Err(io::ErrorKind::NotFound) => io::ErrorKind::NotFound.into(),
                _ => io::ErrorKind::Unsupported.into(),
            })
        }
        // A phone's screenshot is more than twice as high as wide.
        Some(path) => explorer.thumbnail(path, ask.edge * 9 / 4),
    };
    let about = |picture: &RgbaImage, is_icon, is_missing| About {
        width: picture.width(),
        height: picture.height(),
        is_icon,
        is_missing,
    };
    let why = match found.map(|bitmap| cover(bitmap, ask.edge)) {
        Ok(Some(picture)) => return (about(&picture, false, false), picture.into_raw()),
        Ok(None) => io::ErrorKind::InvalidData,
        Err(e) => e.kind(),
    };
    let icon = explorer.icon(&ending, ask.edge / 2).ok();
    let icon = icon.and_then(whole).unwrap_or_default();
    let is_missing = why == io::ErrorKind::NotFound;
    (about(&icon, true, is_missing), icon.into_raw())
}

fn whole(bitmap: Bitmap) -> Option<RgbaImage> {
    RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.pixels)
}

/// Shrinks a picture until its shorter side is `edge`.
fn cover(bitmap: Bitmap, edge: u32) -> Option<RgbaImage> {
    let picture = whole(bitmap)?;
    let (width, height) = picture.dimensions();
    let shorter = width.min(height);
    if shorter <= edge {
        return Some(picture);
    }
    let shrunk = |side: u32| (u64::from(side) * u64::from(edge) / u64::from(shorter)) as u32;
    Some(thumbnail(&picture, shrunk(width), shrunk(height)))
}

/// A running helper, seen from Plop.
pub struct Helper {
    input: Box<dyn Write + Send>,
    answers: Receiver<Answer>,
    /// Ends it when it's dropped, whatever it's doing.
    _leash: Option<Leash>,
}

impl Helper {
    pub fn start() -> io::Result<Self> {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        let mut child = Command::new(std::env::current_exe()?)
            .arg(ARGUMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
            .spawn()?;
        let leash = Leash::hold(&child, MOST_MEMORY).inspect_err(|_| {
            let _ = child.kill();
        })?;
        let (input, output) = (child.stdin.take(), child.stdout.take());
        let (Some(input), Some(output)) = (input, output) else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        Ok(Self::on(input, output, Some(leash)))
    }

    /// One that listens to `input` and answers through `output`.
    pub fn on(
        input: impl Write + Send + 'static,
        output: impl Read + Send + 'static,
        leash: Option<Leash>,
    ) -> Self {
        let (sender, answers) = channel();
        // Reading from a pipe can't be given up, so a thread does it, which ends with the helper.
        thread::spawn(move || {
            let mut output = BufReader::new(output);
            while let Ok(answer) = read(&mut output) {
                if sender.send(answer).is_err() {
                    break;
                }
            }
        });
        Self {
            input: Box::new(input),
            answers,
            _leash: leash,
        }
    }

    /// None when it crashed or takes too long. Then it's of no use any more.
    pub fn ask(&mut self, ask: &Ask) -> Option<Answer> {
        self.ask_within(ask, PATIENCE)
    }

    fn ask_within(&mut self, ask: &Ask, patience: Duration) -> Option<Answer> {
        let line = serde_json::to_string(ask).ok()?;
        writeln!(self.input, "{line}").ok()?;
        self.input.flush().ok()?;
        self.answers.recv_timeout(patience).ok()
    }
}

fn read(output: &mut impl BufRead) -> io::Result<Answer> {
    let mut line = String::new();
    output.by_ref().take(1000).read_line(&mut line)?;
    let about: About = serde_json::from_str(&line)?;
    if about.width.max(about.height) > LONGEST {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut pixels = vec![0; about.width as usize * about.height as usize * 4];
    output.read_exact(&mut pixels)?;
    let picture = RgbaImage::from_raw(about.width, about.height, pixels);
    Ok(Answer {
        about,
        picture: picture.filter(|picture| !picture.is_empty()),
    })
}

/// What a file is asked for by: where it is, and the ending that says what kind it is.
pub fn ending(name: &str) -> String {
    let ending = Path::new(name).extension().unwrap_or_default();
    ending.to_string_lossy().to_lowercase()
}

/// A helper on a thread of this process, for tests.
#[cfg(test)]
pub fn beside() -> io::Result<Helper> {
    let (asked, input) = io::pipe()?;
    let (output, answered) = io::pipe()?;
    thread::spawn(move || serve(BufReader::new(asked), answered));
    Ok(Helper::on(input, output, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(path: Option<PathBuf>, ending: &str) -> Ask {
        Ask {
            path,
            ending: ending.into(),
            edge: 100,
        }
    }

    #[test]
    fn answers_with_a_picture_or_an_icon() {
        let folder = std::env::temp_dir().join(format!("plop-test-helper-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let photo = folder.join("ünï photo.png");
        RgbaImage::from_pixel(600, 300, image::Rgba([200, 10, 10, 255]))
            .save(&photo)
            .unwrap();
        let link = folder.join("photo.lnk");
        std::fs::copy(&photo, &link).unwrap();
        let mut helper = beside().unwrap();
        let mut about = |ask: Ask| {
            let answer = helper.ask_within(&ask, 8 * PATIENCE).unwrap();
            let size = answer.picture.map(|p| p.dimensions());
            (size, answer.about.is_icon, answer.about.is_missing)
        };
        let (size, is_icon, _) = about(ask(Some(photo.clone()), "png"));
        assert_eq!((size, is_icon), (Some((200, 100)), false));
        let icon = Some((50, 50));
        assert_eq!(about(ask(Some(link), "lnk")), (icon, true, false));
        assert_eq!(about(ask(None, "zip")), (icon, true, false));
        std::fs::remove_dir_all(folder).unwrap();
        assert_eq!(about(ask(Some(photo), "png")), (icon, true, true));
    }

    #[test]
    fn a_helper_that_hangs_or_talks_nonsense_is_given_up() {
        let soon = Duration::from_millis(50);
        let (output, _answered) = io::pipe().unwrap();
        let mut silent = Helper::on(io::sink(), output, None);
        assert!(silent.ask_within(&ask(None, "zip"), soon).is_none());

        for nonsense in [
            "hello\n",
            r#"{"width":90000,"height":90000,"is_icon":true,"is_missing":false}"#,
        ] {
            let mut helper = Helper::on(io::sink(), nonsense.as_bytes(), None);
            assert!(helper.ask_within(&ask(None, "zip"), PATIENCE).is_none());
        }
    }
}
