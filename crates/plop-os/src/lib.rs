//! Plop's calls into Windows, and the only `unsafe` code in the project.

pub mod clipboard;
mod credentials;
pub mod hotkey;
pub mod instance;
pub mod process;
pub mod recycle;
pub mod region;
pub mod startup;
pub mod thumbnail;
pub mod toast;
pub mod tray;
pub mod window;

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, GetDiskFreeSpaceExW, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
    SetFileAttributesW,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Documents, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};

pub use credentials::{delete_credential, load_credential, save_credential};

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// The bytes this user can still write to the drive that holds an existing folder.
pub fn free_space(folder: &Path) -> io::Result<u64> {
    let folder = wide(folder.as_os_str());
    let mut free = 0;
    // SAFETY: the path ends in a zero, and the pointers are valid or null, which the call allows.
    let done = unsafe { GetDiskFreeSpaceExW(folder.as_ptr(), &mut free, null_mut(), null_mut()) };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

/// Hides a file or folder in File Explorer.
pub fn hide(path: &Path) -> io::Result<()> {
    let path = wide(path.as_os_str());
    // SAFETY: the path ends in a zero.
    let attributes = unsafe { GetFileAttributesW(path.as_ptr()) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the path ends in a zero.
    match unsafe { SetFileAttributesW(path.as_ptr(), attributes | FILE_ATTRIBUTE_HIDDEN) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// The user's Documents folder, wherever they moved it, even if its drive isn't there now.
pub fn documents_folder() -> io::Result<PathBuf> {
    let mut path = null_mut();
    // SAFETY: the folder's ID is Windows' own constant, and `path` receives a string to be freed below.
    let result = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_Documents,
            KF_FLAG_DONT_VERIFY as u32,
            null_mut(),
            &mut path,
        )
    };
    let folder = if result == 0 {
        // SAFETY: on success `path` is a string that ends in a zero.
        let text = unsafe {
            let length = (0..).take_while(|at| *path.add(*at) != 0).count();
            std::slice::from_raw_parts(path, length)
        };
        Ok(PathBuf::from(OsString::from_wide(text)))
    } else {
        Err(io::Error::from_raw_os_error(result))
    };
    // SAFETY: Windows allocated it, or left it null, which is allowed; it isn't used after this.
    unsafe { CoTaskMemFree(path.cast()) };
    folder
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_free_space_and_documents() {
        assert!(free_space(&std::env::temp_dir()).unwrap() > 0);
        assert!(free_space(Path::new(r"C:\no such folder\at all")).is_err());
        assert!(documents_folder().unwrap().is_absolute());
    }

    #[test]
    fn hides_a_folder() {
        use std::os::windows::fs::MetadataExt;
        let folder = std::env::temp_dir().join(format!("plop-test-hide-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        hide(&folder).unwrap();
        let attributes = std::fs::metadata(&folder).unwrap().file_attributes();
        std::fs::remove_dir(&folder).unwrap();
        assert_ne!(attributes & FILE_ATTRIBUTE_HIDDEN, 0);
    }
}
