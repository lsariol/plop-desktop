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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub on_close: OnClose,
    pub notifications: bool,
    /// The first-run steps were finished.
    pub set_up: bool,
    /// The person was told that closing the window keeps Plop running.
    pub told_about_tray: bool,
    /// The server this PC was last signed in to.
    pub server: Option<String>,
    pub window: Option<Placement>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            on_close: OnClose::default(),
            notifications: true,
            set_up: false,
            told_about_tray: false,
            server: None,
            window: None,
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
        read
    }

    pub fn save(&self, folder: &Path) -> io::Result<()> {
        std::fs::create_dir_all(folder)?;
        let draft = folder.join("settings.json.new");
        std::fs::write(&draft, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(draft, folder.join(FILE))
    }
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
            ..Preferences::default()
        };
        changed.save(&folder).unwrap();
        assert_eq!(Preferences::load(&folder), changed);

        // From an older version, which knew fewer settings.
        std::fs::write(folder.join(FILE), r#"{"set_up": true}"#).unwrap();
        let old = Preferences::load(&folder);
        assert!(old.set_up && old.notifications);
        let tiny = r#"{"window": {"x":0,"y":0,"width":3,"height":3,"maximized":false}}"#;
        std::fs::write(folder.join(FILE), tiny).unwrap();
        assert_eq!(Preferences::load(&folder).window, None);
        std::fs::write(folder.join(FILE), "{").unwrap();
        assert_eq!(Preferences::load(&folder), Preferences::default());
        std::fs::remove_dir_all(folder).unwrap();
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
