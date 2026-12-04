use clap::{ArgAction, CommandFactory, Parser};
use clap_complete::{Shell, generate};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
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
    #[arg(short = 'v', long = "verbose", action = ArgAction::Count, help = "Increase verbosity (default: 1).")]
    verbose: u8,

    #[arg(short = 's', long = "silent", action = ArgAction::SetTrue, help = "No non-essential output.")]
    silent: bool,

    #[arg(
        short = 'l',
        long = "list",
        action = ArgAction::SetTrue,
        conflicts_with = "tree",
        help = "List archive contents."
    )]
    list: bool,

    #[arg(
        short = 't',
        long = "tree",
        action = ArgAction::SetTrue,
        conflicts_with = "list",
        help = "List contents as a tree."
    )]
    tree: bool,

    #[arg(
        short = 'p',
        long = "path",
        help = "Extract files to path (default: current directory)."
    )]
    path: Option<PathBuf>,

    #[arg(short = 'm', long = "mkdir", action = ArgAction::SetTrue, help = "Create missing directories in extraction path.")]
    mkdir: bool,

    #[arg(
        short = 'j',
        long = "jobs",
        help = "Number of parallel extraction worker threads."
    )]
    jobs: Option<usize>,

    #[arg(
        long = "completions",
        value_enum,
        help = "Generate shell completion script and exit."
    )]
    completions: Option<Shell>,

    #[arg(
        long = "continue-on-error",
        action = ArgAction::SetTrue,
        help_heading = "Advanced Arguments",
        help = "Continue extraction on error."
    )]
    continue_on_error: bool,

    #[arg(
        short = 'f',
        long = "force",
        value_name = "VERSION",
        help_heading = "Advanced Arguments",
        help = "Force archive version (RPA-1.0, RPA-2.0, RPA-3.0, ALT-1.0, ZiX-12A, ZiX-12B, RPA-3.2, RPA-4.0)."
    )]
    force: Option<String>,

    #[arg(
        short = 'o',
        long = "offset",
        help_heading = "Advanced Arguments",
        help = "Override archive header offset."
    )]
    offset: Option<u64>,

    #[arg(
        short = 'k',
        long = "key",
        help_heading = "Advanced Arguments",
        help = "Override archive header key."
    )]
    key: Option<u64>,

    #[arg(
        value_name = "FILENAME",
        required_unless_present = "completions",
        help = "Archive(s) to extract."
    )]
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

fn cli_error(msg: &str) -> ! {
    eprintln!("error: {msg}");
    std::process::exit(2);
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
        let parts: Vec<String> = Path::new(path)
            .components()
            .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
            .collect();
        root.insert(&parts);
    }

    println!("{}", extractor.archive_path.display());
    root.print("");
    Ok(())
}

fn main() {
    let cli = Cli::parse();

    if let Some(shell) = cli.completions {
        let mut cmd = Cli::command();
        let name = cmd.get_name().to_string();
        generate(shell, &mut cmd, name, &mut io::stdout());
        return;
    }

    let verbosity = if cli.silent { 0 } else { 1 + cli.verbose };

    let forced_version = match cli.force {
        Some(ref v_str) => match parse_version(v_str) {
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

    for file_path in cli.files {
        if !file_path.is_file() {
            cli_error(&format!("No such file: “{}”.", file_path.display()));
        }

        let opts = ExtractOptions {
            output_dir: cli.path.clone(),
            verbosity,
            mkdir: cli.mkdir,
            forced_version,
            continue_on_error: cli.continue_on_error,
            offset_and_key,
            jobs: cli.jobs,
        };

        let run = UnRPA::new(file_path, opts).and_then(|extractor| {
            if cli.list {
                list_files(&extractor)
            } else if cli.tree {
                list_files_tree(&extractor)
            } else {
                extractor.extract_files()
            }
        });

        if let Err(err) = run {
            let help = err.cli_help().map(|h| format!("\n{h}")).unwrap_or_default();
            eprintln!("\n\x1b[31m{err}{help}\x1b[0m");
            std::process::exit(1);
        }
    }
}
