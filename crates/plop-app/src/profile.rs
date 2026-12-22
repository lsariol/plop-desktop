//! Who this copy of Plop is to Windows, and where it keeps things. A development copy shares
//! nothing with an installed one.

use std::env;
use std::io;
use std::path::{Path, PathBuf};

use plop_os::startup;
use plop_os::toast::Sender;

const SERVER: &str = "https://plop.mobasity.com";
/// Makes any copy, even an installed one, a development copy that keeps everything in this folder.
/// Without it, only debug builds are development copies.
const DEV_FOLDER: &str = "PLOP_DEV_FOLDER";
/// The server a development copy suggests.
const DEV_SERVER: &str = "PLOP_DEV_SERVER";
/// Where a development copy pretends to be started with Windows.
const DEV_REGISTRY: &str = r"Software\Plop development";

#[derive(Clone, Debug)]
pub struct Profile {
    pub is_dev: bool,
    pub name: &'static str,
    /// Names the mutex and the pipe.
    pub instance: &'static str,
    pub sender: Sender,
    /// The name its secrets have in Credential Manager.
    pub credentials: &'static str,
    /// The database, logs and unfinished files.
    pub data: PathBuf,
    pub settings: PathBuf,
    pub received: PathBuf,
    pub server: String,
    /// Starts Velopack's launcher, which stays in place through updates.
    pub startup: startup::Entry,
}

impl Profile {
    pub fn find() -> io::Result<Self> {
        let folder = env::var_os(DEV_FOLDER)
            .filter(|folder| !folder.is_empty())
            .map(PathBuf::from);
        Self::of(env::current_exe()?, folder, cfg!(debug_assertions))
    }

    fn of(exe: PathBuf, dev_folder: Option<PathBuf>, is_debug: bool) -> io::Result<Self> {
        match dev_folder {
            Some(folder) => Ok(Self::development(folder, exe)),
            None if is_debug => Ok(Self::development(repository(&exe).join(".dev/run"), exe)),
            None => Self::installed(exe),
        }
    }

    fn installed(exe: PathBuf) -> io::Result<Self> {
        let base = |name: &str| {
            env::var_os(name)
                .map(PathBuf::from)
                .ok_or_else(|| io::Error::other(format!("Windows didn't say where {name} is.")))
        };
        let launcher = install_folder(&exe)
            .map(|folder| folder.join("Plop.exe"))
            .filter(|launcher| launcher.exists())
            .unwrap_or(exe);
        // A guess is better than not starting: the person may have chosen another folder anyway.
        let documents = match plop_os::documents_folder() {
            Ok(folder) => folder,
            Err(_) => base("USERPROFILE")?.join("Documents"),
        };
        Ok(Self {
            is_dev: false,
            name: "Plop",
            instance: "Plop",
            sender: Sender {
                id: "velopack.Plop".into(),
                class: 0x763CA0D5_2F8E_4C6A_8AA5_9C4FF1311B03,
            },
            credentials: "Plop",
            data: base("LOCALAPPDATA")?.join("Plop"),
            settings: base("APPDATA")?.join("Plop"),
            received: documents.join("Plop"),
            server: SERVER.to_owned(),
            startup: startup::Entry::new("Plop", launcher),
        })
    }

    fn development(folder: PathBuf, exe: PathBuf) -> Self {
        Self {
            is_dev: true,
            name: "Plop development",
            instance: "Plop-development",
            sender: Sender {
                id: "velopack.Plop.Development".into(),
                class: 0x3BE7055A_FB2E_409A_A9E2_806FAAD976C9,
            },
            credentials: "Plop development",
            data: folder.join("data"),
            settings: folder.join("settings"),
            received: folder.join("received"),
            // Where the fake server listens.
            server: env::var(DEV_SERVER).unwrap_or_else(|_| "http://127.0.0.1:8787".to_owned()),
            startup: startup::Entry::pretend("Plop", exe, DEV_REGISTRY),
        }
    }

    pub fn logs(&self) -> PathBuf {
        self.data.join("logs")
    }

    /// Folders received files can't go to.
    pub fn own_folders(&self) -> Vec<PathBuf> {
        let mut own = vec![self.data.clone(), self.settings.clone()];
        if let Some(folder) = env::current_exe().ok().as_deref().and_then(install_folder) {
            own.push(folder);
        }
        own
    }

    /// Takes this copy out of the registry.
    pub fn unregister(&self) {
        self.sender.unregister();
        if let Err(e) = self.startup.turn_off() {
            tracing::warn!(err = %e, "the startup entry couldn't be removed");
        }
    }
}

/// The folder Velopack installed into, where the program is in `current`.
fn install_folder(exe: &Path) -> Option<PathBuf> {
    let current = exe.parent()?;
    (current.file_name()? == "current").then(|| current.parent().map(Path::to_owned))?
}

/// The folder of the repository a development build is in, or else the program's own folder.
fn repository(exe: &Path) -> PathBuf {
    let mut folders = exe.ancestors().skip(1);
    folders
        .find(|folder| folder.join("Cargo.lock").exists())
        .or(exe.parent())
        .unwrap_or(exe)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_that_isnt_installed_shares_nothing_with_one_that_is() {
        let dev = Profile::find().unwrap();
        assert!(dev.is_dev);
        assert!(dev.data.to_string_lossy().contains(".dev"), "{dev:?}");
        let real = Profile::installed(r"C:\Plop\plop.exe".into()).unwrap();
        assert_ne!(dev.instance, real.instance);
        assert_ne!(dev.sender.id, real.sender.id);
        assert_ne!(dev.sender.class, real.sender.class);
        assert_ne!(dev.credentials, real.credentials);
        for folder in [&dev.data, &dev.settings, &dev.received] {
            assert!(![&real.data, &real.settings, &real.received].contains(&folder));
        }
    }

    #[test]
    fn a_release_is_a_development_copy_only_when_told_so() {
        // As if a part of the installation, such as Update.exe, was gone.
        let exe = PathBuf::from(r"C:\Apps\Plop\current\plop.exe");
        let is_dev = |folder: Option<&str>, is_debug| {
            let folder = folder.map(PathBuf::from);
            Profile::of(exe.clone(), folder, is_debug).unwrap().is_dev
        };
        assert!(!is_dev(None, false));
        assert!(is_dev(Some(r"C:\Try"), false));
        assert!(is_dev(None, true));
        assert_eq!(
            install_folder(&exe).as_deref(),
            Some(Path::new(r"C:\Apps\Plop"))
        );
    }
}
