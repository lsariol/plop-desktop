//! Puts Plop's icons, name, publisher and version into the Windows executable.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=assets/app");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = env!("CARGO_PKG_VERSION");
    let mut numbers: Vec<&str> = version
        .split(['-', '+'])
        .next()
        .unwrap()
        .split('.')
        .collect();
    numbers.resize(4, "0");
    let commas = numbers.join(",");
    // The numbers of the icons are in src/tray.rs.
    let rc = format!(
        r#"1 ICON "plop.ico"
2 ICON "offline.ico"
3 ICON "attention.ico"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Mobasity"
      VALUE "FileDescription", "Plop"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "plop"
      VALUE "LegalCopyright", "Copyright (c) 2026 Mobasity"
      VALUE "OriginalFilename", "plop.exe"
      VALUE "ProductName", "Plop"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let file = out.join("plop.rc");
    std::fs::write(&file, rc).expect("writing the resource file in OUT_DIR");
    embed_resource::compile(
        &file,
        embed_resource::ParamsIncludeDirs([Path::new("assets/app")]),
    )
    .manifest_optional()
    .unwrap_or_else(|e| {
        panic!("Windows resources: couldn't compile the icons and version details ({e}). Install the Windows SDK's resource compiler (rc.exe).")
    });
}
