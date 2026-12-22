//! Plop updating itself with Velopack: downloaded in the background, installed when it's in
//! nobody's way.

use std::sync::Arc;
use std::time::Duration;

use velopack::sources::{FileSource, HttpSource, UpdateSource};
use velopack::{UpdateCheck, UpdateInfo, UpdateManager};

const FEED: &str = "https://plop.mobasity.com/updates";
/// A folder or an address to use instead, for tests.
const FEED_OVERRIDE: &str = "PLOP_UPDATE_SOURCE";
/// How long the PC must be unused before an update is installed by itself.
const UNUSED: Duration = Duration::from_secs(5 * 60);

pub const FIRST_CHECK: Duration = Duration::from_secs(60);
const NEXT_CHECK: Duration = Duration::from_secs(6 * 3600);
const AFTER_A_FAILURE: Duration = Duration::from_secs(3600);

#[derive(Clone, Default)]
pub enum Update {
    /// A copy that wasn't installed, such as a development build.
    #[default]
    NotInstalled,
    NotCheckedYet,
    Checking,
    UpToDate,
    /// Downloaded, and installed at the next good moment.
    Ready(Ready),
    Failed(String),
}

#[derive(Clone)]
pub struct Ready {
    pub version: String,
    /// None in the demo.
    package: Option<Arc<(UpdateManager, UpdateInfo)>>,
}

impl Ready {
    #[cfg(debug_assertions)]
    pub fn pretend(version: &str) -> Self {
        Self {
            version: version.to_owned(),
            package: None,
        }
    }

    /// Ends this process, installs the update and starts the new version. It returns only if
    /// that didn't work.
    pub fn install(&self, arguments: &[&str]) -> String {
        let Some(package) = &self.package else {
            return "Updates: this is a demo, so there's nothing to install.".to_owned();
        };
        let (manager, info) = &**package;
        match manager.apply_updates_and_restart_with_args(&info.TargetFullRelease, arguments) {
            Ok(()) => {
                "Updates: the installer didn't start. Quit Plop and open it again.".to_owned()
            }
            Err(e) => {
                format!("Updates: the installer didn't start ({e}). Quit Plop and open it again.")
            }
        }
    }
}

impl Update {
    pub fn words(&self) -> String {
        match self {
            Self::NotInstalled => "This copy doesn't update itself.".to_owned(),
            Self::NotCheckedYet => "Plop updates itself.".to_owned(),
            Self::Checking => "Looking for a new version…".to_owned(),
            Self::UpToDate => "This is the newest version.".to_owned(),
            Self::Ready(ready) => format!(
                "Version {} is ready. Plop installs it when you're not using this PC.",
                ready.version
            ),
            Self::Failed(why) => why.clone(),
        }
    }

    pub fn next_check(&self) -> Duration {
        match self {
            Self::Failed(_) => AFTER_A_FAILURE,
            _ => NEXT_CHECK,
        }
    }
}

/// Whether an update may be installed without asking.
pub fn is_good_moment(transferring: bool, window_open: bool, unused: Duration) -> bool {
    !transferring && !window_open && unused >= UNUSED
}

fn source() -> (Box<dyn UpdateSource>, String) {
    let other = std::env::var(FEED_OVERRIDE).unwrap_or_default();
    let address = other.trim();
    if address.is_empty() {
        (Box::new(HttpSource::new(FEED)), FEED.to_owned())
    } else if address.starts_with("http://") || address.starts_with("https://") {
        (Box::new(HttpSource::new(address)), address.to_owned())
    } else {
        (Box::new(FileSource::new(address)), address.to_owned())
    }
}

/// Looks for a newer version and downloads it. It takes a while: run it in the background.
pub fn check() -> Update {
    let (source, address) = source();
    // Velopack only finds its files beside an installed copy.
    let Ok(manager) = UpdateManager::new_boxed(source, None, None) else {
        return Update::NotInstalled;
    };
    let info = match manager.check_for_updates() {
        Ok(UpdateCheck::UpdateAvailable(info)) => *info,
        Ok(UpdateCheck::NoUpdateAvailable | UpdateCheck::RemoteIsEmpty) => return Update::UpToDate,
        Err(e) => {
            tracing::warn!(err = %e, address, "couldn't look for an update");
            return Update::Failed(
                "Plop couldn't look for a new version. It tries again later.".to_owned(),
            );
        }
    };
    let version = info.TargetFullRelease.Version.clone();
    if let Err(e) = manager.download_updates(&info, None) {
        tracing::warn!(err = %e, version, "couldn't download an update");
        return Update::Failed(format!(
            "Plop couldn't download version {version}. It tries again later."
        ));
    }
    tracing::info!(version, "an update is ready");
    Update::Ready(Ready {
        version,
        package: Some(Arc::new((manager, info))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_wait_until_they_disturb_nobody() {
        let long = Duration::from_secs(3600);
        assert!(is_good_moment(false, false, long));
        assert!(!is_good_moment(true, false, long));
        assert!(!is_good_moment(false, true, long));
        assert!(!is_good_moment(false, false, Duration::from_secs(20)));
    }

    #[test]
    fn a_failed_check_is_repeated_sooner() {
        assert!(Update::Failed(String::new()).next_check() < Update::UpToDate.next_check());
    }
}
