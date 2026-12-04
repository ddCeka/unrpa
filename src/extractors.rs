use crate::archive::{ArchiveVersion, ArchiveView, ComplexIndexPart};
use crate::error::UnRPAError;
use flate2::read::ZlibDecoder;
use rayon::prelude::*;
use serde_pickle::{HashableValue, Value as PickleValue};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, IsTerminal, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn pickle_value_to_u64(val: &PickleValue) -> Result<u64, UnRPAError> {
    match val {
        PickleValue::I64(n) => u64::try_from(*n)
            .map_err(|_| UnRPAError::InvalidArchiveFormat("Negative offset or length in index".into())),
        PickleValue::Int(big) => big
            .to_str_radix(10)
            .parse::<u64>()
            .map_err(|_| UnRPAError::InvalidArchiveFormat("Index integer out of u64 range".into())),
        _ => Err(UnRPAError::InvalidArchiveFormat(
            "Expected integer in RPA index entry".into(),
        )),
    }
}

fn pickle_value_to_bytes(val: &PickleValue) -> Result<Vec<u8>, UnRPAError> {
    match val {
        PickleValue::Bytes(b) => Ok(b.clone()),
        PickleValue::String(s) => Ok(s.as_bytes().to_vec()),
        _ => Err(UnRPAError::InvalidArchiveFormat(
            "Expected bytes or string prefix in RPA index entry".into(),
        )),
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExtractOptions {
    pub output_dir: Option<PathBuf>,
    pub verbosity: u8,
    pub mkdir: bool,
    pub forced_version: Option<ArchiveVersion>,
    pub continue_on_error: bool,
    pub offset_and_key: Option<(u64, u64)>,
    pub jobs: Option<usize>,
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

    pub fn new(archive_path: PathBuf, options: ExtractOptions) -> Result<Self, UnRPAError> {
        let base_dir = match options.output_dir {
            Some(p) => p,
            None => std::env::current_dir()?,
        };

        Ok(Self {
            archive_path,
            output_dir: base_dir,
            verbosity: options.verbosity,
            mkdir: options.mkdir,
            forced_version: options.forced_version,
            continue_on_error: options.continue_on_error,
            offset_and_key: options.offset_and_key,
            jobs: options.jobs,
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

        // `value_from_reader` parses passive values without executing pickle globals and preserves >63-bit BigInts.
        let options = serde_pickle::DeOptions::new().replace_unresolved_globals();
        let root_val = serde_pickle::value_from_reader(decoder, options)?;

        let dict = match root_val {
            PickleValue::Dict(d) => d,
            _ => {
                return Err(UnRPAError::InvalidArchiveFormat(
                    "Top-level RPA index is not a dictionary".into(),
                ))
            }
        };

        let mut normalized = BTreeMap::new();
        for (k_val, v_val) in dict {
            let raw_path = match k_val {
                HashableValue::String(s) => s,
                HashableValue::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                _ => {
                    return Err(UnRPAError::InvalidArchiveFormat(
                        "Non-string/bytes key in RPA index".into(),
                    ))
                }
            };
            let clean_path = raw_path.replace('/', std::path::MAIN_SEPARATOR_STR);

            let entries = match v_val {
                PickleValue::List(l) | PickleValue::Tuple(l) => l,
                _ => {
                    return Err(UnRPAError::InvalidArchiveFormat(
                        "RPA index value is not a sequence".into(),
                    ))
                }
            };

            let mut mapped_parts = Vec::with_capacity(entries.len());
            for entry in entries {
                let tuple = match entry {
                    PickleValue::Tuple(t) | PickleValue::List(t) => t,
                    _ => {
                        return Err(UnRPAError::InvalidArchiveFormat(
                            "RPA index part is not a tuple".into(),
                        ))
                    }
                };

                let (raw_off, raw_len, prefix) = match tuple.as_slice() {
                    [off, len] => (pickle_value_to_u64(off)?, pickle_value_to_u64(len)?, Vec::new()),
                    [off, len, pre] => (
                        pickle_value_to_u64(off)?,
                        pickle_value_to_u64(len)?,
                        pickle_value_to_bytes(pre)?,
                    ),
                    _ => {
                        return Err(UnRPAError::InvalidArchiveFormat(
                            "RPA index tuple must have 2 or 3 elements".into(),
                        ))
                    }
                };

                let part = match key {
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
                };
                mapped_parts.push(part);
            }

            normalized.insert(clean_path, mapped_parts);
        }

        Ok(normalized)
    }

    /// Lexical Zip-Slip check that works before target files exist on disk.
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

        // Single shared `File` with `read_at` avoids opening duplicate handles or locking per read.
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
