mod archive;
mod error;
mod extractors;
mod zix;

use crate::archive::ArchiveVersion;
use crate::error::UnRPAError;
use crate::extractors::UnRPA;
use clap::{ArgAction, Args, CommandFactory, Parser, error::ErrorKind};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process;

#[derive(Parser, Debug)]
#[command(
    name = "unrpa",
    version = "0.1.0",
    about = "Extract files from the RPA archive format (from the Ren'Py Visual Novel Engine)."
)]
struct Cli {
    /// Increase verbosity (default: 1).
    #[arg(short = 'v', long = "verbose", action = ArgAction::Count)]
    verbose: u8,

    /// No non-essential output.
    #[arg(short = 's', long = "silent", conflicts_with = "verbose")]
    silent: bool,

    #[command(flatten)]
    action: ActionArgs,

    /// Extract files to path (default: current directory).
    #[arg(short = 'p', long = "path", value_name = "PATH")]
    path: Option<PathBuf>,

    /// Create missing directories in extraction path.
    #[arg(short = 'm', long = "mkdir")]
    mkdir: bool,

    /// Number of parallel extraction worker threads.
    #[arg(short = 'j', long = "jobs", value_name = "JOBS")]
    jobs: Option<usize>,

    /// Continue extraction on error.
    #[arg(long = "continue-on-error", help_heading = "Advanced Arguments")]
    continue_on_error: bool,

    /// Force archive version: RPA-1.0, RPA-2.0, RPA-3.0, ALT-1.0, ZiX-12A, ZiX-12B, RPA-3.2, RPA-4.0.
    #[arg(short = 'f', long = "force", value_name = "VERSION", help_heading = "Advanced Arguments")]
    version: Option<String>,

    /// Override archive header offset.
    #[arg(short = 'o', long = "offset", value_name = "OFFSET", help_heading = "Advanced Arguments")]
    offset: Option<u64>,

    /// Override archive header key.
    #[arg(short = 'k', long = "key", value_name = "KEY", help_heading = "Advanced Arguments")]
    key: Option<u64>,

    /// Archive(s) to extract.
    #[arg(value_name = "FILENAME", required = true)]
    files: Vec<PathBuf>,
}

#[derive(Args, Debug)]
#[group(multiple = false)]
struct ActionArgs {
    /// List archive contents.
    #[arg(short = 'l', long = "list")]
    list: bool,

    /// List contents as a tree.
    #[arg(short = 't', long = "tree")]
    tree: bool,
}

#[derive(Default)]
struct TreeNode {
    children: BTreeMap<String, TreeNode>,
}

impl TreeNode {
    fn insert(&mut self, path: &str) {
        let mut current = self;
        for part in path.split(['/', '\\']).filter(|p| !p.is_empty()) {
            current = current.children.entry(part.to_owned()).or_default();
        }
    }

    fn print_lines(&self, prefix: &str) {
        let count = self.children.len();
        for (idx, (name, child)) in self.children.iter().enumerate() {
            let is_last = idx + 1 == count;
            if is_last {
                println!("{prefix}└--- {name}");
                child.print_lines(&format!("{prefix}     "));
            } else {
                println!("{prefix}├--- {name}");
                child.print_lines(&format!("{prefix}|    "));
            }
        }
    }
}

fn parse_version(name: &str) -> Option<ArchiveVersion> {
    ArchiveVersion::ALL
        .iter()
        .copied()
        .find(|v| v.name().eq_ignore_ascii_case(name))
}

fn list_files(extractor: &UnRPA) -> Result<(), UnRPAError> {
    extractor.log(
        UnRPA::INFO,
        &format!("Listing files in {}:", extractor.archive_path.display()),
        None,
    );
    let mut version = match extractor.forced_version {
        Some(v) => v,
        None => extractor.detect_version()?,
    };
    let index = extractor.get_index(&mut version)?;
    for path in index.keys() {
        println!("{path}");
    }
    Ok(())
}

fn list_files_tree(extractor: &UnRPA) -> Result<(), UnRPAError> {
    let mut version = match extractor.forced_version {
        Some(v) => v,
        None => extractor.detect_version()?,
    };
    let index = extractor.get_index(&mut version)?;
    let mut root = TreeNode::default();
    for path in index.keys() {
        root.insert(path);
    }

    println!("{}", extractor.archive_path.display());
    root.print_lines("");
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    let mut cmd = Cli::command();

    let verbosity = if cli.silent { 0 } else { 1 + cli.verbose };

    let forced_version = if let Some(ref v_str) = cli.version {
        match parse_version(v_str) {
            Some(v) => Some(v),
            None => {
                let valid: Vec<&str> = ArchiveVersion::ALL.iter().map(|v| v.name()).collect();
                cmd.error(
                    ErrorKind::InvalidValue,
                    format!("Unrecognised version. Must be one of: {}.", valid.join(", ")),
                )
                .exit();
            }
        }
    } else {
        None
    };

    let offset_and_key = match (cli.offset, cli.key) {
        (Some(o), Some(k)) => Some((o, k)),
        (None, None) => None,
        _ => {
            cmd.error(
                ErrorKind::ArgumentConflict,
                "If you set --key or --offset, you must set both.",
            )
            .exit();
        }
    };

    let is_listing = cli.action.list || cli.action.tree;
    if is_listing && cli.path.is_some() {
        cmd.error(
            ErrorKind::ArgumentConflict,
            "Option --path: only valid when extracting.",
        )
        .exit();
    }
    if cli.mkdir && cli.path.is_none() {
        cmd.error(
            ErrorKind::ArgumentConflict,
            "Option --mkdir: only valid when --path is set.",
        )
        .exit();
    }
    if !cli.mkdir {
        if let Some(ref p) = cli.path {
            if !p.is_dir() {
                cmd.error(
                    ErrorKind::InvalidValue,
                    format!("No such directory: “{}”. Use --mkdir to create it.", p.display()),
                )
                .exit();
            }
        }
    }

    for filename in &cli.files {
        if !filename.is_file() {
            cmd.error(
                ErrorKind::InvalidValue,
                format!("No such file: “{}”.", filename.display()),
            )
            .exit();
        }

        let result = (|| -> Result<(), UnRPAError> {
            let extractor = UnRPA::new(
                filename.clone(),
                cli.path.clone(),
                verbosity,
                cli.mkdir,
                forced_version,
                cli.continue_on_error,
                offset_and_key,
                cli.jobs,
            )?;

            if cli.action.list {
                list_files(&extractor)
            } else if cli.action.tree {
                list_files_tree(&extractor)
            } else {
                extractor.extract_files()
            }
        })();

        if let Err(error) = result {
            let help_msg = error
                .cli_help()
                .map(|h| format!("\n{h}"))
                .unwrap_or_default();
            eprintln!("\n\x1b[31m{error}{help_msg}\x1b[0m");
            process::exit(1);
        }
    }
}
