//! Moves files to the Recycle Bin, and never deletes one for good.

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use windows::Win32::Foundation::{E_ABORT, E_FAIL};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_RECYCLE_BIN_NOT_FOUND,
    COPYENGINE_E_RECYCLE_FORCE_NUKE, COPYENGINE_E_RECYCLE_PATH_TOO_LONG,
    COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, COPYENGINE_E_SHARING_VIOLATION_SRC, FOF_ALLOWUNDO,
    FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation,
    IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, Result, implement};

/// Moves each file to the Recycle Bin, and says where in it each one is now. One that Windows
/// could only delete for good stays where it is, with the error `Unsupported`. Nothing is shown.
pub fn recycle(files: &[PathBuf]) -> Vec<io::Result<PathBuf>> {
    std::thread::scope(|scope| {
        // Windows' own file operations need a thread set up for them.
        let work = scope.spawn(|| {
            // SAFETY: it's undone below, on the same thread.
            let ready = unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()
            };
            let recycled = files.iter().map(|file| {
                ready.clone().map_err(io::Error::from)?;
                recycle_one(file)
            });
            let recycled = recycled.collect();
            if ready.is_ok() {
                // SAFETY: everything COM gave this thread is gone by now.
                unsafe { CoUninitialize() };
            }
            recycled
        });
        work.join()
            .expect("moving to the Recycle Bin doesn't panic")
    })
}

fn recycle_one(file: &Path) -> io::Result<PathBuf> {
    // A link's own entry goes, never what it leads to, but the caller should have looked already.
    if !file.symlink_metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let outcome = Rc::new(RefCell::new(None));
    // SAFETY: every pointer comes from the values beside it, which outlive the calls.
    let done = unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(file.as_os_str()), None)?;
        let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        // Windows would take the folder "page_files" along with "page.htm".
        operation.SetOperationFlags(
            FOF_ALLOWUNDO
                | FOF_NO_CONNECTED_ELEMENTS
                | FOF_NO_UI
                | FOFX_RECYCLEONDELETE
                | FOFX_EARLYFAILURE,
        )?;
        let watcher: IFileOperationProgressSink = Watcher(outcome.clone()).into();
        operation.DeleteItem(&item, &watcher)?;
        operation.PerformOperations()
    };
    let outcome = outcome.borrow_mut().take();
    match (outcome, done) {
        (Some(outcome), _) => outcome,
        (None, Err(error)) => Err(in_plain_terms(error.code())),
        (None, Ok(())) => Err(io::Error::other("Windows didn't say what became of it")),
    }
}

/// The same errors as from other file functions, where there's one that means it.
fn in_plain_terms(error: HRESULT) -> io::Error {
    const NO_BIN: [HRESULT; 4] = [
        COPYENGINE_E_RECYCLE_BIN_NOT_FOUND,
        COPYENGINE_E_RECYCLE_FORCE_NUKE,
        COPYENGINE_E_RECYCLE_PATH_TOO_LONG,
        COPYENGINE_E_RECYCLE_SIZE_TOO_BIG,
    ];
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    match error {
        COPYENGINE_E_SHARING_VIOLATION_SRC => io::Error::from_raw_os_error(SHARING_VIOLATION),
        COPYENGINE_E_ACCESS_DENIED_SRC => io::Error::from_raw_os_error(ACCESS_DENIED),
        error if NO_BIN.contains(&error) => io::ErrorKind::Unsupported.into(),
        error => windows::core::Error::from_hresult(error).into(),
    }
}

/// Hears about one file, just before and after Windows moves it.
#[implement(IFileOperationProgressSink)]
struct Watcher(Rc<RefCell<Option<io::Result<PathBuf>>>>);

impl IFileOperationProgressSink_Impl for Watcher_Impl {
    /// Windows says here whether the file will go to the Recycle Bin or be deleted for good.
    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0.cast_unsigned() != 0 {
            return Ok(());
        }
        *self.0.borrow_mut() = Some(Err(io::ErrorKind::Unsupported.into()));
        Err(E_ABORT.into())
    }

    fn PostDeleteItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        done: HRESULT,
        in_bin: Ref<IShellItem>,
    ) -> Result<()> {
        // Refused above: that's the reason, not that it was called off.
        if self.0.borrow().is_some() {
            return Ok(());
        }
        let outcome = match (done.is_ok(), in_bin.as_ref()) {
            (true, Some(item)) => path_of(item).map_err(io::Error::from),
            (true, None) => Err(io::Error::other("Windows didn't put it in the Recycle Bin")),
            (false, _) => Err(in_plain_terms(done)),
        };
        *self.0.borrow_mut() = Some(outcome);
        Ok(())
    }

    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Err(E_FAIL.into())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Err(E_FAIL.into())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Err(E_FAIL.into())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

fn path_of(item: &IShellItem) -> Result<PathBuf> {
    // SAFETY: Windows gives a string that ends in a zero, which is freed once and not used after.
    unsafe {
        let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_hstring().to_os_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(path.into())
    }
}

/// Deletes for good a file that a test put in the Recycle Bin, and the note Windows keeps of it.
#[cfg(any(test, feature = "test-support"))]
pub fn remove_from_bin(recycled: &Path) {
    let name = recycled.file_name().and_then(|name| name.to_str());
    let name = name.and_then(|name| name.strip_prefix("$R"));
    let note = recycled.with_file_name(format!("$I{}", name.expect("it's in the Recycle Bin")));
    std::fs::remove_file(recycled).expect("the test put it there");
    std::fs::remove_file(note).expect("Windows made one for it");
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir();
            let folder = folder.join(format!("plop-test-recycle-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, name).unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn files_go_to_the_recycle_bin_and_the_rest_stays() {
        let folder = Folder::new("moves");
        let (one, two) = (folder.file("one é.txt"), folder.file("two.txt"));
        let (stays, gone) = (folder.file("stays.txt"), folder.0.join("gone.txt"));
        let recycled = recycle(&[one.clone(), gone, two.clone(), folder.0.clone()]);
        assert!(!one.exists() && !two.exists() && stays.exists());
        for (at, content) in [(0, "one é.txt"), (2, "two.txt")] {
            let in_bin = recycled[at].as_ref().unwrap();
            assert_eq!(std::fs::read_to_string(in_bin).unwrap(), content);
            remove_from_bin(in_bin);
        }
        let missing = recycled[1].as_ref().unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert!(recycled[3].is_err(), "only files, never a folder");
        assert!(folder.0.is_dir());
    }

    #[test]
    fn the_folder_beside_a_web_page_stays() {
        let folder = Folder::new("page");
        let names = ["page_files", "page.files", "page-Dateien"];
        for (at, name) in names.iter().enumerate() {
            let beside = folder.0.join(name);
            std::fs::create_dir(&beside).unwrap();
            std::fs::write(beside.join("mine.txt"), name).unwrap();
            let page = folder.file(["page.htm", "page.html", "page.htm"][at]);
            let recycled = recycle(std::slice::from_ref(&page)).remove(0).unwrap();
            assert!(!page.exists());
            let stayed = beside.join("mine.txt").exists();
            remove_from_bin(&recycled);
            assert!(stayed, "{name}");
        }
    }

    #[test]
    fn a_file_in_use_stays() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder = Folder::new("locked");
        let path = folder.file("locked.txt");
        let open = std::fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&path);
        let recycled = recycle(std::slice::from_ref(&path)).remove(0);
        assert_eq!(recycled.unwrap_err().raw_os_error(), Some(32));
        drop(open);
        assert!(path.exists());
    }

    /// Network folders have no Recycle Bin. This one is a folder of this PC seen that way, which
    /// takes an administrator's account.
    #[test]
    fn a_file_without_a_recycle_bin_stays() {
        let folder = Folder::new("network");
        let here = folder.file("network.txt").to_str().unwrap().to_owned();
        let there = PathBuf::from(format!(r"\\localhost\{}", here.replacen(':', "$", 1)));
        if !there.exists() {
            eprintln!(
                "{} can't be reached, so nothing was tested",
                there.display()
            );
            return;
        }
        let recycled = recycle(std::slice::from_ref(&there)).remove(0);
        assert_eq!(recycled.unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(std::fs::read_to_string(&here).unwrap(), "network.txt");
    }

    /// What Windows asks when a drive has no Recycle Bin.
    #[test]
    fn deleting_for_good_is_called_off() {
        let outcome = Rc::new(RefCell::new(None));
        let watcher: IFileOperationProgressSink = Watcher(outcome.clone()).into();
        // SAFETY: no item is given, which the watcher doesn't look at.
        let (recycles, deletes) = unsafe {
            let recycles = TSF_DELETE_RECYCLE_IF_POSSIBLE.0.cast_unsigned();
            (
                watcher.PreDeleteItem(recycles, None),
                watcher.PreDeleteItem(0, None),
            )
        };
        assert!(recycles.is_ok());
        assert_eq!(deletes.unwrap_err().code(), E_ABORT);
        let refused = outcome.borrow_mut().take().unwrap().unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::Unsupported);
    }
}
