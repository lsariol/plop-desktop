//! What the person chose for this app. The engine keeps the account and the received-files folder.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE: &str = "settings.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnClose {
    #[default]
    KeepRunning,
    Quit,
}

/// How the library shows its things.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum View {
    #[default]
    Tiles,
    List,
    /// Photos and videos only.
    Gallery,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub on_close: OnClose,
    pub notifications: bool,
    /// The first-run steps were finished.
    pub set_up: bool,
    /// The server this PC was last signed in to.
    pub server: Option<String>,
    pub window: Option<Placement>,
    /// Whether a shortcut opens Quick Send from anywhere.
    pub use_shortcut: bool,
    /// The one the person chose, as it's shown: `Ctrl+Alt+K`. None for one of Plop's own.
    pub shortcut: Option<String>,
    /// Quick Send stays in front of other windows.
    pub quick_on_top: bool,
    /// For Received and Sent alike.
    pub view: View,
    /// How a transfer goes or went is shown in full.
    pub shows_transfer: bool,
}

/// The first of these that's free opens Quick Send until the person chooses another. Ctrl+Alt+P
/// types a character on some keyboards, and the last one does on none.
pub const SHORTCUTS: [&str; 3] = ["Ctrl+Alt+P", "Ctrl+Alt+Shift+P", "Ctrl+Alt+F9"];

impl Default for Preferences {
    fn default() -> Self {
        Self {
            on_close: OnClose::default(),
            notifications: true,
            set_up: false,
            server: None,
            window: None,
            use_shortcut: true,
            shortcut: None,
            quick_on_top: true,
            view: View::default(),
            shows_transfer: false,
        }
    }
}

/// Where the window was, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

impl Placement {
    fn is_usable(&self) -> bool {
        let numbers = [self.x, self.y, self.width, self.height];
        numbers.iter().all(|n| n.is_finite()) && self.width >= 200.0 && self.height >= 200.0
    }
}

impl Preferences {
    /// Reads them. A missing or damaged file gives the defaults: nothing in it is worth stopping for.
    pub fn load(folder: &Path) -> Self {
        let mut read: Self = match std::fs::read_to_string(folder.join(FILE)) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!(err = %e, "settings.json can't be read, so Plop uses its defaults");
                Self::default()
            }),
            Err(_) => Self::default(),
        };
        read.window = read.window.filter(Placement::is_usable);
        read.shortcut = read.shortcut.filter(|s| plop_os::hotkey::is_shortcut(s));
        read
    }

    pub fn save(&self, folder: &Path) -> io::Result<()> {
        std::fs::create_dir_all(folder)?;
        let draft = folder.join("settings.json.new");
        std::fs::write(&draft, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(draft, folder.join(FILE))
    }
}

/// What the pressed keys are as a shortcut, or why they can't be one.
pub fn shortcut_of(pressed: &gpui::Keystroke) -> Result<String, &'static str> {
    let modifiers = &pressed.modifiers;
    let key = pressed.key.to_ascii_uppercase();
    let is_letter = key.len() == 1 && key.chars().all(|c| c.is_ascii_alphanumeric());
    let function = function_key(&key);
    let held: Vec<&str> = [
        (modifiers.control, "Ctrl"),
        (modifiers.alt, "Alt"),
        (modifiers.shift, "Shift"),
    ]
    .into_iter()
    .filter_map(|(is_held, name)| is_held.then_some(name))
    .collect();
    match function {
        _ if modifiers.platform => {
            return Err("Windows keeps its own key for itself. Use Ctrl, Alt and Shift.");
        }
        Some(12) => return Err("Windows keeps F12 for itself. Choose another key."),
        Some(4) if held == ["Alt"] => {
            return Err("Alt+F4 closes windows. Choose another one.");
        }
        Some(10) if held == ["Shift"] => {
            return Err("Shift+F10 opens menus. Choose another one.");
        }
        Some(_) => {}
        None if !is_letter => {
            return Err("Use an F key, or a letter or digit with two of Ctrl, Alt and Shift.");
        }
        None if !modifiers.control && !modifiers.alt => {
            return Err(
                "You couldn't type that any more. Hold two of Ctrl, Alt and Shift with it, or use an F key.",
            );
        }
        None if held.len() < 2 => {
            return Err(
                "Other programs would miss that one. Hold two of Ctrl, Alt and Shift, or use an F key.",
            );
        }
        None => {}
    }
    let keys: Vec<&str> = held.into_iter().chain([&key[..]]).collect();
    Ok(keys.join("+"))
}

/// The number of an F key, from 1 to 24.
fn function_key(key: &str) -> Option<u8> {
    let number = key.strip_prefix('F')?.parse().ok()?;
    (1..=24).contains(&number).then_some(number)
}

/// Whether many programs use a shortcut themselves, such as F5 or Ctrl+F4.
pub fn is_missed_elsewhere(shortcut: &str) -> bool {
    let keys: Vec<&str> = shortcut.split('+').collect();
    let number = keys.last().and_then(|key| function_key(key));
    keys.len() < 3 && number.is_some_and(|number| number < 12)
}

/// Why received files can't go to a folder, if they can't: an update or an uninstall empties
/// Plop's own ones.
pub fn folder_problem(folder: &Path, own: &[PathBuf]) -> Option<&'static str> {
    let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    let folder = lower(folder);
    own.iter()
        .any(|own| folder.starts_with(lower(own)))
        .then_some("That folder belongs to Plop itself, and updates empty it. Choose another one.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_are_kept_and_damage_is_survived() {
        let folder = std::env::temp_dir().join(format!("plop-test-prefs-{}", std::process::id()));
        assert_eq!(Preferences::load(&folder), Preferences::default());
        let changed = Preferences {
            on_close: OnClose::Quit,
            notifications: false,
            server: Some("https://plop.example".into()),
            view: View::List,
            ..Preferences::default()
        };
        changed.save(&folder).unwrap();
        assert_eq!(Preferences::load(&folder), changed);

        // From an older version, which knew fewer settings.
        std::fs::write(folder.join(FILE), r#"{"set_up": true}"#).unwrap();
        let old = Preferences::load(&folder);
        assert!(old.set_up && old.notifications && old.use_shortcut);
        std::fs::write(folder.join(FILE), r#"{"shortcut": "Ctrl+"}"#).unwrap();
        assert_eq!(Preferences::load(&folder).shortcut, None);
        let tiny = r#"{"window": {"x":0,"y":0,"width":3,"height":3,"maximized":false}}"#;
        std::fs::write(folder.join(FILE), tiny).unwrap();
        assert_eq!(Preferences::load(&folder).window, None);
        std::fs::write(folder.join(FILE), "{").unwrap();
        assert_eq!(Preferences::load(&folder), Preferences::default());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_shortcut_never_takes_one_that_programs_use() {
        let of = |keys: &str| shortcut_of(&gpui::Keystroke::parse(keys).unwrap());
        assert_eq!(of("ctrl-alt-p").as_deref(), Ok("Ctrl+Alt+P"));
        assert_eq!(of("ctrl-shift-7").as_deref(), Ok("Ctrl+Shift+7"));
        assert_eq!(of("ctrl-alt-shift-f9").as_deref(), Ok("Ctrl+Alt+Shift+F9"));
        for not in ["p", "7", "shift-a"] {
            assert!(of(not).unwrap_err().contains("type"), "{not}");
        }
        for not in [
            "ctrl-c",
            "alt-x",
            "f12",
            "ctrl-alt-f12",
            "alt-f4",
            "shift-f10",
            "win-f5",
            "f25",
            "ctrl-alt-enter",
        ] {
            assert!(of(not).is_err(), "{not}");
        }
        for keys in ["ctrl-alt-p", "alt-shift-f1", "ctrl-shift-0"] {
            assert!(plop_os::hotkey::is_shortcut(&of(keys).unwrap()));
        }
        assert!(SHORTCUTS.iter().all(|s| plop_os::hotkey::is_shortcut(s)));
    }

    #[test]
    fn an_f_key_can_be_the_whole_shortcut() {
        let of = |keys: &str| shortcut_of(&gpui::Keystroke::parse(keys).unwrap()).unwrap();
        for number in (1..=24).filter(|number| *number != 12) {
            let alone = of(&format!("f{number}"));
            assert_eq!(alone, format!("F{number}"));
            assert!(plop_os::hotkey::is_shortcut(&alone));
            assert_eq!(is_missed_elsewhere(&alone), number < 12, "{alone}");
            // Programs use these too, such as Ctrl+F4.
            let held = of(&format!("ctrl-f{number}"));
            assert_eq!(held, format!("Ctrl+F{number}"));
            assert_eq!(is_missed_elsewhere(&held), number < 12, "{held}");
            assert!(!is_missed_elsewhere(&of(&format!("ctrl-shift-f{number}"))));
        }
        assert_eq!(of("ctrl-alt-shift-f24"), "Ctrl+Alt+Shift+F24");
        assert!(!is_missed_elsewhere("Ctrl+Alt+P"));
    }

    #[test]
    fn received_files_stay_out_of_plops_own_folders() {
        let own = [PathBuf::from(r"C:\Users\Me\AppData\Local\Plop")];
        let problem = |path: &str| folder_problem(Path::new(path), &own).is_some();
        assert!(problem(r"C:\Users\Me\AppData\Local\Plop"));
        assert!(problem(r"c:\users\me\appdata\local\plop\files"));
        assert!(!problem(r"C:\Users\Me\AppData\Local\Plop files"));
        assert!(!problem(r"D:\Plop"));
    }
}
