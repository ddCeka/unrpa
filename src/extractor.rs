use crate::archive::{ArchiveVersion, ArchiveView, ComplexIndexPart, RawIndexPart};
use crate::error::UnRPAError;
use flate2::read::ZlibDecoder;
use rayon::prelude::*;
use serde::de::{self, Deserializer};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, IsTerminal, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Deserializes Python pickle dictionary keys that may be either `bytes` or `str`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ArchiveKey(String);

impl<'de> serde::Deserialize<'de> for ArchiveKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct KeyVisitor;

        impl<'de> de::Visitor<'de> for KeyVisitor {
            type Value = ArchiveKey;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a UTF-8 string or raw byte path")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(ArchiveKey(v.to_owned()))
            }

            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                Ok(ArchiveKey(String::from_utf8_lossy(v).into_owned()))
            }
        }

        deserializer.deserialize_any(KeyVisitor)
    }
}

pub struct UnRPA {
    pub archive_path: PathBuf,
    pub output_dir: PathBuf,
    pub verbosity: u8,
    pub mkdir: bool,
    pub forced_version: Option<ArchiveVersion>,
    pub continue_on_error: bool,
    pub offset_and_key: Option<(u64, u64)>,
    pub jobs: Option<usize>,
    tty: bool,
    log_lock: Mutex<()>,
}

impl UnRPA {
    pub const ERROR: u8 = 0;
    pub const INFO: u8 = 1;
    pub const DEBUG: u8 = 2;

    pub fn new(
        archive_path: PathBuf,
        output_dir: Option<PathBuf>,
        verbosity: u8,
        mkdir: bool,
        forced_version: Option<ArchiveVersion>,
        continue_on_error: bool,
        offset_and_key: Option<(u64, u64)>,
        jobs: Option<usize>,
    ) -> Result<Self, UnRPAError> {
        let base_dir = match output_dir {
            Some(p) => p,
            None => std::env::current_dir()?,
        };

        Ok(Self {
            archive_path,
            output_dir: base_dir,
            verbosity,
            mkdir,
            forced_version,
            continue_on_error,
            offset_and_key,
            jobs,
            tty: std::io::stdout().is_terminal(),
            log_lock: Mutex::new(()),
        })
    }

    pub fn log(&self, level: u8, human_msg: &str, machine_msg: Option<&str>) {
        if self.verbosity > level {
            let msg = if self.tty {
                human_msg
            } else {
                machine_msg.unwrap_or(human_msg)
            };
            let _guard = self.log_lock.lock().unwrap();
            if level == Self::ERROR {
                eprintln!("{msg}");
            } else {
                println!("{msg}");
            }
        }
    }

    /// Detects archive format using extension and header line.
    pub fn detect_version(&self) -> Result<ArchiveVersion, UnRPAError> {
        let ext = self
            .archive_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");

        let file = File::open(&self.archive_path)?;
        let mut reader = BufReader::new(file);
        let mut header = Vec::new();
        reader.read_until(b'\n', &mut header)?;

        let detected: Vec<ArchiveVersion> = ArchiveVersion::ALL
            .iter()
            .copied()
            .filter(|v| v.detect(ext, &header))
            .collect();

        match detected.len() {
            0 => {
                let decoded = String::from_utf8_lossy(&header).trim().to_owned();
                Err(UnRPAError::UnknownArchive(decoded))
            }
            1 => Ok(detected[0]),
            _ => {
                let names: Vec<&str> = detected.iter().map(|v| v.name()).collect();
                Err(UnRPAError::AmbiguousArchive(names.join(", ")))
            }
        }
    }

    /// Reads, decompresses, unpickles, and deobfuscates the RPA index.
    pub fn get_index(
        &self,
        version: &mut ArchiveVersion,
    ) -> Result<BTreeMap<String, Vec<ComplexIndexPart>>, UnRPAError> {
        let mut file = File::open(&self.archive_path)?;
        let (offset, key) = match self.offset_and_key {
            Some((o, k)) => (o, Some(k)),
            None => version.find_offset_and_key(&mut file, &self.archive_path)?,
        };

        file.seek(SeekFrom::Start(offset))?;
        let decoder = ZlibDecoder::new(file);

        // `serde_pickle` only deserializes passive data types (no arbitrary code execution)
        let options = serde_pickle::DeOptions::new().replace_unresolved_globals();
        let raw_index: BTreeMap<ArchiveKey, Vec<RawIndexPart>> =
            serde_pickle::from_reader(decoder, options)?;

        let mut normalized = BTreeMap::new();
        for (ArchiveKey(raw_path), parts) in raw_index {
            let clean_path = raw_path.replace('/', std::path::MAIN_SEPARATOR_STR);
            let mapped_parts = parts
                .into_iter()
                .map(|part| {
                    let (raw_off, raw_len, prefix) = match part {
                        RawIndexPart::Simple(o, l) => (o, l, Vec::new()),
                        RawIndexPart::Complex(o, l, p) => (o, l, p),
                    };
                    match key {
                        Some(k) => ComplexIndexPart {
                            offset: raw_off ^ k,
                            length: raw_len ^ k,
                            prefix,
                        },
                        None => ComplexIndexPart {
                            offset: raw_off,
                            length: raw_len,
                            prefix,
                        },
                    }
                })
                .collect();

            normalized.insert(clean_path, mapped_parts);
        }

        Ok(normalized)
    }

    /// Prevents Zip-Slip path traversal without requiring target files to exist yet.
    fn resolve_safe_output_path(&self, relative_path: &str) -> Result<PathBuf, UnRPAError> {
        let mut resolved = self.output_dir.clone();
        let mut depth: usize = 0;

        for component in Path::new(relative_path).components() {
            match component {
                Component::Normal(part) => {
                    resolved.push(part);
                    depth += 1;
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    if depth == 0 {
                        return Err(UnRPAError::PathTraversal(relative_path.to_owned()));
                    }
                    resolved.pop();
                    depth -= 1;
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(UnRPAError::PathTraversal(relative_path.to_owned()));
                }
            }
        }

        Ok(resolved)
    }

    /// Extracts all files in parallel using Rayon and positioned I/O.
    pub fn extract_files(&self) -> Result<(), UnRPAError> {
        self.log(
            Self::ERROR,
            &format!("Extracting files from {}.", self.archive_path.display()),
            None,
        );

        if self.mkdir {
            fs::create_dir_all(&self.output_dir)?;
        }
        if !self.output_dir.is_dir() {
            return Err(UnRPAError::OutputDirectoryNotFound(self.output_dir.clone()));
        }

        let mut version = match self.forced_version {
            Some(v) => v,
            None => self.detect_version()?,
        };

        let index = self.get_index(&mut version)?;
        let total_files = index.len();
        if total_files == 0 {
            return Ok(());
        }

        // 1. Validate paths and collect unique directories upfront
        let mut tasks = Vec::with_capacity(total_files);
        let mut unique_dirs = BTreeSet::new();

        for (rel_path, parts) in index {
            match self.resolve_safe_output_path(&rel_path) {
                Ok(out_path) => {
                    if out_path == self.output_dir
                        || rel_path.ends_with(['/', '\\'])
                        || out_path.is_dir()
                    {
                        unique_dirs.insert(out_path);
                        continue;
                    }
                    if let Some(parent) = out_path.parent() {
                        unique_dirs.insert(parent.to_path_buf());
                    }
                    tasks.push((rel_path, parts, out_path));
                }
                Err(err) => {
                    if self.continue_on_error {
                        self.log(
                            Self::ERROR,
                            &format!("Error preparing {rel_path}, continuing. Detail: {err}."),
                            None,
                        );
                    } else {
                        return Err(UnRPAError::ErrorExtractingFile(err.to_string()));
                    }
                }
            }
        }

        for dir in unique_dirs {
            self.log(
                Self::DEBUG,
                &format!("Creating directory structure: {}", dir.display()),
                None,
            );
            fs::create_dir_all(&dir)?;
        }

        // 2. Open archive once for lock-free concurrent `read_at` calls across threads
        let shared_archive = Arc::new(File::open(&self.archive_path)?);
        let completed = AtomicUsize::new(0);

        let num_threads = self
            .jobs
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get() + 4)
                    .unwrap_or(4)
                    .min(32)
            })
            .max(1);

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(num_threads)
            .build()
            .map_err(|e| UnRPAError::ErrorExtractingFile(e.to_string()))?;

        // 3. Execute parallel extraction
        pool.install(|| {
            tasks.par_iter().try_for_each(|(rel_path, parts, out_path)| {
                let idx = completed.fetch_add(1, Ordering::Relaxed);
                let pct = (idx as f64 / total_files as f64) * 100.0;
                self.log(Self::INFO, &format!("[{pct:06.2}%] {rel_path}"), Some(rel_path));

                let result = (|| -> Result<(), UnRPAError> {
                    let view = ArchiveView::new(Arc::clone(&shared_archive), parts);
                    let mut out_file = File::create(out_path)?;
                    version.postprocess(view, &mut out_file)?;
                    Ok(())
                })();

                match result {
                    Ok(()) => Ok(()),
                    Err(err) => {
                        if self.continue_on_error {
                            self.log(
                                Self::ERROR,
                                &format!("Error extracting {rel_path}, continuing. Detail: {err}."),
                                None,
                            );
                            Ok(())
                        } else {
                            Err(UnRPAError::ErrorExtractingFile(err.to_string()))
                        }
                    }
                }
            })
        })
    }
}
