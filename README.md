# unrpa (Rust Edition)

A fast, zero-runtime-dependency, single-binary Rust CLI tool and library for inspecting and extracting files from **Ren'Py Visual Novel Engine archives** (`.rpa` / `.rpi`).

This Rust port rewrites the standalone patched [`unrpa`](https://github.com/ddCeka/unrpa/blob/master/python-version/unrpa) CLI into native compiled code, delivering lock-free parallel extraction, lexical Zip-Slip protection, safe passive pickle deserialization, live terminal progress bars, and shell completions without requiring a Python installation.

---

## Key Capabilities

* **Broad Archive Format Support:** Automatically detects and extracts `RPA-1.0` (`.rpi`), `RPA-2.0`, `RPA-3.0`, `ALT-1.0`, `RPA-3.2`, `RPA-4.0`, `ZiX-12A`, and `ZiX-12B`.
* **Single Native Binary:** Compiles to a standalone executable for Linux, Windows, and Android/Termux (`x86_64` and `aarch64`) with no Python interpreter or external shared libraries required.
* **Built-In ZiX `.pyo` Bytecode Scanner:** Parses raw Python 2.7 / 3.x marshal constant tags directly in Rust (`scan_pyo_constants`) to extract `ZiX-12A` and `ZiX-12B` keys without needing Python or `uncompyle6`.
* **Lock-Free Parallel Extraction:** Powered by `rayon` and `positioned-io` (`read_at`), allowing worker threads (`-j` / `--jobs`) to read concurrently from a single shared archive file descriptor without mutex contention.
* **Security Hardened:**
  * **Zip Slip Protection:** Lexically tracks directory nesting depth across every path component (`resolve_safe_output_path`) to block `../` traversal and absolute path escapes before creating any files.
  * **Safe Passive Unpickling:** Deserializes archive indexes via `serde-pickle` into passive data structures (`Value`), eliminating arbitrary code execution risks and supporting full 64-bit unsigned keys (`>= 2^63`).
* **Multi-Part Index Streaming:** Seamlessly reconstructs split archive entries containing multiple `(offset, length, prefix)` segments via a zero-copy `std::io::Read` stream (`ArchiveView`).
* **Live Progress & Tree Inspection:** Displays an interactive `indicatif` progress bar during extraction, or previews archive contents as a sorted flat list (`-l`) or an ASCII directory tree (`-t`).

---

## Installation

### Prebuilt Binaries

Download the archive for your platform from the [**GitHub Releases**](https://github.com/ddCeka/unrpa/releases/latest) page, extract it, and place `unrpa` (`unrpa.exe` on Windows) in a directory on your `PATH`:

* **Linux (`x86_64` / `aarch64`):** `unrpa-linux-<arch>.tar.gz`
* **Windows (`x86_64` / `aarch64`):** `unrpa-windows-<arch>.zip`
* **Android / Termux (`aarch64`):** `unrpa-android-aarch64.tar.gz`

### Build from Source

Requires Rust 1.85+ (Edition 2024):

```bash
cargo install --path .
```

### ZiX Archive Requirement

For `ZiX-12A` and `ZiX-12B` archives only: the game's `loader.pyo` file (found in the game's `renpy/` folder) must be placed in the same directory as the `.rpa` archive.

---

## Usage

### Basic Commands

```bash
# Extract an archive into the current directory
unrpa archive.rpa

# Extract into a specific folder (creating missing directories automatically)
unrpa -m -p ./extracted archive.rpa

# Extract multiple archives at once using 8 worker threads
unrpa -j 8 -m -p ./extracted archive1.rpa archive2.rpa

# List all files in a flat list
unrpa -l archive.rpa

# Display archive contents as a directory tree
unrpa -t archive.rpa
```

### Advanced & Recovery Options

```bash
# Force a specific archive version if header auto-detection fails
unrpa -f RPA-3.0 archive.rpa

# Manually specify decimal offset and key values (including 0)
unrpa -o 123456 -k 987654321 archive.rpa

# Continue extracting remaining files even if a single entry is corrupted
unrpa --continue-on-error archive.rpa
```

### Shell Completions

Generate tab-completion scripts for your shell using `--completions`:

```bash
# Bash
unrpa --completions bash > ~/.local/share/bash-completion/completions/unrpa

# Zsh
unrpa --completions zsh > ~/.zfunc/_unrpa

# Fish
unrpa --completions fish > ~/.config/fish/completions/unrpa.fish

# PowerShell
unrpa --completions powershell >> $PROFILE
```

### CLI Reference

| Flag | Long Flag | Description |
| :--- | :--- | :--- |
| `-v` | `--verbose` | Increase output verbosity (pass `-vv` for debug directory logs). |
| `-s` | `--silent` | Suppress all non-essential output. |
| `-l` | `--list` | List archive contents in a flat sorted list. |
| `-t` | `--tree` | List archive contents in a visual tree view. |
| `-p PATH` | `--path PATH` | Destination directory for extracted files (default: current directory). |
| `-m` | `--mkdir` | Create missing directories in the `--path` destination. |
| `-j N` | `--jobs N` | Number of parallel worker threads for extraction (default: `min(32, cpu_count + 4)`). |
| `-f VER` | `--force VER` | Bypass auto-detection and force a specific format (`RPA-1.0`, `RPA-2.0`, `RPA-3.0`, `ALT-1.0`, `ZiX-12A`, `ZiX-12B`, `RPA-3.2`, `RPA-4.0`). |
| `-o INT` | `--offset INT` | Override the index offset manually (must be paired with `--key`). |
| `-k INT` | `--key INT` | Override the deobfuscation key manually (must be paired with `--offset`). |
| | `--continue-on-error` | Log errors on damaged entries and continue extracting the rest of the archive. |
| | `--completions SHELL` | Generate shell completion scripts (`bash`, `zsh`, `fish`, `powershell`, `elvish`). |
| `-h` | `--help` | Print help information and exit. |
| `-V` | `--version` | Print program version and exit. |

---

## Summary of Improvements vs. Python Edition

| Area | Standalone Python Edition | Rust Edition | Impact |
| :--- | :--- | :--- | :--- |
| **Distribution** | Requires Python 3.8–3.14+ installed on the host. | Compiles to a single self-contained native binary. | Instant startup with zero runtime dependencies. |
| **Parallel I/O** | Opened separate per-thread file handles via `threading.local()`. | Shares one `File` across `rayon` threads via `positioned-io` (`read_at`). | Lower OS descriptor overhead and lock-free concurrent reads. |
| **64-Bit Keys** | Python arbitrary-precision integers handled natively. | Parses `serde-pickle` `BigInt` (`LONG1`/`LONG4`) values directly into `u64`. | Full 64-bit unsigned key support (`>= 2^63`) without overflow. |
| **Progress Feedback** | Printed per-file percentage lines on TTYs. | Renders a live `indicatif` progress bar on interactive terminals (with clean fallback when piped). | Clearer visual feedback on large archives without breaking log pipelines. |
| **Shell Ergonomics** | Manual flag entry only. | Built-in `--completions` generator via `clap_complete`. | Native tab-completion across Bash, Zsh, Fish, PowerShell, and Elvish. |

---

## License

Licensed under the **GNU General Public License v3.0 or later**. ([`GPL-3.0-or-later`](LICENSE))
