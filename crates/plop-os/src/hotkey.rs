//! One shortcut that works from anywhere in Windows.

use std::sync::Arc;

use global_hotkey::hotkey::HotKey;
use global_hotkey::{Error, GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

/// Why Windows didn't give Plop a shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Another program has it.
    Taken,
    Other(String),
}

/// Lives on the thread that made it, which must handle window messages. Dropping it gives the
/// shortcut back.
pub struct Hotkey {
    manager: GlobalHotKeyManager,
    current: Option<HotKey>,
}

impl Hotkey {
    /// `on` is called each time the shortcut is pressed, not again while it's held down.
    pub fn new(on: impl Fn() + Send + Sync + 'static) -> Result<Self, Refused> {
        let manager = GlobalHotKeyManager::new().map_err(refused)?;
        let on = Arc::new(on);
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed {
                on();
            }
        }));
        Ok(Self {
            manager,
            current: None,
        })
    }

    /// Asks Windows for a shortcut, such as `Ctrl+Alt+P`, instead of the one before.
    pub fn take(&mut self, shortcut: &str) -> Result<(), Refused> {
        let wanted = parse(shortcut).ok_or_else(|| Refused::Other(shortcut.to_owned()))?;
        if self.current == Some(wanted) {
            return Ok(());
        }
        self.give_back();
        self.manager.register(wanted).map_err(refused)?;
        self.current = Some(wanted);
        Ok(())
    }

    pub fn give_back(&mut self) {
        if let Some(current) = self.current.take()
            && let Err(e) = self.manager.unregister(current)
        {
            tracing::warn!(err = %e, "a shortcut couldn't be given back");
        }
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        self.give_back();
    }
}

fn refused(error: Error) -> Refused {
    match error {
        Error::AlreadyRegistered(_) => Refused::Taken,
        error => Refused::Other(error.to_string()),
    }
}

fn parse(shortcut: &str) -> Option<HotKey> {
    shortcut.parse().ok()
}

/// Whether a shortcut is written in a way `Hotkey::take` understands.
pub fn is_shortcut(shortcut: &str) -> bool {
    parse(shortcut).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_are_read_as_they_are_shown() {
        for shortcut in ["Ctrl+Alt+P", "Ctrl+Shift+7", "Alt+F9", "Ctrl+Alt+Shift+Z"] {
            assert!(is_shortcut(shortcut), "{shortcut}");
        }
        for not in ["", "Ctrl+", "Ctrl+Alt", "Ctrl+Alt+PQ"] {
            assert!(!is_shortcut(not), "{not}");
        }
    }
}
