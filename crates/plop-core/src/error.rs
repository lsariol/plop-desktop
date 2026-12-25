use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use plop_protocol::Id;

use crate::api::Code;
use crate::view::{Problem, ProblemKind};

pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("Server: {message}")]
    Api {
        code: Code,
        message: String,
        retry_after: Option<Duration>,
    },
    #[error("Network: {0}. Check the internet connection; Plop tries again by itself.")]
    Network(String),
    #[error(
        "Server: it answered in a way Plop doesn't understand ({0}). Check the address, and that Plop is up to date."
    )]
    BadAnswer(String),
    #[error(transparent)]
    Protocol(#[from] plop_protocol::Error),
    #[error("Database: {0}. If this keeps happening, restart Plop and check the free disk space.")]
    Database(#[from] rusqlite::Error),
    #[error(
        "Database: it was made by a newer version of Plop (version {found}, this one knows {known}). Update Plop to open it."
    )]
    NewerDatabase { found: i64, known: i64 },
    #[error("Disk: {path}: {}.", disk_words(source))]
    Disk { path: PathBuf, source: io::Error },
    #[error("Credential Manager: {0}. Sign in to Windows again, then restart Plop.")]
    Secrets(String),
    /// Something the person asked for that can't be done.
    #[error("{0}")]
    Refused(String),
    #[error("There's a tag called \"{name}\" already. Merge the two instead?")]
    TagExists { name: String, tag: Id },
    #[error(
        "It was delivered already, so it wasn't sent to the other device. Send it again if that one should have it too."
    )]
    Delivered,
    #[error("Sign in first.")]
    SignedOut,
}

impl Error {
    pub fn disk(path: &Path) -> impl FnOnce(io::Error) -> Self {
        let path = path.to_owned();
        move |source| Self::Disk { path, source }
    }

    pub fn refused(why: impl Into<String>) -> Self {
        Self::Refused(why.into())
    }

    /// The error for the log, which never names the person's files or devices.
    pub fn for_log(&self) -> String {
        match self {
            Self::Disk { source, .. } => format!("Disk: {source}"),
            Self::Refused(_) | Self::TagExists { .. } => "Refused".into(),
            error => error.to_string(),
        }
    }

    pub fn code(&self) -> Option<&Code> {
        match self {
            Self::Api { code, .. } => Some(code),
            _ => None,
        }
    }

    pub fn is(&self, wanted: Code) -> bool {
        self.code() == Some(&wanted)
    }

    /// Whether the same request may work later.
    pub fn is_temporary(&self) -> bool {
        match self {
            Self::Network(_) => true,
            Self::Api { code, .. } => {
                matches!(code, Code::RateLimited | Code::Internal | Code::Unavailable)
            }
            _ => false,
        }
    }
}

/// What's wrong with a file or its drive. Windows' own words may be in another language.
pub(crate) fn disk_words(error: &io::Error) -> String {
    use io::ErrorKind as Kind;
    let code = error.raw_os_error().unwrap_or_default();
    let words = match (error.kind(), code) {
        (Kind::NotFound | Kind::NotADirectory, _) => "it isn't there any more",
        (Kind::PermissionDenied, _) => "Windows doesn't let Plop use it",
        (Kind::StorageFull | Kind::QuotaExceeded, _) => "the drive is full",
        (Kind::ReadOnlyFilesystem, _) => "the drive can only be read",
        (_, 32 | 33) => "another program has it open",
        (Kind::HostUnreachable | Kind::NetworkUnreachable | Kind::NetworkDown, _)
        | (_, 53 | 55 | 59 | 64 | 67 | 121) => "its network drive can't be reached",
        (_, 21 | 1167) => "its drive isn't connected",
        (_, 23 | 1117) => "its drive is damaged there",
        (_, 358..=404) => "it's only in the cloud, and couldn't be downloaded",
        _ => "Windows can't read or write it",
    };
    match code {
        0 => words.into(),
        code => format!("{words} (Windows error {code})"),
    }
}

impl From<Error> for Problem {
    fn from(error: Error) -> Self {
        let kind = match &error {
            Error::Api { code, .. } => ProblemKind::Server(code.as_str().to_owned()),
            Error::Network(_) => ProblemKind::Offline,
            Error::SignedOut => ProblemKind::SignedOut,
            Error::Delivered => ProblemKind::Delivered,
            Error::NewerDatabase { .. } => ProblemKind::TooOld,
            Error::TagExists { tag, .. } => ProblemKind::TagExists(*tag),
            Error::Refused(_) | Error::Protocol(_) | Error::BadAnswer(_) => ProblemKind::Refused,
            Error::Database(_) | Error::Disk { .. } | Error::Secrets(_) => ProblemKind::Local,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}
