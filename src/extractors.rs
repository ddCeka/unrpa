use crate::archive::{ArchiveVersion, ArchiveView, ComplexIndexPart};
use crate::error::UnRPAError;
use flate2::read::ZlibDecoder;
use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use serde_pickle::{DeOptions, HashableValue, Value as PickleValue};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, IsTerminal, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    pub output_dir: Option<PathBuf>,
    pub verbosity: u8,
    pub mkdir: bool,
    pub forced_version: Option<ArchiveVersion>,
    pub continue_on_error: bool,
    pub offset_and_key: Option<(u64, u64)>,
    pub jobs: Option<usize>,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            output_dir: None,
            verbosity: 1,
            mkdir: false,
            forced_version: None,
            continue_on_error: false,
            offset_and_key: None,
            jobs: None,
        }
    }
}

fn pickle_value_to_u64(val: &PickleValue) -> Result<u64, UnRPAError> {
    match val {
        PickleValue::I64(n) => u64::try_from(*n)
            .map_err(|_| UnRPAError::InvalidArchiveFormat("Negative integer in index".into())),
        PickleValue::Int(big) => big
            .to_str_radix(10)
            .parse::<u64>()
            .map_err(|_| UnRPAError::InvalidArchiveFormat("Index integer out of u64 range".into())),
        _ => Err(UnRPAError::InvalidArchiveFormat(
            "Expected integer in index tuple".into(),
        )),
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

    pub fn new(archive_path: PathBuf, opts: ExtractOptions) -> Result<Self, UnRPAError> {
        let base_dir = match opts.output_dir {
            Some(p) => p,
            None => std::env::current_dir()?,
        };

        Ok(Self {
            archive_path,
            output_dir: base_dir,
            verbosity: opts.verbosity,
            mkdir: opts.mkdir,
            forced_version: opts.forced_version,
            continue_on_error: opts.continue_on_error,
            offset_and_key: opts.offset_and_key,
            jobs: opts.jobs,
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
                if ArchiveVersion::looks_like_rpa3(&header) {
                    let magic = String::from_utf8_lossy(&header)
                        .split_whitespace()
                        .next()
                        .unwrap_or("unknown")
                        .to_owned();
                    self.log(
                        Self::ERROR,
                        &format!(
                            "Unknown header “{magic}” matches RPA-3.0 layout; falling back to RPA-3.0."
                        ),
                        None,
                    );
                    Ok(ArchiveVersion::Rpa3)
                } else {
                    let decoded = String::from_utf8_lossy(&header).trim().to_owned();
                    Err(UnRPAError::UnknownArchive(decoded))
                }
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
            Some((o, k)) => {
                if let ArchiveVersion::Zix12B { details } = version {
                    let (_, amount) = crate::zix::inspect_zix_loader(&self.archive_path, true)?;
                    let read_len = amount.ok_or(UnRPAError::IncorrectLoader)?;
                    *details = Some((k, read_len));
                }
                (o, Some(k))
            }
            None => version.find_offset_and_key(&mut file, &self.archive_path)?,
        };

        file.seek(SeekFrom::Start(offset))?;
        let decoder = ZlibDecoder::new(file);

        // `value_from_reader` avoids arbitrary code execution and preserves arbitrary-precision `BigInt`s
        // needed when 64-bit XOR keys set the sign bit (`>= 2^63`).
        let options = DeOptions::new().replace_unresolved_globals();
        let root = serde_pickle::value_from_reader(decoder, options)?;

        let dict = match root {
            PickleValue::Dict(d) => d,
            _ => {
                return Err(UnRPAError::InvalidArchiveFormat(
                    "Expected dict index".into(),
                ));
            }
        };

        let mut normalized = BTreeMap::new();
        for (k_val, v_val) in dict {
            let raw_path = match k_val {
                HashableValue::String(s) => s,
                HashableValue::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                _ => continue,
            };
            let clean_path = raw_path.replace('/', std::path::MAIN_SEPARATOR_STR);

            let entries = match v_val {
                PickleValue::List(l) | PickleValue::Tuple(l) => l,
                _ => {
                    return Err(UnRPAError::InvalidArchiveFormat(
                        "Expected entry list".into(),
                    ));
                }
            };

            let mut mapped_parts = Vec::with_capacity(entries.len());
            for entry in entries {
                let tuple = match entry {
                    PickleValue::Tuple(t) | PickleValue::List(t) => t,
                    _ => {
                        return Err(UnRPAError::InvalidArchiveFormat(
                            "Expected segment tuple".into(),
                        ));
                    }
                };
                if tuple.len() < 2 {
                    return Err(UnRPAError::InvalidArchiveFormat(
                        "Segment tuple too short".into(),
                    ));
                }

                let raw_off = pickle_value_to_u64(&tuple[0])?;
                let raw_len = pickle_value_to_u64(&tuple[1])?;
                let prefix = match tuple.get(2) {
                    Some(PickleValue::Bytes(b)) => b.clone(),
                    Some(PickleValue::String(s)) => s.as_bytes().to_vec(),
                    _ => Vec::new(),
                };

                let (offset, length) = match key {
                    Some(k) => (raw_off ^ k, raw_len ^ k),
                    None => (raw_off, raw_len),
                };

                mapped_parts.push(ComplexIndexPart {
                    offset,
                    length,
                    prefix,
                });
            }

            normalized.insert(clean_path, mapped_parts);
        }

        Ok(normalized)
    }

    /// Prevents Zip-Slip path traversal without requiring target files to exist on disk yet.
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

        let data_path = version.data_path(&self.archive_path);
        let shared_archive = Arc::new(File::open(&data_path)?);
        let use_progress_bar = self.tty && self.verbosity == Self::INFO;

        let pb = if use_progress_bar {
            let bar = ProgressBar::new(tasks.len() as u64);
            let style = ProgressStyle::with_template(
                "[{elapsed_precise}] [{bar:32.cyan/blue}] {pos}/{len} {wide_msg}",
            )
            .unwrap_or_else(|_| ProgressStyle::default_bar())
            .progress_chars("=> ");
            bar.set_style(style);
            Some(bar)
        } else {
            None
        };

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

        let extract_result = pool.install(|| {
            tasks
                .into_par_iter()
                .try_for_each(|(rel_path, parts, out_path)| {
                    if let Some(ref bar) = pb {
                        bar.set_message(rel_path.clone());
                    } else {
                        self.log(Self::INFO, &rel_path, Some(&rel_path));
                    }

                    let result = (|| -> Result<(), UnRPAError> {
                        let view = ArchiveView::new(Arc::clone(&shared_archive), parts);
                        let out_file = File::create(&out_path)?;
                        let mut writer = std::io::BufWriter::new(out_file);
                        version.postprocess(view, &mut writer)?;
                        std::io::Write::flush(&mut writer)?;
                        Ok(())
                    })();

                    if let Some(ref bar) = pb {
                        bar.inc(1);
                    }

                    match result {
                        Ok(()) => Ok(()),
                        Err(err) => {
                            if self.continue_on_error {
                                let msg = format!(
                                    "Error extracting {rel_path}, continuing. Detail: {err}."
                                );
                                if let Some(ref bar) = pb {
                                    bar.println(msg);
                                } else {
                                    self.log(Self::ERROR, &msg, None);
                                }
                                Ok(())
                            } else {
                                Err(UnRPAError::ErrorExtractingFile(err.to_string()))
                            }
                        }
                    }
                })
        });

        if let Some(bar) = pb {
            bar.finish_and_clear();
        }

        extract_result
    }
}
