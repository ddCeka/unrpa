use std::fmt;
use std::path::PathBuf;

#[derive(Debug)]
pub enum UnRPAError {
    OutputDirectoryNotFound(PathBuf),
    UnknownArchive(String),
    AmbiguousArchive(String),
    ErrorExtractingFile(String),
    PathTraversal(String),
    LoaderRequired(PathBuf),
    IncorrectLoader,
    InvalidArchiveFormat(String),
    Io(std::io::Error),
    Pickle(serde_pickle::Error),
}

impl fmt::Display for UnRPAError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutputDirectoryNotFound(p) => {
                write!(
                    f,
                    "The given output directory ({}) does not exist.",
                    p.display()
                )
            }
            Self::UnknownArchive(h) => {
                write!(
                    f,
                    "Auto-detection failed—unsupported archive version. Header: “{h}”"
                )
            }
            Self::AmbiguousArchive(v) => {
                write!(
                    f,
                    "Auto-detection failed because version is ambiguous: {v}."
                )
            }
            Self::ErrorExtractingFile(detail) => {
                write!(
                    f,
                    "There was an error while trying to extract a file from the archive.\nError Detail: {detail}"
                )
            }
            Self::PathTraversal(p) => {
                write!(f, "Security error: Archive attempted path traversal ({p}).")
            }
            Self::LoaderRequired(p) => {
                write!(
                    f,
                    "Extracting ZiX archives requires “loader.pyo” alongside the archive (expected at “{}”).",
                    p.display()
                )
            }
            Self::IncorrectLoader => {
                write!(
                    f,
                    "The provided “loader.pyo” file does not match the game this archive came from."
                )
            }
            Self::InvalidArchiveFormat(msg) => {
                write!(f, "Failed to parse archive header or index: {msg}")
            }
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Pickle(err) => write!(f, "Pickle deserialization error: {err}"),
        }
    }
}

impl std::error::Error for UnRPAError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Pickle(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for UnRPAError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_pickle::Error> for UnRPAError {
    fn from(err: serde_pickle::Error) -> Self {
        Self::Pickle(err)
    }
}

impl UnRPAError {
    pub fn cli_help(&self) -> Option<&'static str> {
        match self {
            Self::OutputDirectoryNotFound(_) => Some("If you want to create it, use --mkdir."),
            Self::UnknownArchive(_) => Some(
                "You can try using --force to force a specific version rather than relying on auto-detection.",
            ),
            Self::AmbiguousArchive(_) => {
                Some("You can try using --force to force these versions and see what works.")
            }
            Self::ErrorExtractingFile(_) => {
                Some("Use --continue-on-error to extract as much as possible.")
            }
            Self::LoaderRequired(_) => {
                Some("Copy “loader.pyo” from the game's “renpy” directory next to the archive.")
            }
            _ => None,
        }
    }
}
