//! What GPUI has no call for on a window. Windows are given as the number of their handle.

use std::mem::size_of;

use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    GetSysColor, SYS_COLOR_INDEX,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, SPI_GETHIGHCONTRAST, SW_RESTORE, SW_SHOWNOACTIVATE,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetForegroundWindow, ShowWindow, SystemParametersInfoW,
};

fn handle(window: isize) -> HWND {
    HWND(std::ptr::without_provenance_mut(window.cast_unsigned()))
}

/// Shows a window in front of the others and gives it the keyboard, if Windows allows it.
/// Call it outside GPUI's own updates: Windows draws the window at once.
pub fn bring_to_front(window: isize) {
    let window = handle(window);
    // SAFETY: these calls check the handle themselves.
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        let _ = SetForegroundWindow(window);
    }
}

/// Shows a window without taking the keyboard from another program.
pub fn show_quietly(window: isize) {
    // SAFETY: the call checks the handle itself.
    let _ = unsafe { ShowWindow(handle(window), SW_SHOWNOACTIVATE) };
}

/// Gives a window a dark title bar in a color of its own (0xRRGGBB). Windows 10 shows its own dark.
pub fn darken_title_bar(window: isize, color: u32) {
    let dark: i32 = 1;
    let color = swapped(color);
    // SAFETY: both values have the type and size their attribute asks for. What Windows doesn't
    // know, it refuses.
    unsafe {
        let _ = DwmSetWindowAttribute(
            handle(window),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            handle(window),
            DWMWA_CAPTION_COLOR,
            (&raw const color).cast(),
            size_of::<COLORREF>() as u32,
        );
    }
}

/// The colors (0xRRGGBB) of the contrast theme a person chose in Windows.
#[derive(Clone, Copy, Debug)]
pub struct ContrastTheme {
    pub window: u32,
    pub text: u32,
    pub link: u32,
    pub highlight: u32,
    pub on_highlight: u32,
}

pub fn contrast_theme() -> Option<ContrastTheme> {
    let size = size_of::<HIGHCONTRASTW>() as u32;
    let mut setting = HIGHCONTRASTW {
        cbSize: size,
        ..Default::default()
    };
    // SAFETY: Windows fills in the structure, whose size it's given.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            size,
            Some((&raw mut setting).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if asked.is_err() || !setting.dwFlags.contains(HCF_HIGHCONTRASTON) {
        return None;
    }
    // SAFETY: the call takes any number.
    let system = |index: SYS_COLOR_INDEX| swapped(unsafe { GetSysColor(index) }).0;
    Some(ContrastTheme {
        window: system(COLOR_WINDOW),
        text: system(COLOR_WINDOWTEXT),
        link: system(COLOR_HOTLIGHT),
        highlight: system(COLOR_HIGHLIGHT),
        on_highlight: system(COLOR_HIGHLIGHTTEXT),
    })
}

/// Windows writes colors as 0xBBGGRR.
fn swapped(color: u32) -> COLORREF {
    COLORREF((color & 0xff) << 16 | (color & 0xff00) | (color >> 16) & 0xff)
}
