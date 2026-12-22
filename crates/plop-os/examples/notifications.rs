//! Shows real notifications and presses their real buttons, under a name of its own, for what unit
//! tests can't reach. It takes over the screen for about a minute, so don't use the PC meanwhile:
//! `cargo run -p plop-os --example notifications`

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

use plop_os::toast::{Sender, Toast};
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
    TreeScope_Children, TreeScope_Descendants, UIA_InvokePatternId,
};
use windows::core::HSTRING;
use windows_registry::CURRENT_USER;

const SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings";

/// Another name can be given, for what Windows remembers about one.
fn id() -> String {
    std::env::var("PLOP_NOTIFICATION_ID").unwrap_or_else(|_| "Plop.NotificationCheck".into())
}

fn sender() -> Sender {
    Sender {
        id: id(),
        class: 0x5D0E6A1B_7C43_4F0A_8E57_2B9D14C6F380,
    }
}

fn folder() -> PathBuf {
    std::env::temp_dir().join("plop-notification-test")
}

fn toast(tag: &str, title: &str, body: &str, buttons: &[&str]) -> Toast {
    Toast {
        group: "test",
        tag: tag.into(),
        title: title.into(),
        body: body.into(),
        click: format!("{tag} itself"),
        buttons: buttons
            .iter()
            .map(|label| ((*label).into(), format!("{tag} {label}")))
            .collect(),
        silent: true,
    }
}

/// Writes down each click: which process got it, how that was started, and what was sent.
fn note_clicks(how: &'static str) {
    sender()
        .serve_clicks(move |sent| {
            let line = format!("{how}\t{}\t{sent}\n", std::process::id());
            let file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(folder().join("clicks.txt"));
            file.unwrap().write_all(line.as_bytes()).unwrap();
        })
        .unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--toast") {
        note_clicks("started");
        sleep(Duration::from_secs(4));
        return;
    }
    if let [show, tag, title] = &args[..]
        && show == "show"
    {
        sender()
            .show(&toast(
                tag,
                title,
                "Shown by a program that ended",
                &["Copy"],
            ))
            .unwrap();
        return;
    }
    let _ = fs::remove_dir_all(folder());
    fs::create_dir_all(folder()).unwrap();
    let cleanup = Cleanup(sender());
    let mut test = Test::new();
    if args.first().is_some_and(|arg| arg == "dump") {
        sender()
            .show(&toast("d", "Dump", "body", &["Copy", "Open"]))
            .unwrap();
        sleep(Duration::from_secs(2));
        test.dump();
    } else {
        let wanted = |part: &str| args.is_empty() || args.iter().any(|arg| arg == part);
        for (part, run) in [
            ("closed", Test::closed as fn(&mut Test)),
            ("running", Test::running),
            ("content", Test::content),
            ("list", Test::list),
            ("off", Test::turned_off),
            ("gone", Test::gone),
        ] {
            if wanted(part) {
                run(&mut test);
            }
        }
    }
    drop(cleanup);
    println!("\n{} passed, {} failed", test.passed, test.failed);
    std::process::exit(i32::from(test.failed > 0));
}

/// Takes a name out of Windows again, also when a check panics.
struct Cleanup(Sender);

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.0.unregister();
        let _ = CURRENT_USER.remove_tree(format!(r"{SETTINGS}\{}", self.0.id));
        let _ = fs::remove_dir_all(folder());
    }
}

struct Test {
    screen: IUIAutomation,
    passed: usize,
    failed: usize,
}

impl Test {
    fn new() -> Self {
        register(&std::env::current_exe().unwrap());
        // SAFETY: plain COM calls on this thread.
        let screen = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL).unwrap()
        };
        Self {
            screen,
            passed: 0,
            failed: 0,
        }
    }

    fn check(&mut self, what: &str, holds: bool, found: impl std::fmt::Debug) {
        if holds {
            self.passed += 1;
            println!("ok      {what}");
        } else {
            self.failed += 1;
            println!("FAILED  {what}: {found:?}");
        }
    }

    /// The parts of every notification on the screen.
    fn on_screen(&self) -> Vec<IUIAutomationElement> {
        // SAFETY: plain COM calls; an element that went away gives an error, which is skipped.
        unsafe {
            let all = self.screen.CreateTrueCondition().unwrap();
            let Ok(windows) = self
                .screen
                .GetRootElement()
                .and_then(|root| root.FindAll(TreeScope_Children, &all))
            else {
                return Vec::new();
            };
            let mut parts = Vec::new();
            for i in 0..windows.Length().unwrap_or(0) {
                let Ok(window) = windows.GetElement(i) else {
                    continue;
                };
                let class = window.CurrentClassName().unwrap_or_default();
                let name = window.CurrentName().unwrap_or_default();
                if class != "Windows.UI.Core.CoreWindow"
                    || !name.to_string().contains("otification")
                {
                    continue;
                }
                let Ok(inside) = window.FindAll(TreeScope_Descendants, &all) else {
                    continue;
                };
                parts.extend(
                    (0..inside.Length().unwrap_or(0)).filter_map(|n| inside.GetElement(n).ok()),
                );
            }
            parts
        }
    }

    fn dump(&self) {
        for part in self.on_screen() {
            // SAFETY: plain COM calls.
            unsafe {
                let presses = part
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .is_ok();
                println!(
                    "{:?} class={} id={} name={:?} presses={presses}",
                    part.CurrentControlType(),
                    part.CurrentClassName().unwrap_or_default(),
                    part.CurrentAutomationId().unwrap_or_default(),
                    part.CurrentName().unwrap_or_default().to_string(),
                );
            }
        }
    }
}

fn register(exe: &Path) {
    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../plop-app/assets/app/plop.png");
    let command = format!("\"{}\" --toast", exe.display());
    sender()
        .register("Plop notification test", &icon, &command)
        .unwrap();
}

fn listed() -> Vec<ToastNotification> {
    let list = ToastNotificationManager::History()
        .and_then(|history| history.GetHistoryWithId(&HSTRING::from(id())))
        .unwrap();
    list.into_iter().collect()
}

/// A notification on the screen.
struct Shown {
    parts: Vec<(String, String, IUIAutomationElement)>,
}

impl Shown {
    fn text(&self, id: &str) -> String {
        let part = self.parts.iter().find(|(known, ..)| known == id);
        part.map(|(_, name, _)| name.clone()).unwrap_or_default()
    }

    fn buttons(&self) -> Vec<&str> {
        let verbs = self.parts.iter().filter(|(id, ..)| id == "VerbButton");
        verbs.map(|(_, name, _)| name.as_str()).collect()
    }

    /// Presses the button, or the notification itself for "".
    fn press(&self, button: &str) {
        match button {
            "" => self.press_part("NormalToastView"),
            _ => self.invoke(|id, name| id == "VerbButton" && name == button),
        }
    }

    fn press_part(&self, wanted: &str) {
        self.invoke(|id, _| id == wanted);
    }

    fn invoke(&self, wanted: impl Fn(&str, &str) -> bool) {
        let (.., part) = self
            .parts
            .iter()
            .find(|(id, name, _)| wanted(id, name))
            .unwrap();
        // SAFETY: plain COM calls.
        unsafe {
            part.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .and_then(|pattern| pattern.Invoke())
                .unwrap();
        }
    }
}

fn clicks() -> Vec<String> {
    let text = fs::read_to_string(folder().join("clicks.txt")).unwrap_or_default();
    text.lines().map(str::to_owned).collect()
}

impl Test {
    fn parts(&self) -> Shown {
        let named = |part: IUIAutomationElement| {
            // SAFETY: plain COM calls.
            let (id, name) = unsafe { (part.CurrentAutomationId(), part.CurrentName()) };
            let text = |found: windows::core::Result<windows::core::BSTR>| {
                found.unwrap_or_default().to_string()
            };
            (text(id), text(name), part)
        };
        Shown {
            parts: self.on_screen().into_iter().map(named).collect(),
        }
    }

    /// Waits for the notification with this title.
    fn find(&self, title: &str) -> Option<Shown> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            let shown = self.parts();
            if shown.text("Title2") == title {
                // Until it has slid in, a press is lost.
                sleep(Duration::from_millis(700));
                return Some(shown);
            }
            sleep(Duration::from_millis(100));
        }
        None
    }

    /// Presses, and gives what arrived, waiting long enough to see a second click.
    fn press(&mut self, title: &str, button: &str) -> Vec<String> {
        let before = clicks().len();
        let Some(shown) = self.find(title) else {
            return vec!["never shown".into()];
        };
        shown.press(button);
        let start = Instant::now();
        while clicks().len() == before && start.elapsed() < Duration::from_secs(10) {
            sleep(Duration::from_millis(20));
        }
        println!("        {} ms", start.elapsed().as_millis());
        sleep(Duration::from_millis(1500));
        clicks().split_off(before)
    }

    /// Nothing runs: Windows has to start the program, here from a folder with an awkward name.
    fn closed(&mut self) {
        let odd = folder().join("Tom & Jerry's é #1 100%");
        fs::create_dir_all(&odd).unwrap();
        let exe = odd.join("plop.exe");
        fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        register(&exe);
        for (tag, button, sent) in [("c1", "Copy", "c1 Copy"), ("c2", "", "c2 itself")] {
            let title = format!("Closed {tag}");
            Command::new(&exe)
                .args(["show", tag, &title])
                .status()
                .unwrap();
            let got = self.press(&title, button);
            let once = got.len() == 1
                && got[0].starts_with("started\t")
                && got[0].ends_with(&format!("\t{sent}"));
            self.check(
                &format!("closed: {sent:?} starts it and arrives once"),
                once,
                got,
            );
            sleep(Duration::from_secs(4));
        }
        register(&std::env::current_exe().unwrap());
    }

    fn running(&mut self) {
        note_clicks("running");
        for (tag, button, sent) in [
            ("r1", "Copy", "r1 Copy"),
            ("r2", "Open link", "r2 Open link"),
            ("r3", "", "r3 itself"),
        ] {
            let title = format!("Running {tag}");
            sender()
                .show(&toast(tag, &title, "b", &["Copy", "Open link"]))
                .unwrap();
            let got = self.press(&title, button);
            let wanted = format!("running\t{}\t{sent}", std::process::id());
            self.check(
                &format!("running: {sent:?} arrives once"),
                got == [wanted],
                got,
            );
        }
    }

    fn content(&mut self) {
        let long = "word ".repeat(40);
        let faces = "\u{1F469}\u{200D}\u{1F469}\u{200D}\u{1F467}".repeat(40);
        for (what, title, body) in [
            (
                "markup",
                "<b>\"Tom & Jerry's\"</b>",
                "</text>]]> $(calc) `n %TEMP% {0} \\",
            ),
            ("accents", "Zoë → naïve ✓", "日本語 Ελληνικά ß"),
            ("right to left", "مرحبا", "שלום abc"),
            ("lines", "Two lines", "one\ntwo"),
            ("long", "Long text", long.trim_end()),
            ("emoji", "Emoji \u{1F986}", &faces),
        ] {
            let start = Instant::now();
            let sent = sender().show(&toast("k", title, body, &["Copy", "Ünter & über"]));
            let took = start.elapsed();
            self.check(
                &format!("{what}: sent within 100 ms"),
                sent.is_ok() && took.as_millis() < 100,
                (sent, took),
            );
            let shown = self.find(title);
            let found = shown.as_ref().map(|s| {
                (
                    s.text("SenderName"),
                    s.text("MessageText2"),
                    s.buttons().join("|"),
                )
            });
            let wanted = (
                "Plop notification test".to_owned(),
                body.to_owned(),
                "Copy|Ünter & über".to_owned(),
            );
            self.check(
                &format!("{what}: shown as written"),
                found.as_ref() == Some(&wanted),
                found,
            );
            sender().withdraw("test", "k");
        }
        for (what, title, body) in [
            ("no title", "", "Only a body"),
            ("no body", "Only a title", ""),
        ] {
            let sent = sender().show(&toast("k", title, body, &[]));
            self.check(&format!("{what}: accepted"), sent.is_ok(), sent);
            sender().withdraw("test", "k");
        }
        for (what, unit) in [
            ("plain", "x"),
            ("escaped", "\""),
            ("three-byte", "日"),
            ("emoji", "\u{1F986}"),
        ] {
            let fits = |n: &usize| {
                sender()
                    .show(&toast("size", "Size", &unit.repeat(*n), &[]))
                    .is_ok()
            };
            let (mut low, mut high) = (0, 20_000);
            while high - low > 1 {
                let middle = (low + high) / 2;
                if fits(&middle) {
                    low = middle
                } else {
                    high = middle
                }
            }
            println!("        at most {low} {what} characters");
        }
        sender().withdraw("test", "size");
    }

    fn list(&mut self) {
        let start = Instant::now();
        let failed = (0..40)
            .filter(|n| {
                sender()
                    .show(&toast(&format!("m{n}"), &format!("Many {n}"), "b", &[]))
                    .is_err()
            })
            .count();
        self.check("40 at once: none refused", failed == 0, failed);
        println!("        {} ms", start.elapsed().as_millis());
        sleep(Duration::from_secs(1));
        let kept = listed();
        let newest = kept.iter().any(|t| t.Tag().unwrap() == "m39");
        self.check("40 at once: the newest are kept", newest, kept.len());
        println!("        {} in the list", kept.len());
        sender().withdraw_group("test");
        sleep(Duration::from_millis(500));
        self.check(
            "a group is withdrawn together",
            listed().is_empty(),
            listed().len(),
        );

        for title in ["First", "Second", "Third"] {
            sender().show(&toast("same", title, "b", &[])).unwrap();
        }
        let shown = self.find("Third").is_some();
        self.check(
            "the same tag replaces",
            shown && listed().len() == 1,
            (shown, listed().len()),
        );
        sender().withdraw("test", "same");
        sleep(Duration::from_secs(1));
        let left = self.on_screen().len();
        self.check(
            "withdrawn from the screen too",
            left == 0 && listed().is_empty(),
            (left, listed().len()),
        );
    }

    /// Turned off as a person does it, in the notification's own menu. Windows remembers that for
    /// good, so each run uses a new name.
    fn turned_off(&mut self) {
        let mut off = sender();
        let seconds = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        off.id = format!("{}.{seconds}", id());
        let _cleanup = Cleanup(off.clone());
        let icon = Path::new(r"C:\nowhere\x.png");
        off.register("Plop notification test", icon, "none")
            .unwrap();
        println!(
            "        before the first: {}",
            off.is_turned_off_in_windows()
        );
        off.show(&toast("off", "Turn me off", "b", &[])).unwrap();
        self.check("on at first", !off.is_turned_off_in_windows(), ());
        let shown = self.find("Turn me off").unwrap();
        shown.press_part("SettingsButton");
        let item = "TurnOffNotificationsMenuItem";
        let start = Instant::now();
        while !self.parts().parts.iter().any(|(id, ..)| id == item) {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "the menu didn't open"
            );
            sleep(Duration::from_millis(100));
        }
        self.parts().press_part(item);
        let start = Instant::now();
        while !off.is_turned_off_in_windows() && start.elapsed() < Duration::from_secs(5) {
            sleep(Duration::from_millis(20));
        }
        self.check(
            "turned off in Windows is noticed",
            off.is_turned_off_in_windows(),
            (),
        );
        println!("        after {} ms", start.elapsed().as_millis());
        let sent = off.show(&toast("off", "While off", "b", &[]));
        println!("        sending while off: {sent:?}");
    }

    fn gone(&mut self) {
        let command = format!("\"{}\" --toast", std::env::current_exe().unwrap().display());
        sender()
            .register(
                "Plop notification test",
                Path::new(r"C:\nowhere\x.png"),
                &command,
            )
            .unwrap();
        sender().show(&toast("i", "No icon", "b", &[])).unwrap();
        let shown = self.find("No icon").is_some();
        self.check("shown without its icon file", shown, ());
        sender().unregister();
        sleep(Duration::from_millis(500));
        let left = [
            format!(r"Software\Classes\AppUserModelId\{}", id()),
            r"Software\Classes\CLSID\{5D0E6A1B-7C43-4F0A-8E57-2B9D14C6F380}".to_owned(),
        ]
        .into_iter()
        .filter(|key| CURRENT_USER.open(key).is_ok())
        .count();
        self.check("nothing stays in the registry", left == 0, left);
        self.check(
            "nothing stays in the list",
            listed().is_empty(),
            listed().len(),
        );
    }
}
