//! Asks the real `plop --thumbnails` for a picture.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::process::{Command, Stdio};

#[test]
fn the_helper_answers_and_ends_with_its_input() {
    let file = std::env::temp_dir().join(format!("plop-test-{}.png", std::process::id()));
    let red = image::Rgba([200, 10, 10, 255]);
    let photo = image::RgbaImage::from_pixel(600, 300, red);
    photo.save(&file).unwrap();
    let mut helper = Command::new(env!("CARGO_BIN_EXE_plop"))
        .arg("--thumbnails")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = helper.stdin.take().unwrap();
    let ask = serde_json::json!({ "path": file, "ending": "png", "edge": 100 });
    writeln!(input, "{ask}").unwrap();
    let mut output = BufReader::new(helper.stdout.take().unwrap());
    let mut about = String::new();
    output.read_line(&mut about).unwrap();
    let about: serde_json::Value = serde_json::from_str(&about).unwrap();
    assert_eq!(
        (&about["width"], &about["height"]),
        (&200.into(), &100.into())
    );
    assert_eq!(about["is_icon"], false);
    let mut pixels = vec![0; 200 * 100 * 4];
    output.read_exact(&mut pixels).unwrap();
    // Blue comes first.
    assert_eq!(pixels[..4], [10, 10, 200, 255]);
    drop(input);
    assert!(helper.wait().unwrap().success());
    std::fs::remove_file(file).unwrap();
}
