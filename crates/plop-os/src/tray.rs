//! The icon beside the clock, and its menu.

use std::sync::Arc;

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};

/// What the icon shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    /// The number of an icon in the program's resources.
    pub icon: u16,
    pub tooltip: String,
    pub menu: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// What the program is told when it's chosen, and its label.
    Command(&'static str, String),
    Line,
}

/// Lives on the thread that made it, which must handle window messages.
pub struct Tray {
    icon: TrayIcon,
    look: Look,
}

impl Tray {
    /// Shows the icon. `on` gets the chosen command, or `click` when the icon itself was clicked.
    pub fn new(
        look: Look,
        click: &'static str,
        on: impl Fn(&str) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let on = Arc::new(on);
        MenuEvent::set_event_handler(Some({
            let on = on.clone();
            Arc::new(move |event: MenuEvent| on(&event.id().0))
        }));
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                on(click);
            }
        }));
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu(&look.menu)?))
            .with_menu_on_left_click(false)
            .with_tooltip(&look.tooltip)
            .with_icon(load(look.icon)?)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { icon, look })
    }

    /// Changes only what's different, so an open menu stays open when it can.
    pub fn show(&mut self, look: Look) -> Result<(), String> {
        if look.icon != self.look.icon {
            let icon = load(look.icon)?;
            self.icon.set_icon(Some(icon)).map_err(|e| e.to_string())?;
        }
        if look.tooltip != self.look.tooltip {
            self.icon
                .set_tooltip(Some(&look.tooltip))
                .map_err(|e| e.to_string())?;
        }
        if look.menu != self.look.menu {
            self.icon.set_menu(Some(Box::new(menu(&look.menu)?)));
        }
        self.look = look;
        Ok(())
    }
}

fn load(number: u16) -> Result<Icon, String> {
    // SAFETY: the call has no conditions.
    let side = unsafe { GetSystemMetrics(SM_CXSMICON) };
    let side = u32::try_from(side).unwrap_or(16);
    Icon::from_resource(number, Some((side, side))).map_err(|e| e.to_string())
}

fn menu(entries: &[Entry]) -> Result<Menu, String> {
    let menu = Menu::new();
    for entry in entries {
        match entry {
            Entry::Command(id, label) => menu.append(&MenuItem::with_id(*id, label, true, None)),
            Entry::Line => menu.append(&PredefinedMenuItem::separator()),
        }
        .map_err(|e| e.to_string())?;
    }
    Ok(menu)
}
