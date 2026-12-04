use clap::{ArgAction, Parser};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process;
use unrpa::archive::ArchiveVersion;
use unrpa::error::UnRPAError;
use unrpa::extractors::{ExtractOptions, UnRPA};

#[derive(Parser, Debug)]
#[command(
    name = "unrpa",
    version = "0.1.0",
    about = "Extract files from the RPA archive format (from the Ren'Py Visual Novel Engine)."
)]
struct Cli {
    #[arg(short = 'v', long = "verbose", action = ArgAction::Count, default_value_t = 1, help = "increase verbosity (default: 1).")]
    verbose: u8,

    #[arg(short = 's', long = "silent", action = ArgAction::SetTrue, conflicts_with = "verbose", help = "no non-essential output.")]
    silent: bool,

    #[arg(short = 'l', long = "list", action = ArgAction::SetTrue, conflicts_with = "tree", help = "list archive contents.")]
    list: bool,

    #[arg(short = 't', long = "tree", action = ArgAction::SetTrue, conflicts_with = "list", help = "list contents as a tree.")]
    tree: bool,

    #[arg(short = 'p', long = "path", value_name = "PATH", help = "extract files to path (default: current directory).")]
    path: Option<PathBuf>,

    #[arg(short = 'm', long = "mkdir", action = ArgAction::SetTrue, help = "create missing directories in extraction path.")]
    mkdir: bool,

    #[arg(short = 'j', long = "jobs", value_name = "JOBS", help = "number of parallel extraction worker threads.")]
    jobs: Option<usize>,

    #[arg(long = "continue-on-error", action = ArgAction::SetTrue, help_heading = "Advanced Options", help = "continue extraction on error.")]
    continue_on_error: bool,

    #[arg(short = 'f', long = "force", value_name = "VERSION", help_heading = "Advanced Options", help = "force archive version (RPA-1.0, RPA-2.0, RPA-3.0, ALT-1.0, ZiX-12A, ZiX-12B, RPA-3.2, RPA-4.0).")]
    force: Option<String>,

    #[arg(short = 'o', long = "offset", value_name = "OFFSET", help_heading = "Advanced Options", help = "override archive header offset.")]
    offset: Option<u64>,

    #[arg(short = 'k', long = "key", value_name = "KEY", help_heading = "Advanced Options", help = "override archive header key.")]
    key: Option<u64>,

    #[arg(value_name = "FILENAME", required = true, help = "archive(s) to extract.")]
    files: Vec<PathBuf>,
}

struct TreeNode {
    children: BTreeMap<String, TreeNode>,
}

impl TreeNode {
    fn new() -> Self {
        Self {
            children: BTreeMap::new(),
        }
    }

    fn insert(&mut self, parts: &[String]) {
        if let Some((first, rest)) = parts.split_first() {
            self.children
                .entry(first.clone())
                .or_insert_with(TreeNode::new)
                .insert(rest);
        }
    }

    fn print(&self, prefix: &str) {
        let len = self.children.len();
        for (idx, (name, child)) in self.children.iter().enumerate() {
            let is_last = idx + 1 == len;
            if is_last {
                println!("{prefix}└--- {name}");
                child.print(&format!("{prefix}     "));
            } else {
                println!("{prefix}├--- {name}");
                child.print(&format!("{prefix}|    "));
            }
        }
    }
}

fn parse_forced_version(raw: &str) -> Option<ArchiveVersion> {
    ArchiveVersion::ALL
        .iter()
        .copied()
        .find(|v| v.name().eq_ignore_ascii_case(raw))
}

fn cli_error(msg: &str) -> ! {
    eprintln!("unrpa: error: {msg}");
    process::exit(2);
}

fn main() {
    let cli = Cli::parse();
    let verbosity = if cli.silent { 0 } else { cli.verbose };

    let forced_version = match cli.force {
        Some(ref v_str) => match parse_forced_version(v_str) {
            Some(v) => Some(v),
            None => {
                let valid: Vec<&str> = ArchiveVersion::ALL.iter().map(|v| v.name()).collect();
                cli_error(&format!(
                    "Unrecognised version. Must be one of: {}",
                    valid.join(", ")
                ));
            }
        },
        None => None,
    };

    let offset_and_key = match (cli.offset, cli.key) {
        (Some(o), Some(k)) => Some((o, k)),
        (None, None) => None,
        _ => cli_error("If you set --key or --offset, you must set both."),
    };

    if (cli.list || cli.tree) && cli.path.is_some() {
        cli_error("Option --path: only valid when extracting.");
    }
    if cli.mkdir && cli.path.is_none() {
        cli_error("Option --mkdir: only valid when --path is set.");
    }
    if !cli.mkdir
        && let Some(ref p) = cli.path
        && !p.is_dir()
    {
        cli_error(&format!(
            "No such directory: “{}”. Use --mkdir to create it.",
            p.display()
        ));
    }

    for file_path in &cli.files {
        if !file_path.is_file() {
            cli_error(&format!("No such file: “{}”.", file_path.display()));
        }

        let options = ExtractOptions {
            output_dir: cli.path.clone(),
            verbosity,
            mkdir: cli.mkdir,
            forced_version,
            continue_on_error: cli.continue_on_error,
            offset_and_key,
            jobs: cli.jobs,
        };

        let run = || -> Result<(), UnRPAError> {
            let extractor = UnRPA::new(file_path.clone(), options)?;

            if cli.list {
                extractor.log(
                    UnRPA::INFO,
                    &format!("Listing files in {}:", file_path.display()),
                    None,
                );
                let mut version = match forced_version {
                    Some(v) => v,
                    None => extractor.detect_version()?,
                };
                let index = extractor.get_index(&mut version)?;
                for path in index.keys() {
                    println!("{path}");
                }
            } else if cli.tree {
                println!("{}", file_path.display());
                let mut version = match forced_version {
                    Some(v) => v,
                    None => extractor.detect_version()?,
                };
                let index = extractor.get_index(&mut version)?;
                let mut root = TreeNode::new();
                for path in index.keys() {
                    let parts: Vec<String> = Path::new(path)
                        .components()
                        .filter_map(|c| match c {
                            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                            _ => None,
                        })
                        .collect();
                    root.insert(&parts);
                }
                root.print("");
            } else {
                extractor.extract_files()?;
            }

            Ok(())
        };

        if let Err(err) = run() {
            let help_msg = err
                .cli_help()
                .map(|h| format!("\n{h}"))
                .unwrap_or_default();
            eprintln!("\n\x1b[31m{err}{help_msg}\x1b[0m");
            process::exit(1);
        }
    }
}
