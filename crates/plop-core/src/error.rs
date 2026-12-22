use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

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
    #[error("Disk: {path}: {source}")]
    Disk { path: PathBuf, source: io::Error },
    #[error("Credential Manager: {0}. Sign in to Windows again, then restart Plop.")]
    Secrets(String),
    /// Something the person asked for that can't be done.
    #[error("{0}")]
    Refused(String),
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

impl From<Error> for Problem {
    fn from(error: Error) -> Self {
        let kind = match &error {
            Error::Api { code, .. } => ProblemKind::Server(code.as_str().to_owned()),
            Error::Network(_) => ProblemKind::Offline,
            Error::SignedOut => ProblemKind::SignedOut,
            Error::NewerDatabase { .. } => ProblemKind::TooOld,
            Error::Refused(_) | Error::Protocol(_) | Error::BadAnswer(_) => ProblemKind::Refused,
            Error::Database(_) | Error::Disk { .. } | Error::Secrets(_) => ProblemKind::Local,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}
