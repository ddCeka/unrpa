use clap::{ArgAction, ArgGroup, Parser};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process;
use unrpa::archive::ArchiveVersion;
use unrpa::error::UnRPAError;
use unrpa::extractors::UnRPA;

#[derive(Parser, Debug)]
#[command(
    name = "unrpa",
    version = "0.1.0",
    about = "Extract files from the RPA archive format (from the Ren'Py Visual Novel Engine)."
)]
#[command(group(
    ArgGroup::new("action")
        .args(["list", "tree"])
        .multiple(false)
))]
struct Cli {
    #[arg(short = 'v', long = "verbose", action = ArgAction::Count)]
    verbose: u8,

    #[arg(short = 's', long = "silent")]
    silent: bool,

    #[arg(short = 'l', long = "list")]
    list: bool,

    #[arg(short = 't', long = "tree")]
    tree: bool,

    #[arg(short = 'p', long = "path")]
    path: Option<PathBuf>,

    #[arg(short = 'm', long = "mkdir")]
    mkdir: bool,

    #[arg(short = 'j', long = "jobs")]
    jobs: Option<usize>,

    #[arg(long = "continue-on-error", help_heading = "Advanced Arguments")]
    continue_on_error: bool,

    #[arg(
        short = 'f',
        long = "force",
        value_name = "VERSION",
        help_heading = "Advanced Arguments",
        help = "Force archive version: RPA-1.0, RPA-2.0, RPA-3.0, ALT-1.0, ZiX-12A, ZiX-12B, RPA-3.2, RPA-4.0"
    )]
    force_version: Option<String>,

    #[arg(short = 'o', long = "offset", help_heading = "Advanced Arguments")]
    offset: Option<u64>,

    #[arg(short = 'k', long = "key", help_heading = "Advanced Arguments")]
    key: Option<u64>,

    #[arg(value_name = "FILENAME", required = true)]
    files: Vec<PathBuf>,
}

struct TreeNode {
    name: String,
    children: BTreeMap<String, TreeNode>,
}

impl TreeNode {
    fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            children: BTreeMap::new(),
        }
    }

    fn insert(&mut self, parts: &[&str]) {
        if let Some((&first, rest)) = parts.split_first() {
            self.children
                .entry(first.to_owned())
                .or_insert_with(|| TreeNode::new(first))
                .insert(rest);
        }
    }

    fn print_tree(&self, prefix: &str) {
        let len = self.children.len();
        for (idx, child) in self.children.values().enumerate() {
            let is_last = idx + 1 == len;
            let branch = if is_last { "└--- " } else { "├--- " };
            println!("{prefix}{branch}{}", child.name);
            let next_prefix = if is_last {
                format!("{prefix}     ")
            } else {
                format!("{prefix}|    ")
            };
            child.print_tree(&next_prefix);
        }
    }
}

fn parse_version(name: &str) -> Option<ArchiveVersion> {
    ArchiveVersion::ALL
        .iter()
        .copied()
        .find(|v| v.name().eq_ignore_ascii_case(name))
}

fn cli_error(msg: &str) -> ! {
    eprintln!("error: {msg}");
    process::exit(2);
}

fn main() {
    let cli = Cli::parse();

    let verbosity = if cli.silent { 0 } else { 1 + cli.verbose };

    let forced_version = if let Some(ref v_str) = cli.force_version {
        match parse_version(v_str) {
            Some(v) => Some(v),
            None => cli_error(
                "Unrecognised version. Must be one of: RPA-1.0, RPA-2.0, RPA-3.0, ALT-1.0, ZiX-12A, ZiX-12B, RPA-3.2, RPA-4.0",
            ),
        }
    } else {
        None
    };

    let offset_and_key = match (cli.offset, cli.key) {
        (Some(o), Some(k)) => Some((o, k)),
        (None, None) => None,
        _ => cli_error("If you set --key or --offset, you must set both."),
    };

    let is_listing = cli.list || cli.tree;
    if is_listing && cli.path.is_some() {
        cli_error("Option --path: only valid when extracting.");
    }
    if cli.mkdir && cli.path.is_none() {
        cli_error("Option --mkdir: only valid when --path is set.");
    }
    if !cli.mkdir {
        if let Some(ref p) = cli.path {
            if !p.is_dir() {
                cli_error(&format!("No such directory: “{}”. Use --mkdir to create it.", p.display()));
            }
        }
    }

    for file_path in &cli.files {
        if !file_path.is_file() {
            cli_error(&format!("No such file: “{}”.", file_path.display()));
        }

        let run = || -> Result<(), UnRPAError> {
            let extractor = UnRPA::new(
                file_path.clone(),
                cli.path.clone(),
                verbosity,
                cli.mkdir,
                forced_version,
                cli.continue_on_error,
                offset_and_key,
                cli.jobs,
            )?;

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
                let mut version = match forced_version {
                    Some(v) => v,
                    None => extractor.detect_version()?,
                };
                let index = extractor.get_index(&mut version)?;
                println!("{}", file_path.display());
                let mut root = TreeNode::new(file_path.display().to_string());
                for path in index.keys() {
                    let parts: Vec<&str> = Path::new(path)
                        .components()
                        .filter_map(|c| c.as_os_str().to_str())
                        .collect();
                    root.insert(&parts);
                }
                root.print_tree("");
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
