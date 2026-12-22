//! Makes the icon files in `assets/app` from the drawings in `assets/icon`:
//! cargo run -p plop-app --example icons

#[path = "../src/palette.rs"]
#[allow(dead_code)]
mod palette;

use std::fs;
use std::path::Path;

use palette::LIGHT;
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{Options, Tree};

const TRAY: [u32; 6] = [16, 20, 24, 32, 40, 48];
const APP: [u32; 10] = [16, 20, 24, 28, 32, 40, 48, 64, 128, 256];

/// While Plop is offline: a bar across the splash.
const OFFLINE: &str = r#"<path d="M58 58L226 226" stroke="{ink}" stroke-width="72" stroke-linecap="round"/><path d="M58 58L226 226" stroke="{paper}" stroke-width="32" stroke-linecap="round"/>"#;
/// When Plop needs the person: an exclamation mark in a circle.
const ATTENTION: &str = r#"<circle cx="190" cy="190" r="94" fill="{ink}"/><circle cx="190" cy="190" r="80" fill="{paper}"/><path d="M190 142V194" stroke="{mark}" stroke-width="30" stroke-linecap="round"/><circle cx="190" cy="235" r="17" fill="{mark}"/>"#;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/app");
    fs::create_dir_all(&app)?;

    // For notifications, which show it small.
    fs::write(app.join("plop.png"), draw(drawing(128), 128)?)?;
    fs::write(app.join("plop.ico"), ico(&APP, "")?)?;
    fs::write(app.join("offline.ico"), ico(&TRAY, OFFLINE)?)?;
    fs::write(app.join("attention.ico"), ico(&TRAY, ATTENTION)?)?;
    println!("✓ The icons are in {}.", app.display());
    Ok(())
}

/// The drawing made for a size in pixels.
fn drawing(size: u32) -> &'static str {
    if size <= 24 {
        include_str!("../assets/icon/plop-small.svg")
    } else {
        include_str!("../assets/icon/plop.svg")
    }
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

/// An .ico file is a small table followed by one PNG per size. `mark` is drawn over each.
fn ico(sizes: &[u32], mark: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut mark = mark.to_owned();
    for (name, value) in [
        ("{ink}", LIGHT.primary),
        ("{paper}", LIGHT.surface),
        ("{mark}", LIGHT.error),
    ] {
        mark = mark.replace(name, &format!("#{value:06X}"));
    }
    let pictures = sizes
        .iter()
        .map(|size| {
            let svg = drawing(*size).replace("</svg>", &format!("{mark}</svg>"));
            draw(&svg, *size)
        })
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
