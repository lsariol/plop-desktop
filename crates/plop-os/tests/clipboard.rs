//! Copies pictures to a clipboard of this test's own, so the person's stays as it is: Windows gives
//! each window station one. That holds for the whole process, so everything is in one test.

use std::fs;
use std::path::{Path, PathBuf};

use plop_os::clipboard::copy_pictures;
use windows::Foundation::{PropertyType, PropertyValue};
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapEncoder, BitmapPixelFormat, BitmapPropertySet, BitmapTypedValue,
};
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP};
use windows::Win32::System::StationsAndDesktops::{
    CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS, SetProcessWindowStation,
    SetThreadDesktop,
};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{GUID, PCWSTR, w};

const EVERYTHING: u32 = 0x1000_0000; // GENERIC_ALL
const RED: [u8; 4] = [0, 0, 255, 255];
const BLUE: [u8; 4] = [255, 0, 0, 255];
const CLEAR: [u8; 4] = [0, 0, 0, 0];

fn use_own_clipboard() {
    // SAFETY: plain calls, before this process has any window.
    unsafe {
        let station = CreateWindowStationW(PCWSTR::null(), 0, EVERYTHING, None).unwrap();
        SetProcessWindowStation(station).unwrap();
        let none = DESKTOP_CONTROL_FLAGS(0);
        let desktop = CreateDesktopW(w!("test"), None, None, none, EVERYTHING, None).unwrap();
        SetThreadDesktop(desktop).unwrap();
    }
}

/// Writes a picture 64 wide and 32 high, whose left half has one color and right half another.
fn make(path: &Path, encoder: GUID, left: [u8; 4], right: [u8; 4], orientation: Option<u16>) {
    let row: Vec<u8> = (0..64)
        .flat_map(|x| if x < 32 { left } else { right })
        .collect();
    let stream = InMemoryRandomAccessStream::new().unwrap();
    let making = BitmapEncoder::CreateAsync(encoder, &stream).unwrap();
    let encoder = making.join().unwrap();
    let (format, alpha) = (BitmapPixelFormat::Bgra8, BitmapAlphaMode::Straight);
    encoder
        .SetPixelData(format, alpha, 64, 32, 96., 96., &row.repeat(32))
        .unwrap();
    if let Some(orientation) = orientation {
        let value = PropertyValue::CreateUInt16(orientation).unwrap();
        let value = BitmapTypedValue::Create(&value, PropertyType::UInt16).unwrap();
        let properties = BitmapPropertySet::new().unwrap();
        properties
            .Insert(windows::core::h!("System.Photo.Orientation"), &value)
            .unwrap();
        let setting = encoder.BitmapProperties().unwrap();
        setting
            .SetPropertiesAsync(&properties)
            .unwrap()
            .join()
            .unwrap();
    }
    encoder.FlushAsync().unwrap().join().unwrap();
    let size = stream.Size().unwrap() as u32;
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).unwrap()).unwrap();
    reader.LoadAsync(size).unwrap().join().unwrap();
    let mut bytes = vec![0; size as usize];
    reader.ReadBytes(&mut bytes).unwrap();
    fs::write(path, bytes).unwrap();
}

fn pasted(format: u32) -> Option<Vec<u8>> {
    // SAFETY: the clipboard is open while its memory is read, and only as much as there is.
    unsafe {
        OpenClipboard(None).unwrap();
        let bytes = IsClipboardFormatAvailable(format).ok().map(|()| {
            let memory = HGLOBAL(GetClipboardData(format).unwrap().0);
            let start = GlobalLock(memory).cast::<u8>();
            let bytes = std::slice::from_raw_parts(start, GlobalSize(memory)).to_vec();
            let _ = GlobalUnlock(memory);
            bytes
        });
        CloseClipboard().unwrap();
        bytes
    }
}

/// The size of the pasted picture, and its pixel at a place counted from the top left.
fn pasted_picture(x: usize, y: usize) -> ((usize, usize), [u8; 4]) {
    let bitmap = pasted(u32::from(CF_DIB.0)).expect("a picture");
    let number = |at: usize| u32::from_le_bytes(bitmap[at..at + 4].try_into().unwrap()) as usize;
    let (header, width, height) = (number(0), number(4), number(8));
    let at = header + ((height - 1 - y) * width + x) * 4;
    ((width, height), bitmap[at..at + 4].try_into().unwrap())
}

fn pasted_files() -> Vec<PathBuf> {
    // SAFETY: the clipboard is open while its list is read.
    unsafe {
        OpenClipboard(None).unwrap();
        let files = GetClipboardData(u32::from(CF_HDROP.0)).map(|list| {
            let list = HDROP(list.0);
            (0..DragQueryFileW(list, u32::MAX, None))
                .map(|n| {
                    let mut path = [0; 1000];
                    let length = DragQueryFileW(list, n, Some(&mut path)) as usize;
                    PathBuf::from(String::from_utf16_lossy(&path[..length]))
                })
                .collect()
        });
        CloseClipboard().unwrap();
        files.unwrap_or_default()
    }
}

fn is_near(found: [u8; 4], wanted: [u8; 4]) -> bool {
    found.iter().zip(wanted).all(|(a, b)| a.abs_diff(b) < 12)
}

#[test]
fn pictures_can_be_pasted() {
    use_own_clipboard();
    let folder = std::env::temp_dir().join(format!("plop-test-copy ü {}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let file = |name: &str| folder.join(name);
    // SAFETY: the name is a constant that ends in a zero.
    let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    let (jpeg, png) = (
        BitmapEncoder::JpegEncoderId().unwrap(),
        BitmapEncoder::PngEncoderId().unwrap(),
    );

    let photo = file("photo.jpg");
    make(&photo, jpeg, RED, BLUE, None);
    copy_pictures(std::slice::from_ref(&photo)).unwrap();
    let (size, left) = pasted_picture(5, 5);
    assert_eq!(size, (64, 32));
    assert!(is_near(left, RED), "{left:?}");
    assert!(is_near(pasted_picture(60, 30).1, BLUE));
    assert!(pasted(png_format).is_none() && pasted_files().is_empty());

    let slashes = PathBuf::from(photo.to_str().unwrap().replace('\\', "/"));
    copy_pictures(std::slice::from_ref(&slashes)).unwrap();
    assert_eq!(pasted_picture(5, 5).0, (64, 32));
    copy_pictures(&[slashes, photo.clone()]).unwrap();
    assert_eq!(pasted_files(), [photo.clone(), photo.clone()]);
    assert!(!pasted_files()[0].to_str().unwrap().contains('/'));

    // As a phone held upright saves it: lying on its side, with a note to turn it clockwise.
    let upright = file("upright.jpg");
    make(&upright, jpeg, RED, BLUE, Some(6));
    copy_pictures(std::slice::from_ref(&upright)).unwrap();
    let (size, top) = pasted_picture(16, 5);
    assert_eq!(size, (32, 64));
    assert!(is_near(top, RED), "{top:?}");
    assert!(is_near(pasted_picture(16, 60).1, BLUE));

    let see_through = file("see-through.png");
    make(&see_through, png, RED, CLEAR, None);
    copy_pictures(std::slice::from_ref(&see_through)).unwrap();
    assert_eq!(pasted_picture(5, 5).1, RED);
    assert_eq!(pasted_picture(60, 5).1, [255; 4], "clear becomes white");
    let found = pasted(png_format).expect("the form that can be clear");
    assert!(found.starts_with(b"\x89PNG"));

    // Not a picture after all, and more than one.
    let fake = file("fake.heic");
    fs::write(&fake, "no picture").unwrap();
    copy_pictures(std::slice::from_ref(&fake)).unwrap();
    assert_eq!(pasted_files(), [fake]);
    let several = [photo.clone(), upright, see_through];
    copy_pictures(&several).unwrap();
    assert_eq!(pasted_files(), several);
    assert!(pasted(u32::from(CF_DIB.0)).is_none());

    // What was copied stays when something can't be.
    assert!(copy_pictures(&[photo, file("gone.jpg")]).is_err());
    assert!(copy_pictures(&[]).is_err());
    assert_eq!(pasted_files(), several);
    fs::remove_dir_all(&folder).unwrap();
}
