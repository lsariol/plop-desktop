//! Made-up photos and a film for the demo, drawn by arithmetic. Nobody and no place is in them.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::{fs, io, thread};

use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};

type Color = [f32; 3];
/// What's at a place, from the top left. The height is 1; the width and a seed follow.
type Scene = fn(f32, f32, f32, f32) -> Color;

const PHOTOS: [(&str, Scene, u32, u32); 13] = [
    ("pancakes.jpg", pancakes, 1000, 750),
    ("sunset.jpg", sunset, 750, 1000),
    ("harbor.jpg", sunset, 1000, 750),
    ("ridge.jpg", mountains, 1000, 750),
    ("morning.jpg", mountains, 750, 1000),
    ("valley.jpg", mountains, 1200, 675),
    ("beach.jpg", beach, 1000, 750),
    ("umbrella.jpg", beach, 750, 1000),
    ("night.jpg", night, 1000, 750),
    ("city.jpg", night, 750, 1000),
    ("meadow.jpg", meadow, 1000, 750),
    ("flowers.jpg", meadow, 750, 1000),
    ("panorama.jpg", mountains, 1600, 500),
];

/// Files with nothing to show but the icon Windows has for them.
const PAPERS: [&str; 5] = [
    "recipe.pdf",
    "Slides final.pptx",
    "Notes.docx",
    "Numbers.xlsx",
    "Voice memo.m4a",
];

pub fn folder() -> PathBuf {
    std::env::temp_dir().join("plop-demo-pictures-1")
}

/// Draws what isn't there yet.
pub fn make() -> io::Result<()> {
    let folder = folder();
    fs::create_dir_all(&folder)?;
    for name in PAPERS {
        keep(&folder.join(name), || b"Nothing is in it.".to_vec())?;
    }
    thread::scope(|scope| {
        for (seed, (name, scene, width, height)) in PHOTOS.into_iter().enumerate() {
            let path = folder.join(name);
            scope.spawn(move || {
                keep(&path, || {
                    jpeg(&draw(scene, seed as f32, 0., width, height), 90)
                })
            });
        }
        scope.spawn(|| keep(&folder.join("film.avi"), film));
    });
    Ok(())
}

fn keep(path: &Path, content: impl FnOnce() -> Vec<u8>) -> io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    let draft = path.with_extension(format!("{}.new", std::process::id()));
    fs::write(&draft, content())?;
    fs::rename(draft, path)
}

fn draw(scene: Scene, seed: f32, moved: f32, width: u32, height: u32) -> RgbImage {
    let high = height as f32;
    RgbImage::from_fn(width, height, |x, y| {
        let (x, y) = (x as f32 / high, y as f32 / high);
        let color = scene(x + moved, y, width as f32 / high, seed);
        // A little grain, as a camera has.
        let grain = (hash(x * 911., y * 877.) - 0.5) * 0.025;
        Rgb(color.map(|c| ((c + grain).clamp(0., 1.) * 255.) as u8))
    })
}

fn jpeg(picture: &RgbImage, quality: u8) -> Vec<u8> {
    let mut file = Cursor::new(Vec::new());
    let encoder = JpegEncoder::new_with_quality(&mut file, quality);
    picture
        .write_with_encoder(encoder)
        .expect("a picture in memory");
    file.into_inner()
}

/// A short film of waves: an AVI whose frames are JPEGs, the simplest one Windows can show.
fn film() -> Vec<u8> {
    const FRAMES: u32 = 12;
    const RATE: u32 = 12;
    const SIZE: (u32, u32) = (640, 360);
    let chunk = |name: &[u8; 4], content: &[u8]| {
        let mut chunk = name.to_vec();
        chunk.extend((content.len() as u32).to_le_bytes());
        chunk.extend(content);
        // Each one starts at an even place.
        chunk.resize(chunk.len().next_multiple_of(2), 0);
        chunk
    };
    let numbers = |numbers: &[u32]| -> Vec<u8> {
        let bytes = numbers.iter().flat_map(|number| number.to_le_bytes());
        bytes.collect()
    };
    let (mut frames, mut index) = (b"movi".to_vec(), Vec::new());
    for number in 0..FRAMES {
        let frame = draw(beach, 6., number as f32 * 0.01, SIZE.0, SIZE.1);
        let frame = chunk(b"00dc", &jpeg(&frame, 85));
        index.extend(b"00dc");
        index.extend(numbers(&[
            0x10,
            frames.len() as u32,
            frame.len() as u32 - 8,
        ]));
        frames.extend(frame);
    }
    let largest = SIZE.0 * SIZE.1 * 3;
    let mut about = numbers(&[
        1_000_000 / RATE,
        0,
        0,
        0x10,
        FRAMES,
        0,
        1,
        largest,
        SIZE.0,
        SIZE.1,
    ]);
    about.resize(56, 0);
    let mut stream = b"vidsMJPG".to_vec();
    stream.extend(numbers(&[
        0,
        0,
        0,
        1,
        RATE,
        0,
        FRAMES,
        largest,
        u32::MAX,
        0,
    ]));
    stream.extend(numbers(&[0, SIZE.0 | SIZE.1 << 16]));
    let motion_jpeg = u32::from_le_bytes(*b"MJPG");
    let planes_and_bits = 1 | 24 << 16;
    let format = numbers(&[
        40,
        SIZE.0,
        SIZE.1,
        planes_and_bits,
        motion_jpeg,
        largest,
        0,
        0,
        0,
        0,
    ]);
    let mut streams = b"strl".to_vec();
    streams.extend(chunk(b"strh", &stream));
    streams.extend(chunk(b"strf", &format));
    let mut head = b"hdrl".to_vec();
    head.extend(chunk(b"avih", &about));
    head.extend(chunk(b"LIST", &streams));
    let mut file = b"AVI ".to_vec();
    file.extend(chunk(b"LIST", &head));
    file.extend(chunk(b"LIST", &frames));
    file.extend(chunk(b"idx1", &index));
    chunk(b"RIFF", &file)
}

// The scenes

fn hash(x: f32, y: f32) -> f32 {
    let mixed = (x * 127.1 + y * 311.7).sin() * 43_758.547;
    mixed - mixed.floor()
}

fn mix(a: Color, b: Color, part: f32) -> Color {
    let part = part.clamp(0., 1.);
    [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * part)
}

fn smooth(from: f32, to: f32, value: f32) -> f32 {
    let part = ((value - from) / (to - from)).clamp(0., 1.);
    part * part * (3. - 2. * part)
}

fn noise(x: f32, y: f32) -> f32 {
    let (left, top) = (x.floor(), y.floor());
    let (across, down) = (smooth(0., 1., x - left), smooth(0., 1., y - top));
    let row = |y| {
        let (a, b) = (hash(left, y), hash(left + 1., y));
        a + (b - a) * across
    };
    let (a, b) = (row(top), row(top + 1.));
    a + (b - a) * down
}

/// Clouds, ridges and wood: noise at several sizes, from 0 to 1.
fn rough(x: f32, y: f32) -> f32 {
    let (mut sum, mut strength, mut size) = (0., 0.5, 1.);
    for _ in 0..5 {
        sum += strength * noise(x * size, y * size);
        (strength, size) = (strength * 0.5, size * 2.03);
    }
    sum
}

fn sunset(x: f32, y: f32, width: f32, seed: f32) -> Color {
    const HORIZON: f32 = 0.62;
    let sun = (width * (0.35 + 0.1 * (seed % 4.)), 0.5);
    let sky = |y: f32| {
        let up = HORIZON - y;
        let low = mix([1.0, 0.78, 0.45], [0.95, 0.45, 0.33], smooth(0., 0.35, up));
        mix(low, [0.2, 0.2, 0.42], smooth(0.2, 0.62, up))
    };
    let away = (x - sun.0).hypot(y - sun.1);
    if y < HORIZON {
        let cloud = smooth(0.48, 0.75, rough(x * 2. + seed, y * 9.));
        let color = mix(sky(y), [1.0, 0.62, 0.5], cloud * 0.55);
        let color = mix(color, [1.0, 0.9, 0.62], (-away * 6.).exp() * 0.9);
        return mix(color, [1.0, 0.97, 0.85], smooth(0.062, 0.055, away));
    }
    let depth = (y - HORIZON) / (1. - HORIZON);
    let waves = rough(x * 5. / (0.15 + depth), depth.sqrt() * 42. + seed);
    let far = mix(sky(HORIZON - depth * 0.35), [0.1, 0.16, 0.3], 0.55);
    let sea = mix(far, [0.05, 0.1, 0.2], depth * 0.7);
    let glitter = (-((x - sun.0) / (0.05 + depth * 0.16)).powi(2)).exp();
    mix(sea, [1.0, 0.8, 0.5], glitter * smooth(0.42, 0.62, waves))
}

fn mountains(x: f32, y: f32, _: f32, seed: f32) -> Color {
    let is_dawn = seed as i32 % 2 == 0;
    let (high, low, near) = match is_dawn {
        true => ([0.45, 0.55, 0.78], [1.0, 0.8, 0.72], [0.12, 0.14, 0.27]),
        false => ([0.3, 0.56, 0.84], [0.86, 0.94, 0.98], [0.07, 0.22, 0.2]),
    };
    let sky = mix(high, low, smooth(0., 0.55, y));
    let cloud = smooth(0.5, 0.8, rough(x * 2.5 + seed, y * 7.));
    let mut color = mix(sky, [1., 1., 1.], cloud * 0.6);
    for ridge in 0..5 {
        let ridge = ridge as f32;
        let steep = 1.1 + ridge * 0.45;
        let bumps = rough(x * steep + seed * 7. + ridge * 13., 3.);
        let height = 0.3 + ridge * 0.14 + (0.5 - bumps) * 0.42;
        if y > height {
            let part = (ridge + 1.) / 5.;
            let rock = mix(low, near, part.powf(0.8));
            let light = rough(x * 9. + ridge, y * 9.) * 0.16 - 0.08;
            // Fog gathers at the foot of each ridge.
            let fog = smooth(0., 0.3, y - height) * (1. - part) * 0.8;
            color = mix(rock, low, fog).map(|c| c + light * part);
        }
    }
    color
}

fn beach(x: f32, y: f32, width: f32, seed: f32) -> Color {
    // Seen from above: the sea comes in from the left.
    let edge = width * 0.42 + (rough(y * 2.2 + seed, x * 0.4) - 0.5) * 0.34;
    let ripples = rough(x * 26., y * 26.);
    let sand = mix([0.93, 0.82, 0.63], [0.84, 0.7, 0.5], ripples);
    let wet = mix([0.68, 0.55, 0.4], sand, smooth(0., 0.16, x - edge));
    let deep = smooth(0., width * 0.45, edge - x);
    let sea = mix([0.42, 0.83, 0.8], [0.03, 0.4, 0.58], deep);
    let light = smooth(0.52, 0.6, rough(x * 11. + y * 3., y * 11.));
    let sea = mix(sea, [0.75, 0.97, 0.95], light * 0.35 * (1. - deep));
    let color = if x < edge { sea } else { wet };
    let foam = |at: f32, width: f32| smooth(width, 0., (x - at).abs()) * smooth(0.3, 0.55, ripples);
    let foam = foam(edge, 0.035) + foam(edge - 0.12, 0.018) * 0.7;
    let color = mix(color, [1., 1., 1.], foam);
    // A parasol with its shadow, and a towel.
    let parasol = (width * 0.78, 0.36 + (seed % 3.) * 0.1);
    let from = |dx: f32, dy: f32| (x - parasol.0 - dx, y - parasol.1 - dy);
    let (tx, ty) = from(-0.02, 0.27);
    let color = match tx.abs() < 0.065 && ty.abs() < 0.13 {
        true if (ty * 26.).floor() as i32 % 2 == 0 => [0.96, 0.95, 0.9],
        true => [0.16, 0.42, 0.62],
        false => color,
    };
    let (sx, sy) = from(0.035, 0.045);
    let shadow = smooth(0.165, 0.14, sx.hypot(sy)) * 0.5;
    let color = mix(color, [0.35, 0.27, 0.2], shadow);
    let (px, py) = from(0., 0.);
    if px.hypot(py) < 0.15 {
        let slice = (py.atan2(px) + 3.2) / std::f32::consts::TAU * 12.;
        let cloth = match slice.floor() as i32 % 2 {
            0 => [0.93, 0.3, 0.25],
            _ => [0.98, 0.95, 0.9],
        };
        let shade = 0.82 + 0.18 * smooth(0.15, 0., (px + 0.05).hypot(py + 0.05));
        return cloth.map(|c| c * shade);
    }
    color
}

fn pancakes(x: f32, y: f32, width: f32, _: f32) -> Color {
    let wood = rough(x * 1.6, y * 22.);
    let plank = if (y * 4.).fract() < 0.012 { 0.55 } else { 1. };
    let table = mix([0.42, 0.27, 0.17], [0.62, 0.43, 0.28], wood).map(|c| c * plank);
    let (cx, cy) = (x - width * 0.5, y - 0.5);
    let away = cx.hypot(cy);
    let shadow = smooth(0.52, 0.4, (cx - 0.03).hypot(cy - 0.04));
    let mut color = mix(table, [0.12, 0.07, 0.04], shadow * 0.7);
    if away < 0.43 {
        let rim = smooth(0.012, 0., (away - 0.34).abs()) * 0.12;
        color = [0.95, 0.94, 0.91].map(|c| c - rim - smooth(0.4, 0.43, away) * 0.15);
    }
    // Each one lies a little beside the one below.
    let stack = [(0.025, 0.03), (-0.02, 0.012), (0.012, -0.012)];
    for (number, (dx, dy)) in stack.into_iter().enumerate() {
        let number = number as f32;
        let (px, py) = (cx - dx, cy - dy);
        let uneven = (noise(py.atan2(px) * 3. + 9., number) - 0.5) * 0.02;
        let edge = 0.285 - number * 0.012 + uneven;
        let away = px.hypot(py);
        if away < edge + 0.02 {
            let shadow = smooth(edge + 0.02, edge, away) * 0.6;
            color = mix(color, [0.25, 0.13, 0.05], shadow);
        }
        if away < edge {
            let brown = smooth(0.35, 0.65, rough(px * 7. + 4., py * 7. + number));
            let top = mix([0.9, 0.66, 0.34], [0.72, 0.42, 0.16], brown * 0.8);
            color = mix(top, [0.96, 0.82, 0.55], smooth(edge - 0.03, edge, away));
        }
    }
    let syrup = rough(cx * 4. + 2., cy * 4. + 7.) * 0.2 + 0.09;
    let shine = smooth(0.55, 0.7, rough(cx * 12., cy * 12. + 3.));
    let amber = mix([0.45, 0.17, 0.03], [0.86, 0.5, 0.16], shine);
    color = mix(color, amber, smooth(syrup, syrup - 0.02, away) * 0.85);
    for berry in 0..11 {
        let berry = berry as f32;
        let turn = berry * 2.4;
        let far = 0.035 + 0.062 * berry.sqrt() * (0.7 + 0.5 * hash(berry, 1.));
        let (bx, by) = (cx - turn.cos() * far, cy - turn.sin() * far);
        let away = bx.hypot(by);
        let size = 0.03 + 0.008 * hash(berry, 5.);
        if away < size * 0.28 {
            color = [0.07, 0.07, 0.17];
        } else if away < size {
            let light = smooth(size, 0., (bx + size * 0.35).hypot(by + size * 0.35));
            color = mix([0.08, 0.09, 0.22], [0.42, 0.5, 0.78], light);
        } else if away < size + 0.012 {
            color = mix([0.2, 0.08, 0.03], color, (away - size) / 0.012);
        }
    }
    color
}

fn night(x: f32, y: f32, width: f32, seed: f32) -> Color {
    let mut color = mix([0.03, 0.05, 0.14], [0.27, 0.22, 0.42], smooth(0.1, 0.85, y));
    let haze = smooth(0.42, 0.75, rough(x * 3. + y * 2., y * 3. - x + seed));
    color = mix(color, [0.42, 0.42, 0.68], haze * 0.4);
    let (across, down) = (x * 60., y * 60.);
    let star = hash(across.floor() + seed, down.floor());
    if star > 0.93 {
        let away = (across.fract() - 0.5).hypot(down.fract() - 0.5);
        let light = smooth(0.28, 0., away) * (star - 0.9) * 10.;
        color = mix(color, [1., 1., 0.95], light);
    }
    let moon = (x - width * 0.72).hypot(y - 0.2);
    color = mix(color, [0.85, 0.86, 0.95], (-moon * 9.).exp() * 0.5);
    if moon < 0.06 {
        let spots = rough(x * 30., y * 30.) * 0.8;
        color = mix([0.97, 0.96, 0.9], [0.8, 0.8, 0.8], spots);
    }
    for (row, size) in [(0., 11.), (1., 7.)] {
        let house = (x * size + row * 3.).floor();
        let top = 0.86 - 0.05 * row - hash(house, seed + row) * (0.34 - row * 0.1);
        if y > top {
            color = mix([0.11, 0.1, 0.22], [0.035, 0.035, 0.09], row);
            let (window_x, window_y) = (x * size * 6., y * 44.);
            let is_lit = hash(window_x.floor(), window_y.floor() + row) > 0.72;
            let inside = |at: f32| (0.25..0.75).contains(&at.fract());
            if is_lit && inside(window_x) && inside(window_y) && y > top + 0.02 {
                color = [1.0, 0.8, 0.45];
            }
        }
    }
    color
}

fn meadow(x: f32, y: f32, _: f32, seed: f32) -> Color {
    const TINTS: [Color; 4] = [
        [0.93, 0.27, 0.24],
        [0.99, 0.75, 0.2],
        [0.97, 0.95, 0.97],
        [0.72, 0.42, 0.85],
    ];
    let shade = smooth(0.25, 0.7, rough(x * 1.7 + seed, y * 1.7));
    let mut color = mix([0.62, 0.78, 0.4], [0.16, 0.42, 0.22], shade * 0.7 + y * 0.3);
    // Spots of light far behind, then flowers that are nearer and sharper.
    for spot in 0..70 {
        let is_flower = spot >= 40;
        let spot = spot as f32;
        let (dx, dy) = (
            x - hash(spot, seed) * 1.5 + 0.05,
            y - hash(seed, spot * 1.7),
        );
        let away = dx.hypot(dy);
        if !is_flower {
            let size = 0.05 + 0.06 * hash(spot, 3.);
            let light = smooth(size, size * 0.8, away) * 0.16;
            color = mix(color, [0.93, 0.95, 0.6], light);
            continue;
        }
        let size = 0.03 + 0.055 * (spot / 70.) * hash(spot, 9.).max(0.4);
        let petals = size * (0.72 + 0.28 * (dy.atan2(dx) * 2.5 + spot).cos().abs());
        let tint = TINTS[(hash(spot, 21.) * 4.) as usize % 4];
        let petal = tint.map(|c| c * (0.72 + 0.4 * away / size));
        color = mix(color, petal, smooth(petals, petals * 0.9, away));
        let middle = smooth(size * 0.26, size * 0.2, away);
        color = mix(color, [0.35, 0.24, 0.08], middle);
    }
    color
}
