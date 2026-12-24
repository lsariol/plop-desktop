//! Gives Plop's colors and font to its windows and to the toolkit's own controls.

use std::borrow::Cow;

use gpui::{App, Global, Hsla, Rems, WindowAppearance, px, rems, rgb};
use gpui_component::{Theme, ThemeMode};
use plop_os::window::ContrastTheme;

use crate::palette::{DARK, LIGHT, Palette};

const FONT: &str = "Figtree";
/// Windows' own, if Plop's can't be used. It also shows the letters that Plop's doesn't have.
const PLAIN_FONT: &str = "Segoe UI";

/// The colors, and how much larger than usual the text is.
#[derive(PartialEq)]
struct Current(Palette, f32);
impl Global for Current {}

struct Font(&'static str);
impl Global for Font {}

/// Colors and a text size that a test asks for, whatever Windows is set to.
#[cfg(test)]
pub struct Forced(pub Palette, pub f32);
#[cfg(test)]
impl Global for Forced {}

pub trait Colors {
    fn colors(&self) -> Palette;
    /// How much larger than usual the text is, 1 for Windows' usual size.
    fn text_scale(&self) -> f32;
}

impl Colors for App {
    fn colors(&self) -> Palette {
        self.global::<Current>().0
    }

    fn text_scale(&self) -> f32 {
        self.global::<Current>().1
    }
}

pub fn color(value: u32) -> Hsla {
    rgb(value).into()
}

/// A length that grows with the text, for 16 pixels at Windows' usual text size.
pub fn em(pixels: f32) -> Rems {
    rems(pixels / 16.)
}

pub fn faint(value: u32, alpha: f32) -> Hsla {
    color(value).opacity(alpha)
}

pub fn load_font(cx: &mut App) {
    let file = include_bytes!("../assets/font/Figtree.ttf");
    let font = match cx.text_system().add_fonts(vec![Cow::Borrowed(file)]) {
        Ok(()) => FONT,
        Err(e) => {
            tracing::warn!(err = %e, "Plop's font can't be used");
            PLAIN_FONT
        }
    };
    cx.set_global(Font(font));
}

/// What Windows is set to: its app theme and how large the text is.
fn in_windows(cx: &App) -> Current {
    #[cfg(test)]
    return match cx.try_global::<Forced>() {
        Some(forced) => Current(forced.0, forced.1),
        None => Current(palette(cx), 1.),
    };
    #[cfg(not(test))]
    Current(palette(cx), plop_os::window::text_scale())
}

/// Windows' app theme, except that a contrast theme always counts.
fn palette(cx: &App) -> Palette {
    if let Some(theme) = plop_os::window::contrast_theme() {
        return in_contrast(theme);
    }
    match cx.window_appearance() {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => DARK,
        WindowAppearance::Light | WindowAppearance::VibrantLight => LIGHT,
    }
}

pub fn in_contrast(theme: ContrastTheme) -> Palette {
    let [_, red, green, blue] = theme.window.to_be_bytes().map(u32::from);
    Palette {
        is_dark: red + green + blue < 3 * 128,
        background: theme.window,
        surface: theme.window,
        border: theme.text,
        selected: theme.highlight,
        on_selected: theme.on_highlight,
        // `text` can't be read on a contrast theme's highlight.
        pressed: theme.window,
        track: theme.window,
        text: theme.text,
        muted: theme.text,
        primary: theme.highlight,
        primary_hover: theme.highlight,
        on_primary: theme.on_highlight,
        accent: theme.link,
        success: theme.text,
        warning: theme.text,
        error: theme.text,
        // Contrast themes have no more colors, and a tag's name is what counts.
        tags: [theme.text; 8],
    }
}

/// Reads Windows' theme and text size again, and answers whether either changed.
pub fn refresh(cx: &mut App) -> bool {
    let current = in_windows(cx);
    if cx.try_global::<Current>() == Some(&current) {
        return false;
    }
    let Current(palette, scale) = current;
    cx.set_global(current);
    apply(palette, scale, cx);
    true
}

fn apply(p: Palette, scale: f32, cx: &mut App) {
    let mode = if p.is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    let font = cx.try_global::<Font>().map_or(PLAIN_FONT, |font| font.0);
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| {
        theme.font_family = font.into();
        theme.font_size = px(16. * scale);
        theme.radius = px(12.);
        theme.radius_lg = px(16.);
        theme.shadow = false;
        // The controls have a ring of Plop's own; see `widgets::ringed`.
        theme.focus_ring = false;
        let c = &mut theme.colors;
        c.background = color(p.background);
        c.foreground = color(p.text);
        c.border = color(p.border);
        c.input = color(p.muted);
        c.ring = color(p.accent);
        c.caret = color(p.text);
        c.selection = faint(p.accent, 0.3);
        c.link = color(p.text);
        c.link_hover = color(p.text);
        c.link_active = color(p.text);
        c.muted = color(p.border);
        c.muted_foreground = color(p.muted);
        c.accent = color(p.selected);
        c.accent_foreground = color(p.on_selected);
        c.primary = color(p.primary);
        c.primary_hover = color(p.primary_hover);
        c.primary_active = color(p.primary_hover);
        c.primary_foreground = color(p.on_primary);
        c.button_primary = color(p.primary);
        c.button_primary_hover = color(p.primary_hover);
        c.button_primary_active = color(p.primary_hover);
        c.button_primary_foreground = color(p.on_primary);
        c.button = color(p.surface);
        c.button_hover = color(p.pressed);
        c.button_active = color(p.pressed);
        c.button_foreground = color(p.text);
        c.danger = color(p.error);
        c.danger_foreground = color(p.background);
        c.popover = color(p.surface);
        c.popover_foreground = color(p.text);
        c.switch = color(p.muted);
        c.switch_thumb = color(p.surface);
        c.scrollbar = gpui::transparent_black();
        c.scrollbar_thumb = faint(p.muted, 0.6);
        c.scrollbar_thumb_hover = color(p.muted);
        c.overlay = faint(0x000000, 0.5);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(value: u32) -> f64 {
        let channel = |shift: u32| {
            let v = f64::from((value >> shift) & 0xff) / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn everything_can_be_seen_in_both_themes() {
        for p in [LIGHT, DARK] {
            for on in [p.background, p.surface] {
                for text in [p.text, p.muted, p.success, p.warning, p.error] {
                    assert!(contrast(text, on) >= 4.5, "{text:06X} on {on:06X}");
                }
                for shape in [p.accent, p.muted, p.primary].into_iter().chain(p.tags) {
                    assert!(contrast(shape, on) >= 3.0, "{shape:06X} on {on:06X}");
                }
            }
            for (text, on) in [
                (p.text, p.pressed),
                (p.on_selected, p.selected),
                (p.on_primary, p.primary),
                (p.on_primary, p.primary_hover),
                (p.accent, p.surface),
                (p.primary, p.track),
            ] {
                assert!(contrast(text, on) >= 4.5, "{text:06X} on {on:06X}");
            }
        }
    }

    #[test]
    fn the_dot_of_a_tag_can_be_seen_wherever_it_is() {
        // The colors of Windows' own dark and light contrast themes.
        let contrasts = [
            [0x202020, 0xFFFFFF, 0x75E9FC, 0x8EE3F0, 0x263B50],
            [0xFFFAEF, 0x3D3D3D, 0x1C5E75, 0x903909, 0xFFF5E3],
        ];
        let contrasts = contrasts.map(|[window, text, link, highlight, on_highlight]| {
            in_contrast(ContrastTheme {
                window,
                text,
                link,
                highlight,
                on_highlight,
            })
        });
        let colors = crate::ui::TAG_COLORS.map(|(tint, _)| tint);
        for p in [LIGHT, DARK].into_iter().chain(contrasts) {
            for tint in colors {
                for (ground, is_selected) in [(p.surface, false), (p.selected, true)] {
                    let dot = p.tag(tint, is_selected);
                    assert!(contrast(dot, ground) >= 3.0, "{dot:06X} on {ground:06X}");
                }
            }
        }
    }

    #[test]
    fn a_contrast_theme_decides_which_logo_shows() {
        let theme = |window, text| ContrastTheme {
            window,
            text,
            link: text,
            highlight: text,
            on_highlight: window,
        };
        assert!(in_contrast(theme(0x000000, 0xFFFFFF)).is_dark);
        assert!(!in_contrast(theme(0xFFFAEF, 0x3D3D3D)).is_dark);
    }
}
