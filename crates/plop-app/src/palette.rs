//! Every color Plop uses, for Windows' light and dark app theme. The installer's are in
//! inlay.toml, and those of the license notices in scripts/licenses.hbs.

use plop_core::TagColor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub is_dark: bool,
    pub background: u32,
    /// Cards, the side panel, text boxes and the title bar.
    pub surface: u32,
    /// Lines and the outlines of cards and buttons.
    pub border: u32,
    pub selected: u32,
    pub on_selected: u32,
    /// A button under the mouse or with its list open. The words on it stay `text`.
    pub pressed: u32,
    /// Under a progress bar.
    pub track: u32,
    pub text: u32,
    /// Details, and the outlines of text boxes, which have to be seen.
    pub muted: u32,
    /// Only for the main action and for progress.
    pub primary: u32,
    pub primary_hover: u32,
    pub on_primary: u32,
    /// Focus, icons and switches. As small text only on the surface.
    pub accent: u32,
    pub success: u32,
    pub warning: u32,
    pub error: u32,
    /// Tags in the order of [`TagColor`]. They're the same on all of the person's devices.
    pub tags: [u32; 8],
}

impl Palette {
    /// The dot of a tag, also one without a color, on `selected` or anywhere else.
    pub fn tag(&self, color: Option<TagColor>, on_selected: bool) -> u32 {
        match color.map(|color| self.tags[color as usize]) {
            // A contrast theme's own text color can't be seen on its highlight.
            Some(tint) if on_selected && tint == self.text => self.on_selected,
            Some(tint) => tint,
            None if on_selected => self.on_selected,
            None => self.muted,
        }
    }
}

pub const LIGHT: Palette = Palette {
    is_dark: false,
    background: 0xF5F5F6,
    surface: 0xFFFFFF,
    border: 0xDEDFE3,
    selected: 0xDDF3FF,
    on_selected: 0x16171B,
    pressed: 0xDDF3FF,
    track: 0xDDF3FF,
    text: 0x16171B,
    muted: 0x5C5F69,
    primary: 0x16171B,
    primary_hover: 0x363841,
    on_primary: 0xFFFFFF,
    accent: 0x0077B8,
    success: 0x177245,
    warning: 0x8F5A00,
    error: 0xB3261E,
    tags: [
        0xC8322B, 0xC25A00, 0x8A6D00, 0x1E7B45, 0x0B7A7A, 0x1F6FD0, 0x7B45C4, 0xC2357F,
    ],
};

pub const DARK: Palette = Palette {
    is_dark: true,
    background: 0x0E0F12,
    surface: 0x1A1B20,
    border: 0x33353E,
    selected: 0x123B52,
    on_selected: 0xF6F6F8,
    pressed: 0x123B52,
    track: 0x123B52,
    text: 0xF6F6F8,
    muted: 0xA5A8B3,
    primary: 0xFFFFFF,
    primary_hover: 0xD9DBE2,
    on_primary: 0x16171B,
    accent: 0x4CC3FF,
    success: 0x5FD699,
    warning: 0xF5BE4F,
    error: 0xFF8F85,
    tags: [
        0xFF8A80, 0xFFA75A, 0xF2D04B, 0x63D98F, 0x4FD6D0, 0x7DB8FF, 0xC3A1FF, 0xFF9BCB,
    ],
};
