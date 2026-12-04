use std::path::PathBuf;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum UnRPAError {
    #[error("The given output directory ({0}) does not exist.")]
    OutputDirectoryNotFound(PathBuf),

    #[error("Auto-detection failed—unsupported archive version. Header: “{0}”")]
    UnknownArchive(String),

    #[error("Auto-detection failed because version is ambiguous: {0}.")]
    AmbiguousArchive(String),

    #[error("There was an error while trying to extract a file from the archive.\nError Detail: {0}")]
    ErrorExtractingFile(String),

    #[error("Security error: Archive attempted path traversal ({0}).")]
    PathTraversal(String),

    #[error("Extracting ZiX archives requires “loader.pyo” alongside the archive (expected at “{0}”).")]
    LoaderRequired(PathBuf),

    #[error("The provided “loader.pyo” file does not match the game this archive came from.")]
    IncorrectLoader,

    #[error("Failed to parse archive header or index: {0}")]
    InvalidArchiveFormat(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Pickle deserialization error: {0}")]
    Pickle(#[from] serde_pickle::Error),
}

impl UnRPAError {
    /// Mirrors `cmd_line_help` from the Python exception classes.
    pub fn cli_help(&self) -> Option<&'static str> {
        match self {
            Self::OutputDirectoryNotFound(_) => Some("If you want to create it, use --mkdir."),
            Self::UnknownArchive(_) => {
                Some("You can try using --force to force a specific version rather than relying on auto-detection.")
            }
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
