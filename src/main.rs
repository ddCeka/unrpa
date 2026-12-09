use clap::{Arg, ArgAction, Command, value_parser};
use clap_complete::{Shell, generate};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use unrpa::archive::ArchiveVersion;
use unrpa::error::UnRPAError;
use unrpa::extractors::{ExtractOptions, UnRPA};

fn build_cli() -> Command {
    Command::new("unrpa")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Extract files from the RPA archive format (from the Ren'Py Visual Novel Engine).")
        .arg(
            Arg::new("verbose")
                .short('v')
                .long("verbose")
                .action(ArgAction::Count)
                .help("Increase verbosity (default: 1)."),
        )
        .arg(
            Arg::new("silent")
                .short('s')
                .long("silent")
                .action(ArgAction::SetTrue)
                .help("No non-essential output."),
        )
        .arg(
            Arg::new("list")
                .short('l')
                .long("list")
                .action(ArgAction::SetTrue)
                .conflicts_with("tree")
                .help("List archive contents."),
        )
        .arg(
            Arg::new("tree")
                .short('t')
                .long("tree")
                .action(ArgAction::SetTrue)
                .conflicts_with("list")
                .help("List contents as a tree."),
        )
        .arg(
            Arg::new("path")
                .short('p')
                .long("path")
                .value_parser(value_parser!(PathBuf))
                .conflicts_with_all(["list", "tree"])
                .help("Extract files to path (default: current directory)."),
        )
        .arg(
            Arg::new("mkdir")
                .short('m')
                .long("mkdir")
                .action(ArgAction::SetTrue)
                .requires("path")
                .help("Create missing directories in extraction path."),
        )
        .arg(
            Arg::new("jobs")
                .short('j')
                .long("jobs")
                .value_parser(value_parser!(usize))
                .help("Number of parallel extraction worker threads."),
        )
        .arg(
            Arg::new("completions")
                .long("completions")
                .value_parser(value_parser!(Shell))
                .help("Generate shell completion script and exit."),
        )
        .arg(
            Arg::new("continue_on_error")
                .long("continue-on-error")
                .action(ArgAction::SetTrue)
                .help_heading("Advanced Arguments")
                .help("Continue extraction on error."),
        )
        .arg(
            Arg::new("force")
                .short('f')
                .long("force")
                .value_parser(value_parser!(ArchiveVersion))
                .ignore_case(true)
                .value_name("VERSION")
                .help_heading("Advanced Arguments")
                .help("Force archive version."),
        )
        .arg(
            Arg::new("offset")
                .short('o')
                .long("offset")
                .value_parser(value_parser!(u64))
                .requires("key")
                .help_heading("Advanced Arguments")
                .help("Override archive header offset."),
        )
        .arg(
            Arg::new("key")
                .short('k')
                .long("key")
                .value_parser(value_parser!(u64))
                .requires("offset")
                .help_heading("Advanced Arguments")
                .help("Override archive header key."),
        )
        .arg(
            Arg::new("files")
                .value_name("FILENAME")
                .value_parser(value_parser!(PathBuf))
                .action(ArgAction::Append)
                .required_unless_present("completions")
                .help("Archive(s) to extract."),
        )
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

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = bytes as f64;
    let mut unit = 0;

    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }

    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.2} {}", UNITS[unit])
    }
}

fn print_archive_summary(
    extractor: &UnRPA,
    version: ArchiveVersion,
    index: &BTreeMap<String, Vec<unrpa::archive::ComplexIndexPart>>,
) {
    if extractor.verbosity > UnRPA::ERROR {
        let total_bytes: u64 = index
            .values()
            .flat_map(|parts| parts.iter())
            .map(|part| part.length)
            .sum();

        let size_str = if extractor.verbosity >= UnRPA::DEBUG && total_bytes >= 1024 {
            format!("{} / {total_bytes} B", format_bytes(total_bytes))
        } else {
            format_bytes(total_bytes)
        };

        eprintln!(
            "Archive : {}\nFormat  : {}\nFiles   : {} ({size_str})\n",
            extractor.archive_path.display(),
            version.name(),
            index.len(),
        );
    }
}

fn list_files(extractor: &UnRPA) -> Result<(), UnRPAError> {
    let mut version = match extractor.forced_version {
        Some(v) => v,
        None => extractor.detect_version()?,
    };
    let index = extractor.get_index(&mut version)?;

    print_archive_summary(extractor, version, &index);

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

    print_archive_summary(extractor, version, &index);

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
    let mut matches = build_cli().get_matches();

    if let Some(shell) = matches.remove_one::<Shell>("completions") {
        let mut cmd = build_cli();
        let name = cmd.get_name().to_string();
        generate(shell, &mut cmd, name, &mut io::stdout());
        return;
    }

    let silent = matches.get_flag("silent");
    let verbose = matches.get_count("verbose");
    let list = matches.get_flag("list");
    let tree = matches.get_flag("tree");
    let mkdir = matches.get_flag("mkdir");
    let continue_on_error = matches.get_flag("continue_on_error");

    let path = matches.remove_one::<PathBuf>("path");
    let jobs = matches.remove_one::<usize>("jobs");
    let force = matches.remove_one::<ArchiveVersion>("force");
    let offset = matches.remove_one::<u64>("offset");
    let key = matches.remove_one::<u64>("key");
    let files: Vec<PathBuf> = matches
        .remove_many::<PathBuf>("files")
        .map(Iterator::collect)
        .unwrap_or_default();

    let verbosity = if silent { 0 } else { 1 + verbose };
    let offset_and_key = offset.zip(key);

    if !mkdir
        && let Some(ref p) = path
        && !p.is_dir()
    {
        cli_error(&format!(
            "No such directory: “{}”. Use --mkdir to create it.",
            p.display()
        ));
    }

    for file_path in files {
        if !file_path.is_file() {
            cli_error(&format!("No such file: “{}”.", file_path.display()));
        }

        let opts = ExtractOptions {
            output_dir: path.clone(),
            verbosity,
            mkdir,
            forced_version: force,
            continue_on_error,
            offset_and_key,
            jobs,
        };

        let run = UnRPA::new(file_path, opts).and_then(|extractor| {
            if list {
                list_files(&extractor)
            } else if tree {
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
