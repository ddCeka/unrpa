use clap::{ArgAction, ArgGroup, Parser};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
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
    /// Increase verbosity (default: 1).
    #[arg(short = 'v', long = "verbose", action = ArgAction::Count, default_value_t = 1)]
    verbose: u8,

    /// No non-essential output.
    #[arg(short = 's', long = "silent", action = ArgAction::SetTrue)]
    silent: bool,

    /// List archive contents.
    #[arg(short = 'l', long = "list")]
    list: bool,

    /// List contents as a tree.
    #[arg(short = 't', long = "tree")]
    tree: bool,

    /// Extract files to path (default: current directory).
    #[arg(short = 'p', long = "path")]
    path: Option<PathBuf>,

    /// Create missing directories in extraction path.
    #[arg(short = 'm', long = "mkdir")]
    mkdir: bool,

    /// Number of parallel extraction worker threads.
    #[arg(short = 'j', long = "jobs")]
    jobs: Option<usize>,

    /// Continue extraction on error.
    #[arg(long = "continue-on-error", help_heading = "Advanced Arguments")]
    continue_on_error: bool,

    /// Force archive version: RPA-1.0, RPA-2.0, RPA-3.0, ALT-1.0, ZiX-12A, ZiX-12B, RPA-3.2, RPA-4.0.
    #[arg(short = 'f', long = "force", value_name = "VERSION", help_heading = "Advanced Arguments")]
    version: Option<String>,

    /// Override archive header offset.
    #[arg(short = 'o', long = "offset", help_heading = "Advanced Arguments")]
    offset: Option<u64>,

    /// Override archive header key.
    #[arg(short = 'k', long = "key", help_heading = "Advanced Arguments")]
    key: Option<u64>,

    /// Archive(s) to extract.
    #[arg(value_name = "FILENAME", required = true)]
    files: Vec<PathBuf>,
}

#[derive(Default)]
struct TreeNode {
    children: BTreeMap<String, TreeNode>,
}

impl TreeNode {
    fn insert(&mut self, components: &[String]) {
        if let Some((first, rest)) = components.split_first() {
            self.children.entry(first.clone()).or_default().insert(rest);
        }
    }

    fn print_lines(&self, prefix: &str) {
        let len = self.children.len();
        for (idx, (name, child)) in self.children.iter().enumerate() {
            let is_last = idx + 1 == len;
            let branch = if is_last { "└--- " } else { "├--- " };
            let next_prefix = if is_last {
                format!("{prefix}     ")
            } else {
                format!("{prefix}|    ")
            };
            println!("{prefix}{branch}{name}");
            child.print_lines(&next_prefix);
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

fn run_tree(extractor: &UnRPA) -> Result<(), UnRPAError> {
    let mut version = match extractor.forced_version {
        Some(v) => v,
        None => extractor.detect_version()?,
    };
    let index = extractor.get_index(&mut version)?;
    let mut root = TreeNode::default();

    for path_str in index.keys() {
        let parts: Vec<String> = Path::new(path_str)
            .components()
            .filter_map(|c| match c {
                Component::Normal(os_str) => Some(os_str.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        root.insert(&parts);
    }

    println!("{}", extractor.archive_path.display());
    root.print_lines("");
    Ok(())
}

fn run_list(extractor: &UnRPA) -> Result<(), UnRPAError> {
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

fn main() {
    let cli = Cli::parse();
    let verbosity = if cli.silent { 0 } else { cli.verbose };

    let provided_version = match &cli.version {
        Some(v_str) => match parse_version(v_str) {
            Some(v) => Some(v),
            None => {
                let valid: Vec<&str> = ArchiveVersion::ALL.iter().map(|v| v.name()).collect();
                cli_error(&format!(
                    "Unrecognised version. Must be one of: {}.",
                    valid.join(", ")
                ));
            }
        },
        None => None,
    };

    let provided_offset_and_key = match (cli.offset, cli.key) {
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
                cli_error(&format!(
                    "No such directory: “{}”. Use --mkdir to create it.",
                    p.display()
                ));
            }
        }
    }

    for file_path in &cli.files {
        if !file_path.is_file() {
            cli_error(&format!("No such file: “{}”.", file_path.display()));
        }

        let result = (|| -> Result<(), UnRPAError> {
            let extractor = UnRPA::new(
                file_path.clone(),
                cli.path.clone(),
                verbosity,
                cli.mkdir,
                provided_version,
                cli.continue_on_error,
                provided_offset_and_key,
                cli.jobs,
            )?;

            if cli.list {
                run_list(&extractor)
            } else if cli.tree {
                run_tree(&extractor)
            } else {
                extractor.extract_files()
            }
        })();

        if let Err(err) = result {
            let help_msg = err
                .cli_help()
                .map(|h| format!("\n{h}"))
                .unwrap_or_default();
            eprintln!("\n\x1b[31m{err}{help_msg}\x1b[0m");
            process::exit(1);
        }
    }
}
