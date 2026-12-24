//! Small pictures of files, as File Explorer shows them. Windows and other programs make them from
//! the file's content, so a broken file can hang or crash the process that asks: use one for it.

use std::io;
use std::marker::PhantomData;
use std::path::{Path, absolute};

use windows::Win32::Foundation::{HWND, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, GetFileAttributesW,
    INVALID_FILE_ATTRIBUTES, WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    CreateBindCtx, IBindCtx,
};
use windows::Win32::UI::Shell::{
    IFileSystemBindData, IFileSystemBindData_Impl, IShellItemImageFactory,
    SHCreateItemFromParsingName, SIIGBF, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_INCACHEONLY,
    SIIGBF_THUMBNAILONLY, STR_FILE_SYS_BIND_DATA,
};
use windows::core::{HSTRING, implement};

/// A picture, from the top left: four bytes for each pixel, which are blue, green, red and how
/// opaque it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Asks Windows for pictures, on the thread that made it.
pub struct Explorer {
    /// Windows' side of it belongs to one thread.
    _one_thread: PhantomData<*const ()>,
}

impl Explorer {
    pub fn new() -> io::Result<Self> {
        // SAFETY: `drop` undoes it on the same thread, which the type can't leave.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.ok()?;
        Ok(Self {
            _one_thread: PhantomData,
        })
    }

    /// What a file looks like, with neither side longer than `most` where Windows can choose.
    /// `NotFound` when the file isn't there, `Unsupported` when it has no picture of its own.
    /// A file that is only in the cloud isn't downloaded: it has a picture if Windows kept one.
    pub fn thumbnail(&self, path: &Path, most: u32) -> io::Result<Bitmap> {
        // Windows doesn't take a path with a "/" in it.
        let path = HSTRING::from(absolute(path)?.as_os_str());
        // SAFETY: the path ends in a zero.
        let attributes = unsafe { GetFileAttributesW(&path) };
        if attributes == INVALID_FILE_ATTRIBUTES {
            return Err(io::Error::last_os_error());
        }
        if attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let mut how = SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK;
        if is_elsewhere(attributes) {
            how |= SIIGBF_INCACHEONLY;
        }
        // SAFETY: the path ends in a zero.
        let file: IShellItemImageFactory = unsafe { SHCreateItemFromParsingName(&path, None) }?;
        image(&file, most, how).map_err(|_| io::ErrorKind::Unsupported.into())
    }

    /// The icon Windows gives all files with this ending. No file is looked at, so it can't pass
    /// itself off as something else, and it needn't be there.
    pub fn icon(&self, ending: &str, size: u32) -> io::Result<Bitmap> {
        let plain = ending.chars().filter(|c| c.is_alphanumeric());
        let name = HSTRING::from(format!(r"C:\file.{}", plain.collect::<String>()));
        let about = PretendFile.into();
        // SAFETY: the objects are alive, and the key is Windows' own.
        let file: IShellItemImageFactory = unsafe {
            let pretend: IBindCtx = CreateBindCtx(0)?;
            let about: IFileSystemBindData = about;
            pretend.RegisterObjectParam(STR_FILE_SYS_BIND_DATA, &about)?;
            SHCreateItemFromParsingName(&name, &pretend)
        }?;
        image(&file, size, SIIGBF_ICONONLY)
    }
}

impl Drop for Explorer {
    fn drop(&mut self) {
        // SAFETY: it belongs to the call in `new`.
        unsafe { CoUninitialize() };
    }
}

/// Whether reading the file would first download it, or fetch it from a tape.
fn is_elsewhere(attributes: u32) -> bool {
    let marks = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    attributes & marks.0 != 0
}

/// Tells Windows that a file is an ordinary one, so it doesn't look for it.
#[implement(IFileSystemBindData)]
struct PretendFile;

impl IFileSystemBindData_Impl for PretendFile_Impl {
    fn SetFindData(&self, _: *const WIN32_FIND_DATAW) -> windows::core::Result<()> {
        Ok(())
    }

    fn GetFindData(&self, into: *mut WIN32_FIND_DATAW) -> windows::core::Result<()> {
        let about = WIN32_FIND_DATAW {
            dwFileAttributes: FILE_ATTRIBUTE_NORMAL.0,
            ..Default::default()
        };
        // SAFETY: Windows passes a place for it.
        unsafe { into.write(about) };
        Ok(())
    }
}

fn image(file: &IShellItemImageFactory, most: u32, how: SIIGBF) -> io::Result<Bitmap> {
    let most = i32::try_from(most).map_err(io::Error::other)?;
    let size = SIZE { cx: most, cy: most };
    // SAFETY: the bitmap that's returned is ours to delete.
    let handle = unsafe { file.GetImage(size, how) }?;
    let bitmap = read(handle);
    // SAFETY: nothing uses it after this.
    let _ = unsafe { DeleteObject(handle.into()) };
    bitmap
}

fn read(bitmap: HBITMAP) -> io::Result<Bitmap> {
    let mut about = BITMAP::default();
    let size = size_of::<BITMAP>() as i32;
    // SAFETY: the structure has the size it's said to have.
    let known = unsafe { GetObjectW(bitmap.into(), size, Some((&raw mut about).cast())) };
    let (Ok(width), Ok(height)) = (u32::try_from(about.bmWidth), about.bmHeight.try_into()) else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    if known == 0 || width == 0 || height == 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut pixels = vec![0; width as usize * height as usize * 4];
    let mut form = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: about.bmWidth,
            // Negative: the first row is the top one.
            biHeight: -about.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: there's room for every row, and the screen's context is given back.
    let rows = unsafe {
        let screen = GetDC(None::<HWND>);
        let into = Some(pixels.as_mut_ptr().cast());
        let rows = GetDIBits(screen, bitmap, 0, height, into, &mut form, DIB_RGB_COLORS);
        ReleaseDC(None, screen);
        rows
    };
    if u32::try_from(rows) != Ok(height) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    make_straight(&mut pixels);
    Ok(Bitmap {
        width,
        height,
        pixels,
    })
}

/// Windows darkens the colors of see-through pixels, and leaves the fourth byte empty in pictures
/// without any.
fn make_straight(pixels: &mut [u8]) {
    let (pixels, _) = pixels.as_chunks_mut::<4>();
    let has_none = pixels.iter().all(|pixel| pixel[3] == 0);
    for pixel in pixels {
        if has_none {
            pixel[3] = 255;
        }
        let [colors @ .., opacity] = pixel;
        if !matches!(opacity, 0 | 255) {
            for color in colors {
                let straight = u32::from(*color) * 255 / u32::from(*opacity);
                *color = straight.min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture file with one color for each half.
    fn bmp(width: u32, height: u32) -> Vec<u8> {
        let size = width * height * 4;
        let mut file = b"BM".to_vec();
        for number in [54 + size, 0, 54, 40, width, height, 1 | 32 << 16] {
            file.extend(number.to_le_bytes());
        }
        file.extend([0; 24]);
        for at in 0..width * height {
            let left = at % width < width / 2;
            file.extend(if left { [0, 0, 255, 0] } else { [255, 0, 0, 0] });
        }
        file
    }

    #[test]
    fn shows_pictures_and_icons() {
        let folder = std::env::temp_dir().join(format!("plop-test-thumb-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let picture = folder.join("two colors.bmp");
        std::fs::write(&picture, bmp(400, 300)).unwrap();
        let broken = folder.join("broken.jpg");
        std::fs::write(&broken, "not a picture").unwrap();

        let explorer = Explorer::new().unwrap();
        let found = explorer.thumbnail(&picture, 128).unwrap();
        assert!(found.width >= 100 && found.width * 3 == found.height * 4);
        let middle = (found.height / 2 * found.width) as usize * 4;
        assert!(found.pixels[middle + 2] > 200, "red is on the left");
        assert_eq!(found.pixels[middle + 3], 255);

        let kind = |path: &Path| explorer.thumbnail(path, 128).unwrap_err().kind();
        assert_eq!(kind(&broken), io::ErrorKind::Unsupported);
        assert_eq!(kind(&folder), io::ErrorKind::Unsupported);
        assert_eq!(kind(&folder.join("gone.jpg")), io::ErrorKind::NotFound);
        std::fs::remove_dir_all(folder).unwrap();

        for ending in ["zip", "exe", "txt", "no-such-ending", ""] {
            let icon = explorer.icon(ending, 96).unwrap();
            assert_eq!((icon.width, icon.height), (96, 96), "{ending}");
            assert!(icon.pixels.iter().any(|byte| *byte != 0), "{ending}");
        }
    }

    #[test]
    fn see_through_pixels_get_their_own_colors_back() {
        let mut pixels = [50, 0, 100, 100, 7, 7, 7, 255];
        make_straight(&mut pixels);
        assert_eq!(pixels, [127, 0, 255, 100, 7, 7, 7, 255]);
        let mut without = [1, 2, 3, 0];
        make_straight(&mut without);
        assert_eq!(without, [1, 2, 3, 255]);
    }
}
