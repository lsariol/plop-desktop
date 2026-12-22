//! Makes every icon file from `assets/plop.svg` and the palette:
//! cargo run -p plop-app --example icons

#[path = "../src/palette.rs"]
#[allow(dead_code)]
mod palette;

use std::fs;
use std::path::Path;

use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{Options, Tree};

const TRAY: [u32; 6] = [16, 20, 24, 32, 40, 48];
const APP: [u32; 10] = [16, 20, 24, 28, 32, 40, 48, 64, 128, 256];

/// Drawn over the gray icon while Plop is offline: a bar across.
const OFFLINE: &str = r##"<path d="M96 96L416 416" stroke="#0B0E14" stroke-width="116" stroke-linecap="round"/><path d="M96 96L416 416" stroke="#FFFFFF" stroke-width="56" stroke-linecap="round"/>"##;
/// Drawn over the icon when Plop needs the person: an exclamation mark.
const ATTENTION: &str = r##"<circle cx="352" cy="352" r="160" fill="#0B0E14"/><circle cx="352" cy="352" r="136" fill="#FFFFFF"/><path d="M352 270V362" stroke="#A8123A" stroke-width="50" stroke-linecap="round"/><circle cx="352" cy="430" r="29" fill="#A8123A"/>"##;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let app = assets.join("app");
    fs::create_dir_all(&app)?;

    // For notifications, which show it small.
    fs::write(app.join("plop.png"), draw(&palette::icon(48), 128)?)?;
    fs::write(app.join("plop.ico"), ico(&APP, str::to_owned)?)?;
    let offline = |svg: &str| overlay(&gray(svg), OFFLINE);
    fs::write(app.join("offline.ico"), ico(&TRAY, offline)?)?;
    let attention = |svg: &str| overlay(svg, ATTENTION);
    fs::write(app.join("attention.ico"), ico(&TRAY, attention)?)?;
    println!("✓ The icons are in {}.", app.display());
    Ok(())
}

fn overlay(svg: &str, drawing: &str) -> String {
    svg.replace("</svg>", &format!("{drawing}</svg>"))
}

fn gray(svg: &str) -> String {
    let hex = |color: u32| format!("#{color:06X}");
    svg.replace(&hex(palette::RING), "#646C78")
        .replace(&hex(palette::PALETTE.drop), "#C3C8CF")
}

fn draw(svg: &str, size: u32) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let tree = Tree::from_str(svg, &Options::default())?;
    let mut picture = Pixmap::new(size, size).ok_or("the size is zero")?;
    let scale = size as f32 / tree.size().width();
    resvg::render(
        &tree,
        Transform::from_scale(scale, scale),
        &mut picture.as_mut(),
    );
    Ok(picture.encode_png()?)
}

/// An .ico file is a small table followed by one PNG per size.
fn ico(
    sizes: &[u32],
    finish: impl Fn(&str) -> String,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let pictures = sizes
        .iter()
        .map(|size| draw(&finish(&palette::icon(*size)), *size))
        .collect::<Result<Vec<_>, _>>()?;
    let mut file = Vec::new();
    for number in [0, 1, u16::try_from(sizes.len())?] {
        file.extend(number.to_le_bytes());
    }
    let mut offset = 6 + 16 * u32::try_from(sizes.len())?;
    for (size, picture) in sizes.iter().zip(&pictures) {
        // 256 is written as 0.
        let side = u8::try_from(*size).unwrap_or(0);
        file.extend([side, side, 0, 0]);
        file.extend(1u16.to_le_bytes());
        file.extend(32u16.to_le_bytes());
        let length = u32::try_from(picture.len())?;
        file.extend(length.to_le_bytes());
        file.extend(offset.to_le_bytes());
        offset += length;
    }
    file.extend(pictures.concat());
    Ok(file)
}
