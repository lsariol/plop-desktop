//! What the icon beside the clock shows, and its menu.

use plop_os::tray::{Entry, Look};

use crate::present::Standing;
use crate::updates::Update;

// The numbers build.rs gives the icons.
const CONNECTED: u16 = 1;
const OFFLINE: u16 = 2;
const ATTENTION: u16 = 3;

pub const OPEN: &str = "open";
pub const QUICK_SEND: &str = "quick-send";
pub const RECEIVED_FILES: &str = "received-files";
pub const SETTINGS: &str = "settings";
pub const INSTALL: &str = "install";
pub const QUIT: &str = "quit";

pub fn look(standing: &Standing, update: &Update) -> Look {
    let (icon, words) = match standing {
        Standing::Connected => (CONNECTED, "connected"),
        Standing::Offline => (OFFLINE, "offline"),
        Standing::GettingReady => (OFFLINE, "getting ready"),
        Standing::Attention(words) => (ATTENTION, words.as_str()),
    };
    let mut menu = vec![
        Entry::Command(OPEN, "Open Plop".into()),
        Entry::Command(QUICK_SEND, "Quick Send".into()),
        Entry::Command(RECEIVED_FILES, "Open received files".into()),
        Entry::Command(SETTINGS, "Settings".into()),
        Entry::Line,
    ];
    if let Update::Ready(ready) = update {
        menu.push(Entry::Command(
            INSTALL,
            format!("Install version {} now", ready.version),
        ));
    }
    menu.push(Entry::Command(QUIT, "Quit Plop".into()));
    Look {
        icon,
        tooltip: format!("Plop: {words}"),
        menu,
    }
}
