//! What GPUI has no call for on a window. Windows are given as the number of their handle.

use std::mem::size_of;

use windows::Win32::Foundation::{COLORREF, HWND, POINT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    GetSysColor, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, SYS_COLOR_INDEX,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, SPI_GETHIGHCONTRAST, SW_RESTORE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SetForegroundWindow, SetWindowPos, ShowWindow, SystemParametersInfoW,
};
use windows_registry::CURRENT_USER;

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

/// Keeps a window above those of other programs, or no longer.
pub fn keep_on_top(window: isize, on_top: bool) {
    let place = if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST };
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    // SAFETY: the call checks the handle itself.
    let _ = unsafe { SetWindowPos(handle(window), Some(place), 0, 0, 0, 0, flags) };
}

/// The number of the screen the mouse is on, or of the nearest one.
pub fn screen_with_mouse() -> Option<u64> {
    let mut mouse = POINT::default();
    // SAFETY: the pointer is valid for the call.
    unsafe { GetCursorPos(&raw mut mouse) }.ok()?;
    // SAFETY: the call takes any point.
    let screen = unsafe { MonitorFromPoint(mouse, MONITOR_DEFAULTTONEAREST) };
    (!screen.is_invalid()).then(|| screen.0.addr() as u64)
}

/// Gives a window a size in pixels, its frame included, without showing it or bringing it forward.
#[cfg(feature = "test-support")]
pub fn resize_quietly(window: isize, width: i32, height: i32) {
    use windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER;
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER;
    // SAFETY: the call checks the handle itself.
    let _ = unsafe { SetWindowPos(handle(window), None, 0, 0, width, height, flags) };
}

/// Colors a window's title bar (0xRRGGBB). None gives it Windows' own color again, which Windows 10
/// always shows.
pub fn color_title_bar(window: isize, color: Option<u32>) {
    let color = color.map_or(COLORREF(DWMWA_COLOR_DEFAULT), swapped);
    // SAFETY: the value has the type and size the attribute asks for. What Windows doesn't know,
    // it refuses.
    unsafe {
        let _ = DwmSetWindowAttribute(
            handle(window),
            DWMWA_CAPTION_COLOR,
            (&raw const color).cast(),
            size_of::<COLORREF>() as u32,
        );
    }
}

/// How much larger than usual a person made the text in Windows, from 1 to 2.25.
pub fn text_scale() -> f32 {
    let percent = CURRENT_USER
        .open(r"Software\Microsoft\Accessibility")
        .and_then(|key| key.get_u32("TextScaleFactor"));
    percent.map_or(1., |percent| percent.clamp(100, 225) as f32 / 100.)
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
