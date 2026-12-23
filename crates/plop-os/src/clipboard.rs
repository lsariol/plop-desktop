//! Puts pictures and files on the clipboard, in the forms other programs paste, and makes files of
//! pictures that were pasted.

use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf, absolute};
use std::ptr::copy_nonoverlapping;
use std::thread::sleep;
use std::time::Duration;

use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapDecoder, BitmapEncoder, BitmapPixelFormat, BitmapTransform,
    ColorManagementMode, ExifOrientationMode,
};
use windows::Storage::FileAccessMode;
use windows::Storage::Streams::{
    DataReader, DataWriter, FileRandomAccessStream, IRandomAccessStream, InMemoryRandomAccessStream,
};
use windows::Win32::Foundation::{GlobalFree, HANDLE};
use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP};
use windows::Win32::UI::Shell::DROPFILES;
use windows::core::{HSTRING, w};

/// A larger one would take over 250 MB, so it's copied as a file.
const MOST_PIXELS: u64 = 64_000_000;

/// Copies one picture as itself, and several as files, since the clipboard holds only one picture.
/// One that Windows can't read is copied as a file too.
pub fn copy_pictures(paths: &[PathBuf]) -> io::Result<()> {
    if paths.is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    // Windows' picture reader and other programs don't take a path with a "/" in it.
    let paths: Vec<PathBuf> = paths.iter().map(absolute).collect::<io::Result<_>>()?;
    for path in &paths {
        path.metadata()?;
    }
    let picture = match &paths[..] {
        [path] => Picture::read(path)
            .inspect_err(|e| tracing::info!(err = %e, "copying the photo as a file"))
            .ok(),
        _ => None,
    };
    if let Some(picture) = picture {
        // SAFETY: the name is Windows' own kind of text, ending in a zero.
        let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        let mut forms = vec![(u32::from(CF_DIB.0), picture.bitmap())];
        if let Some(png) = picture.png.filter(|_| png_format != 0) {
            forms.insert(0, (png_format, png));
        }
        return put(&forms);
    }
    put(&[(u32::from(CF_HDROP.0), file_list(&paths))])
}

/// Turns a picture from the clipboard, in any form Windows reads, into a PNG file's content.
pub fn to_png(picture: &[u8]) -> io::Result<Vec<u8>> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(picture)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    let mut picture = Picture::decode(&stream.into())?;
    match picture.png.take() {
        Some(png) => Ok(png),
        None => picture.encode(),
    }
}

struct Picture {
    width: u32,
    height: u32,
    /// Four bytes for each pixel, from the top left: blue, green, red and how opaque it is.
    pixels: Vec<u8>,
    /// Only for one with transparent parts, which `bitmap` can't show.
    png: Option<Vec<u8>>,
}

impl Picture {
    /// Reads it as it's meant to be seen: turned upright, and in the colors of ordinary screens.
    fn read(path: &Path) -> io::Result<Self> {
        let name = HSTRING::from(path.as_os_str());
        let file = FileRandomAccessStream::OpenAsync(&name, FileAccessMode::Read)?.join()?;
        Self::decode(&file)
    }

    fn decode(from: &IRandomAccessStream) -> io::Result<Self> {
        let decoder = BitmapDecoder::CreateAsync(from)?.join()?;
        let (width, height) = (
            decoder.OrientedPixelWidth()?,
            decoder.OrientedPixelHeight()?,
        );
        if u64::from(width) * u64::from(height) > MOST_PIXELS {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let pixels = decoder
            .GetPixelDataTransformedAsync(
                BitmapPixelFormat::Bgra8,
                BitmapAlphaMode::Straight,
                &BitmapTransform::new()?,
                ExifOrientationMode::RespectExifOrientation,
                ColorManagementMode::ColorManageToSRgb,
            )?
            .join()?
            .DetachPixelData()?
            .to_vec();
        let mut picture = Self {
            width,
            height,
            pixels,
            png: None,
        };
        if picture
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[3] != 255)
        {
            picture.png = Some(picture.encode()?);
        }
        Ok(picture)
    }

    fn encode(&self) -> io::Result<Vec<u8>> {
        let stream = InMemoryRandomAccessStream::new()?;
        let encoder =
            BitmapEncoder::CreateAsync(BitmapEncoder::PngEncoderId()?, &stream)?.join()?;
        encoder.SetPixelData(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Straight,
            self.width,
            self.height,
            96.,
            96.,
            &self.pixels,
        )?;
        encoder.FlushAsync()?.join()?;
        let size = u32::try_from(stream.Size()?).map_err(io::Error::other)?;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        reader.LoadAsync(size)?.join()?;
        let mut png = vec![0; size as usize];
        reader.ReadBytes(&mut png)?;
        Ok(png)
    }

    /// The form every program knows: a header, then the rows from the bottom up. What's transparent
    /// becomes white.
    fn bitmap(&self) -> Vec<u8> {
        const HEADER: u32 = size_of::<BITMAPINFOHEADER>() as u32;
        let mut bitmap = Vec::with_capacity(HEADER as usize + self.pixels.len());
        bitmap.extend(HEADER.to_le_bytes());
        bitmap.extend(self.width.to_le_bytes());
        bitmap.extend(self.height.to_le_bytes());
        bitmap.extend(1u16.to_le_bytes()); // planes, always one
        bitmap.extend(32u16.to_le_bytes()); // bits for each pixel
        bitmap.resize(HEADER as usize, 0);
        for row in self.pixels.chunks_exact(self.width as usize * 4).rev() {
            for pixel in row.as_chunks::<4>().0 {
                let opaque = u16::from(pixel[3]);
                let on_white = |c: u8| ((u16::from(c) * opaque + 255 * (255 - opaque)) / 255) as u8;
                bitmap.extend([
                    on_white(pixel[0]),
                    on_white(pixel[1]),
                    on_white(pixel[2]),
                    255,
                ]);
            }
        }
        bitmap
    }
}

/// Files as File Explorer copies them: a header, then each path with a zero after it, then one more.
fn file_list(paths: &[PathBuf]) -> Vec<u8> {
    const HEADER: u32 = size_of::<DROPFILES>() as u32;
    let mut list = HEADER.to_le_bytes().to_vec();
    list.resize(HEADER as usize - 4, 0);
    list.extend(1u32.to_le_bytes()); // the paths are UTF-16
    for path in paths {
        let path = path.as_os_str().encode_wide().chain([0]);
        list.extend(path.flat_map(u16::to_le_bytes));
    }
    list.extend([0, 0]);
    list
}

/// Replaces what's on the clipboard with one thing in several forms, the best first.
fn put(forms: &[(u32, Vec<u8>)]) -> io::Result<()> {
    let _open = Open::new()?;
    // SAFETY: this thread has the clipboard open.
    unsafe { EmptyClipboard()? };
    for (format, bytes) in forms {
        // SAFETY: the memory is as large as what's copied into it, and it's freed unless Windows
        // took it over.
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
            let to = GlobalLock(memory);
            if to.is_null() {
                let error = io::Error::last_os_error();
                let _ = GlobalFree(Some(memory));
                return Err(error);
            }
            copy_nonoverlapping(bytes.as_ptr(), to.cast(), bytes.len());
            let _ = GlobalUnlock(memory);
            if let Err(error) = SetClipboardData(*format, Some(HANDLE(memory.0))) {
                let _ = GlobalFree(Some(memory));
                return Err(error.into());
            }
        }
    }
    Ok(())
}

/// The clipboard while this thread has it open.
struct Open;

impl Open {
    /// Another program may have it open for a moment.
    fn new() -> io::Result<Self> {
        let mut tries = 0;
        loop {
            // SAFETY: a plain call; `drop` closes it.
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Self),
                Err(error) if tries == 20 => return Err(error.into()),
                Err(_) => sleep(Duration::from_millis(25)),
            }
            tries += 1;
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: this thread opened it.
        let _ = unsafe { CloseClipboard() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_bitmap_becomes_a_png() {
        let pixels = [[10, 20, 30, 255], [40, 50, 60, 255]].concat();
        let picture = Picture {
            width: 2,
            height: 1,
            pixels: pixels.clone(),
            png: None,
        };
        // A bitmap file is a header of 14 bytes and what the clipboard holds.
        let bitmap = picture.bitmap();
        let mut file = b"BM".to_vec();
        file.extend((bitmap.len() as u32 + 14).to_le_bytes());
        file.extend([0; 4]);
        file.extend(54u32.to_le_bytes());
        file.extend(bitmap);

        let png = to_png(&file).unwrap();
        assert_eq!(png[..4], *b"\x89PNG");
        assert_eq!(to_png(&png).unwrap()[..4], *b"\x89PNG");
        assert!(to_png(b"not a picture").is_err());
    }
}
