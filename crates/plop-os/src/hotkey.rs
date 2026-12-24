//! One shortcut that works from anywhere in Windows.

use std::sync::Arc;

use global_hotkey::hotkey::{HotKey, Modifiers};
use global_hotkey::{Error, GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayoutList, HKL, MAPVK_VK_TO_VSC, MapVirtualKeyExW, ToUnicodeEx, VK_CONTROL,
    VK_LCONTROL, VK_MENU, VK_RMENU, VK_SHIFT,
};

/// Why Windows didn't give Plop a shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Another program has it.
    Taken,
    /// It types a character on one of this PC's keyboards.
    Types,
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
        if types_a_character(shortcut) {
            self.give_back();
            return Err(Refused::Types);
        }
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

/// Whether a shortcut is how people type a character on one of this PC's keyboards: Ctrl+Alt is
/// the same as AltGr, so taking Ctrl+Alt+Q would take the @ from German ones.
pub fn types_a_character(shortcut: &str) -> bool {
    let layouts = layouts();
    is_typed(shortcut, |key, shift| {
        layouts
            .iter()
            .any(|layout| types(*layout, key, true, shift))
    })
}

/// `with_alt_gr` says whether AltGr and a key, perhaps with Shift, type something.
fn is_typed(shortcut: &str, with_alt_gr: impl Fn(u8, bool) -> bool) -> bool {
    let Some(wanted) = parse(shortcut) else {
        return false;
    };
    // Letters and digits are their own key numbers. The other keys Plop takes type nothing.
    let key = match shortcut.rsplit('+').next().map(str::as_bytes) {
        Some([key]) => key.to_ascii_uppercase(),
        _ => return false,
    };
    wanted.mods.contains(Modifiers::CONTROL | Modifiers::ALT)
        && with_alt_gr(key, wanted.mods.contains(Modifiers::SHIFT))
}

/// The keyboard layouts the person can switch between.
fn layouts() -> Vec<HKL> {
    // SAFETY: without a list, Windows only answers how many there are.
    let count = unsafe { GetKeyboardLayoutList(None) };
    let mut layouts = vec![HKL::default(); usize::try_from(count).unwrap_or_default()];
    // SAFETY: Windows fills at most as many as the list is long.
    let count = unsafe { GetKeyboardLayoutList(Some(&mut layouts)) };
    layouts.truncate(usize::try_from(count).unwrap_or_default());
    layouts
}

fn types(layout: HKL, key: u8, alt_gr: bool, shift: bool) -> bool {
    /// Leaves an accent the person has just typed where it is.
    const CHANGES_NOTHING: u32 = 4;
    let mut held = [0; 256];
    let mut hold = |key: u16| held[usize::from(key)] = 0x80;
    hold(u16::from(key));
    if alt_gr {
        for part in [VK_CONTROL, VK_LCONTROL, VK_MENU, VK_RMENU] {
            hold(part.0);
        }
    }
    if shift {
        hold(VK_SHIFT.0);
    }
    let mut typed = [0; 8];
    // SAFETY: it only looks a number up.
    let place = unsafe { MapVirtualKeyExW(key.into(), MAPVK_VK_TO_VSC, Some(layout)) };
    // SAFETY: both arrays live through the call, which knows their lengths.
    let count = unsafe {
        ToUnicodeEx(
            key.into(),
            place,
            &held,
            &mut typed,
            CHANGES_NOTHING,
            Some(layout),
        )
    };
    match usize::try_from(count) {
        // Ctrl with a letter alone gives a control character, which nobody types that way.
        Ok(count) => typed[..count.min(typed.len())].iter().any(|c| *c >= 0x20),
        // An accent that waits for its letter.
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_that_types_something_is_recognized() {
        // As on a German keyboard.
        let german = |key: u8, shift: bool| !shift && b"QEM237890".contains(&key);
        for typed in ["Ctrl+Alt+Q", "Ctrl+Alt+e", "Ctrl+Alt+7"] {
            assert!(is_typed(typed, german), "{typed}");
        }
        for free in [
            "Ctrl+Alt+P",
            "Ctrl+Alt+Shift+Q",
            "Ctrl+Shift+Q",
            "Alt+Shift+E",
            "Ctrl+Alt+F7",
            "Ctrl+Alt+F24",
            "F5",
        ] {
            assert!(!is_typed(free, german), "{free}");
        }
    }

    #[test]
    fn windows_says_what_a_key_types() {
        let layouts = layouts();
        assert!(!layouts.is_empty());
        for layout in layouts {
            // Whatever the language, some digit types something without AltGr.
            assert!((b'0'..=b'9').any(|key| types(layout, key, false, false)));
            let english = layout.0 as usize == 0x0409_0409;
            if english {
                assert!((b'A'..=b'Z').all(|key| !types(layout, key, true, false)));
            }
        }
    }

    #[test]
    fn shortcuts_are_read_as_they_are_shown() {
        for shortcut in ["Ctrl+Alt+P", "Ctrl+Shift+7", "Alt+F9", "Ctrl+Alt+Shift+Z"] {
            assert!(is_shortcut(shortcut), "{shortcut}");
        }
        let keys: Vec<_> = (1..=24).map(|n| parse(&format!("F{n}"))).collect();
        assert!(keys.iter().all(Option::is_some));
        assert!((1..24).all(|n| keys[n - 1] != keys[n]));
        for not in ["", "Ctrl+", "Ctrl+Alt", "Ctrl+Alt+PQ"] {
            assert!(!is_shortcut(not), "{not}");
        }
    }
}
