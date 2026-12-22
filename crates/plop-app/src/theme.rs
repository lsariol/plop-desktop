//! Gives Plop's colors to its windows and to the toolkit's own controls.

use gpui::{App, Global, Hsla, px, rgb};
use gpui_component::{Theme, ThemeMode};

use crate::palette::{PALETTE, Palette};

struct Current(Palette);
impl Global for Current {}

pub trait Colors {
    fn colors(&self) -> Palette;
}

impl Colors for App {
    fn colors(&self) -> Palette {
        self.global::<Current>().0
    }
}

pub fn color(value: u32) -> Hsla {
    rgb(value).into()
}

pub fn faint(value: u32, alpha: f32) -> Hsla {
    color(value).opacity(alpha)
}

/// Plop is dark whatever Windows is set to, except that a contrast theme always counts.
fn palette() -> Palette {
    let Some(theme) = plop_os::window::contrast_theme() else {
        return PALETTE;
    };
    Palette {
        ground: theme.window,
        on_ground: theme.text,
        drop: theme.highlight,
        ink: theme.on_highlight,
        bg: theme.window,
        card: theme.window,
        field: theme.window,
        border: theme.text,
        text: theme.text,
        soft: theme.text,
        link: theme.link,
        ok: theme.text,
        bad: theme.text,
    }
}

/// Reads Windows' contrast setting again, and answers whether the colors changed.
pub fn refresh(cx: &mut App) -> bool {
    let palette = palette();
    if cx.try_global::<Current>().is_some_and(|c| c.0 == palette) {
        return false;
    }
    cx.set_global(Current(palette));
    apply(palette, cx);
    true
}

fn apply(p: Palette, cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.radius = px(10.);
        theme.radius_lg = px(16.);
        theme.shadow = false;
        let c = &mut theme.colors;
        c.background = color(p.bg);
        c.foreground = color(p.text);
        c.border = color(p.border);
        c.input = color(p.edge());
        c.ring = color(p.link);
        c.caret = color(p.link);
        c.selection = faint(p.link, 0.3);
        c.link = color(p.link);
        c.link_hover = color(p.text);
        c.link_active = color(p.text);
        c.muted = color(p.border);
        c.muted_foreground = color(p.soft);
        c.accent = faint(p.link, 0.14);
        c.accent_foreground = color(p.text);
        c.primary = color(p.drop);
        c.primary_hover = color(p.drop_hover());
        c.primary_active = color(p.drop_hover());
        c.primary_foreground = color(p.ink);
        c.button_primary = color(p.drop);
        c.button_primary_hover = color(p.drop_hover());
        c.button_primary_active = color(p.drop_hover());
        c.button_primary_foreground = color(p.ink);
        c.button = color(p.card);
        c.button_hover = faint(p.link, 0.14);
        c.button_active = faint(p.link, 0.22);
        c.button_foreground = color(p.link);
        c.danger = color(p.bad);
        c.danger_foreground = color(p.bg);
        c.popover = color(p.card);
        c.popover_foreground = color(p.text);
        c.switch = color(p.edge());
        c.switch_thumb = color(p.bg);
        c.scrollbar = gpui::transparent_black();
        c.scrollbar_thumb = faint(p.edge(), 0.6);
        c.scrollbar_thumb_hover = color(p.edge());
        c.overlay = faint(0x000000, 0.6);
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
    fn text_can_be_read_everywhere() {
        let p = PALETTE;
        for text in [p.text, p.soft, p.link, p.ok, p.bad] {
            for on in [p.bg, p.card, p.field] {
                assert!(contrast(text, on) >= 4.5, "{text:06X} on {on:06X}");
            }
        }
        for (text, on) in [
            (p.on_ground, p.ground),
            (p.soft, p.ground),
            (p.ink, p.drop),
            (p.ink, p.drop_hover()),
        ] {
            assert!(contrast(text, on) >= 4.5, "{text:06X} on {on:06X}");
        }
        for on in [p.bg, p.card, p.field, p.ground] {
            assert!(
                contrast(p.edge(), on) >= 3.0,
                "{:06X} on {on:06X}",
                p.edge()
            );
        }
    }
}
