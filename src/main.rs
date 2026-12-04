use clap::{ArgGroup, Parser, ValueEnum};
use std::path::PathBuf;
use std::process;
use unrpa::archive::ArchiveVersion;
use unrpa::error::UnRPAError;
use unrpa::extractors::UnRPA;

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum ForcedVersionArg {
    #[value(name = "RPA-1.0", alias = "rpa-1.0")]
    Rpa1,
    #[value(name = "RPA-2.0", alias = "rpa-2.0")]
    Rpa2,
    #[value(name = "RPA-3.0", alias = "rpa-3.0")]
    Rpa3,
    #[value(name = "ALT-1.0", alias = "alt-1.0")]
    Alt1,
    #[value(name = "ZiX-12A", alias = "zix-12a")]
    Zix12A,
    #[value(name = "ZiX-12B", alias = "zix-12b")]
    Zix12B,
    #[value(name = "RPA-3.2", alias = "rpa-3.2")]
    Rpa32,
    #[value(name = "RPA-4.0", alias = "rpa-4.0")]
    Rpa40,
}

impl From<ForcedVersionArg> for ArchiveVersion {
    fn from(arg: ForcedVersionArg) -> Self {
        match arg {
            ForcedVersionArg::Rpa1 => ArchiveVersion::Rpa1,
            ForcedVersionArg::Rpa2 => ArchiveVersion::Rpa2,
            ForcedVersionArg::Rpa3 => ArchiveVersion::Rpa3,
            ForcedVersionArg::Alt1 => ArchiveVersion::Alt1,
            ForcedVersionArg::Zix12A => ArchiveVersion::Zix12A,
            ForcedVersionArg::Zix12B => ArchiveVersion::Zix12B { details: None },
            ForcedVersionArg::Rpa32 => ArchiveVersion::Rpa32,
            ForcedVersionArg::Rpa40 => ArchiveVersion::Rpa40,
        }
    }
}

#[derive(Parser)]
#[command(
    name = "unrpa",
    version = "0.1.0",
    about = "Extract files from the RPA archive format (from the Ren'Py Visual Novel Engine)."
)]
#[command(group(ArgGroup::new("action").args(["list", "tree"])))]
struct Cli {
    #[arg(short = 'v', long = "verbose", action = clap::ArgAction::Count)]
    verbose: u8,

    #[arg(short = 's', long = "silent", conflicts_with = "verbose")]
    silent: bool,

    #[arg(short = 'l', long = "list", help = "list archive contents.")]
    list: bool,

    #[arg(short = 't', long = "tree", help = "list contents as a tree.")]
    tree: bool,

    #[arg(
        short = 'p',
        long = "path",
        conflicts_with = "action",
        help = "extract files to path (default: current directory)."
    )]
    path: Option<PathBuf>,

    #[arg(
        short = 'm',
        long = "mkdir",
        requires = "path",
        help = "create missing directories in extraction path."
    )]
    mkdir: bool,

    #[arg(short = 'j', long = "jobs", help = "number of parallel extraction worker threads.")]
    jobs: Option<usize>,

    #[arg(long = "continue-on-error", help_heading = "Advanced Options", help = "continue extraction on error.")]
    continue_on_error: bool,

    #[arg(
        short = 'f',
        long = "force",
        value_enum,
        ignore_case = true,
        help_heading = "Advanced Options",
        help = "force archive version."
    )]
    version: Option<ForcedVersionArg>,

    #[arg(
        short = 'o',
        long = "offset",
        requires = "key",
        help_heading = "Advanced Options",
        help = "override archive header offset."
    )]
    offset: Option<u64>,

    #[arg(
        short = 'k',
        long = "key",
        requires = "offset",
        help_heading = "Advanced Options",
        help = "override archive header key."
    )]
    key: Option<u64>,

    #[arg(required = true, value_name = "FILENAME", help = "archive(s) to extract.")]
    files: Vec<PathBuf>,
}

struct TreeNode {
    name: String,
    children: Vec<TreeNode>,
}

impl TreeNode {
    fn new(name: String) -> Self {
        Self {
            name,
            children: Vec::new(),
        }
    }

    fn insert(&mut self, parts: &[&str]) {
        if let Some((&first, rest)) = parts.split_first() {
            if let Some(child) = self.children.iter_mut().find(|c| c.name == first) {
                child.insert(rest);
            } else {
                let mut child = TreeNode::new(first.to_owned());
                child.insert(rest);
                self.children.push(child);
            }
        }
    }

    fn print_lines(&self, prefix: &str) {
        for (i, child) in self.children.iter().enumerate() {
            let is_last = i + 1 == self.children.len();
            if is_last {
                println!("{prefix}└--- {}", child.name);
                child.print_lines(&format!("{prefix}     "));
            } else {
                println!("{prefix}├--- {}", child.name);
                child.print_lines(&format!("{prefix}|    "));
            }
        }
    }
}

fn run(cli: Cli) -> Result<(), UnRPAError> {
    let verbosity = if cli.silent { 0 } else { 1 + cli.verbose };
    let forced_version = cli.version.map(ArchiveVersion::from);
    let offset_and_key = cli.offset.zip(cli.key);

    if !cli.mkdir
        && let Some(ref p) = cli.path
        && !p.is_dir()
    {
        return Err(UnRPAError::OutputDirectoryNotFound(p.clone()));
    }

    for file_path in &cli.files {
        if !file_path.is_file() {
            eprintln!("error: No such file: “{}”.", file_path.display());
            process::exit(2);
        }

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
            let mut ver = match forced_version {
                Some(v) => v,
                None => extractor.detect_version()?,
            };
            let index = extractor.get_index(&mut ver)?;
            for path in index.keys() {
                println!("{path}");
            }
        } else if cli.tree {
            let mut ver = match forced_version {
                Some(v) => v,
                None => extractor.detect_version()?,
            };
            let index = extractor.get_index(&mut ver)?;
            let mut root = TreeNode::new(file_path.display().to_string());
            for path in index.keys() {
                let parts: Vec<&str> = path.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
                root.insert(&parts);
            }
            println!("{}", root.name);
            root.print_lines("");
        } else {
            extractor.extract_files()?;
        }
    }

    Ok(())
}

fn main() {
    let cli = Cli::parse();
    if let Err(err) = run(cli) {
        let help = err
            .cli_help()
            .map(|h| format!("\n{h}"))
            .unwrap_or_default();
        eprintln!("\n\x1b[31m{err}{help}\x1b[0m");
        process::exit(1);
    }
}
