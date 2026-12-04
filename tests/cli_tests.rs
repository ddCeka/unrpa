use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use unrpa::archive::ArchiveVersion;
use unrpa::error::UnRPAError;
use unrpa::extractors::UnRPA;
use unrpa::zix::{obfuscation_offset, obfuscation_run, obfuscation_sha1, scan_pyo_constants};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Serialize)]
struct RawEntry(u64, u64, #[serde(with = "serde_bytes")] Vec<u8>);

fn build_rpa3_archive(path: &Path, key: u64, entries: Vec<(&str, &[u8], &[u8])>) {
    let mut body = Vec::new();
    let mut index: BTreeMap<String, Vec<RawEntry>> = BTreeMap::new();

    // Reserve fixed-width header: "RPA-3.0 0000000000000000 00000000\n" (34 bytes)
    let header_len = 34u64;

    for (name, prefix, remainder) in entries {
        let offset = header_len + body.len() as u64;
        let total_len = (prefix.len() + remainder.len()) as u64;
        body.extend_from_slice(remainder);
        index.insert(
            name.to_owned(),
            vec![RawEntry(offset ^ key, total_len ^ key, prefix.to_vec())],
        );
    }

    let index_offset = header_len + body.len() as u64;
    let pickled = serde_pickle::to_vec(&index, serde_pickle::SerOptions::new()).unwrap();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&pickled).unwrap();
    let compressed_index = encoder.finish().unwrap();

    let header = format!("RPA-3.0 {:016x} {:08x}\n", index_offset, key);
    assert_eq!(header.len() as u64, header_len);

    let mut file = File::create(path).unwrap();
    file.write_all(header.as_bytes()).unwrap();
    file.write_all(&body).unwrap();
    file.write_all(&compressed_index).unwrap();
}

#[test]
fn test_archive_version_detection() {
    let tmp = TempDir::new("unrpa_detect");

    let rpa3_path = tmp.path().join("game.rpa");
    fs::write(&rpa3_path, b"RPA-3.0 0000000000000022 12345678\n").unwrap();
    let extractor = UnRPA::new(rpa3_path, None, 0, false, None, false, None, Some(1)).unwrap();
    assert_eq!(extractor.detect_version().unwrap(), ArchiveVersion::Rpa3);

    let rpa2_path = tmp.path().join("legacy.rpa");
    fs::write(&rpa2_path, b"RPA-2.0 0000000000000019\n").unwrap();
    let extractor = UnRPA::new(rpa2_path, None, 0, false, None, false, None, Some(1)).unwrap();
    assert_eq!(extractor.detect_version().unwrap(), ArchiveVersion::Rpa2);

    let rpa1_path = tmp.path().join("archive.rpi");
    fs::write(&rpa1_path, b"\x78\x9c").unwrap();
    let extractor = UnRPA::new(rpa1_path, None, 0, false, None, false, None, Some(1)).unwrap();
    assert_eq!(extractor.detect_version().unwrap(), ArchiveVersion::Rpa1);

    let bad_path = tmp.path().join("corrupt.rpa");
    fs::write(&bad_path, b"NOT-AN-ARCHIVE\n").unwrap();
    let extractor = UnRPA::new(bad_path, None, 0, false, None, false, None, Some(1)).unwrap();
    assert!(matches!(
        extractor.detect_version(),
        Err(UnRPAError::UnknownArchive(_))
    ));
}

#[test]
fn test_rpa3_extraction_with_prefixes() {
    let tmp = TempDir::new("unrpa_extract");
    let archive_path = tmp.path().join("data.rpa");
    let out_dir = tmp.path().join("extracted");

    build_rpa3_archive(
        &archive_path,
        0xDEADBEEF,
        vec![
            ("scripts/intro.rpy", b"label start:\n", b"    return\n"),
            ("readme.txt", b"", b"Hello Ren'Py!"),
        ],
    );

    let extractor = UnRPA::new(
        archive_path,
        Some(out_dir.clone()),
        0,
        true,
        None,
        false,
        None,
        Some(2),
    )
    .unwrap();
    extractor.extract_files().unwrap();

    assert_eq!(
        fs::read_to_string(out_dir.join("scripts/intro.rpy")).unwrap(),
        "label start:\n    return\n"
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("readme.txt")).unwrap(),
        "Hello Ren'Py!"
    );
}

#[test]
fn test_zip_slip_path_traversal_blocked() {
    let tmp = TempDir::new("unrpa_zipslip");
    let archive_path = tmp.path().join("evil.rpa");
    let out_dir = tmp.path().join("safe_out");
    let escaped_target = tmp.path().join("pwned.txt");

    build_rpa3_archive(
        &archive_path,
        0x1337C0DE,
        vec![("../pwned.txt", b"", b"malicious payload")],
    );

    let extractor = UnRPA::new(
        archive_path,
        Some(out_dir),
        0,
        true,
        None,
        false,
        None,
        Some(1),
    )
    .unwrap();

    let result = extractor.extract_files();
    assert!(result.is_err());
    assert!(!escaped_target.exists());
}

#[test]
fn test_zix_obfuscation_and_pyo_scanner() {
    assert_eq!(obfuscation_sha1("abc123456xyz"), 22018);

    // Reorders [7, 6, 0, 1, 2, 5, 4, 3] -> "12345678"
    assert_eq!(obfuscation_offset(b"34587621").unwrap(), 0x12345678);

    let original = b"0123456789ABCDEFtrailing";
    let mut buffer = *original;
    obfuscation_run(&mut buffer, 0xCAFEBABE12345678);
    assert_ne!(&buffer[..16], &original[..16]);
    assert_eq!(&buffer[16..], b"trailing");

    obfuscation_run(&mut buffer, 0xCAFEBABE12345678);
    assert_eq!(&buffer, original);

    let mut pyo_blob = vec![0u8; 16];
    // TYPE_SHORT_ASCII_INTERNED ('Z' = 0x5A) for "verificationcode" (16 bytes)
    pyo_blob.push(0x5A);
    pyo_blob.push(16);
    pyo_blob.extend_from_slice(b"verificationcode");
    // TYPE_SHORT_ASCII ('z' = 0x7A) for "sha1" (4 bytes)
    pyo_blob.push(0x7A);
    pyo_blob.push(4);
    pyo_blob.extend_from_slice(b"sha1");
    // TYPE_REF ('r' = 0x72) referencing index 0 ("verificationcode")
    pyo_blob.push(0x72);
    pyo_blob.extend_from_slice(&0u32.to_le_bytes());

    let (strings, _) = scan_pyo_constants(&pyo_blob);
    assert_eq!(strings, vec!["verificationcode", "sha1", "verificationcode"]);
}

#[test]
fn test_cli_list_and_error_exit_codes() {
    let tmp = TempDir::new("unrpa_cli");
    let archive_path = tmp.path().join("cli_test.rpa");
    build_rpa3_archive(
        &archive_path,
        0x42424242,
        vec![("a.txt", b"", b"1"), ("dir/b.txt", b"", b"2")],
    );

    let bin = env!("CARGO_BIN_EXE_unrpa");

    let list_out = Command::new(bin)
        .args(["-l", archive_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(list_out.status.success());
    let stdout = String::from_utf8(list_out.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["a.txt", "dir/b.txt"]);

    let err_out = Command::new(bin)
        .arg(tmp.path().join("does_not_exist.rpa"))
        .output()
        .unwrap();
    assert!(!err_out.status.success());
}
