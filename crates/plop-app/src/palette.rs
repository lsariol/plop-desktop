//! Every color Plop uses, its icon's included. To change the palette, change the values here and
//! make the icons again: cargo run -p plop-app --example icons

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Calm surroundings: the side panel.
    pub ground: u32,
    pub on_ground: u32,
    /// Only for the main action and for something on its way.
    pub drop: u32,
    /// Text on the drop.
    pub ink: u32,
    pub bg: u32,
    pub card: u32,
    pub field: u32,
    pub border: u32,
    pub text: u32,
    pub soft: u32,
    pub link: u32,
    pub ok: u32,
    pub bad: u32,
}

/// Moonlit penny: a copper penny, dropped into moonlit water.
pub const PALETTE: Palette = Palette {
    ground: 0x202835,
    on_ground: 0xF3F1ED,
    drop: 0xF2A477,
    ink: 0x2E1204,
    bg: 0x0E1218,
    card: 0x1D2430,
    field: 0x161B24,
    border: 0x3C495C,
    text: 0xF3F1ED,
    soft: 0xAEB8C6,
    link: 0xA9C8F2,
    ok: 0xA2DDB0,
    // Pink, so it can't be mistaken for the drop.
    bad: 0xFF9DB4,
};

pub const ICON: u32 = 0x11161F;
pub const RING: u32 = 0x50688A;

impl Palette {
    /// The outline of buttons and text boxes, which has to be seen.
    pub fn edge(&self) -> u32 {
        mix(self.border, self.soft)
    }

    pub fn drop_hover(&self) -> u32 {
        mix(self.drop, mix(self.drop, 0xFFFFFF))
    }
}

/// The color halfway between two.
fn mix(a: u32, b: u32) -> u32 {
    let half = |shift: u32| (((a >> shift) & 0xff) + ((b >> shift) & 0xff)) / 2;
    half(16) << 16 | half(8) << 8 | half(0)
}

/// The icon in Plop's colors, in the drawing made for a size in pixels.
pub fn icon(size: u32) -> String {
    let wanted = match size {
        ..28 => "tiny",
        28..=64 => "medium",
        _ => "big",
    };
    let mut svg = include_str!("../assets/plop.svg").to_owned();
    for drawing in ["big", "medium", "tiny"] {
        if drawing != wanted {
            let group = format!(r#"<g id="{drawing}">"#);
            svg = svg.replace(&group, r#"<g display="none">"#);
        }
    }
    for (name, value) in [("icon", ICON), ("ring", RING), ("drop", PALETTE.drop)] {
        svg = svg.replace(&format!("{{{name}}}"), &format!("#{value:06X}"));
    }
    svg
}
