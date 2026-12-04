use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::Serialize;

use unrpa::archive::ArchiveVersion;
use unrpa::error::UnRPAError;
use unrpa::extractors::UnRPA;
use unrpa::zix::{obfuscation_offset, obfuscation_run, obfuscation_sha1, scan_pyo_constants};

/// Lightweight RAII temporary directory so tests have zero external crate dependencies.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "unrpa_test_{}_{}_{}",
            prefix,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&path).expect("failed to create temp dir");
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
#[serde(untagged)]
enum TestIndexPart<'a> {
    Simple(u64, u64),
    Complex(u64, u64, &'a [u8]),
}

/// Builds a synthetic RPA-3.0 archive in memory/disk with zlib-compressed pickle index.
fn build_rpa3_archive(
    archive_path: &Path,
    key: u64,
    entries: &[(&str, &[u8], &[u8])], // (archive_rel_path, prefix_bytes, body_bytes)
) {
    let mut header_placeholder = format!("RPA-3.0 {:016x} {:08x}\n", 0u64, key);
    let mut payload = header_placeholder.clone().into_bytes();

    let mut index_map: BTreeMap<String, Vec<TestIndexPart>> = BTreeMap::new();

    for (rel_path, prefix, body) in entries {
        let offset = payload.len() as u64;
        payload.extend_from_slice(body);
        let total_len = (prefix.len() + body.len()) as u64;

        let obf_offset = offset ^ key;
        let obf_len = total_len ^ key;

        let part = if prefix.is_empty() {
            TestIndexPart::Simple(obf_offset, obf_len)
        } else {
            TestIndexPart::Complex(obf_offset, obf_len, prefix)
        };
        index_map.insert((*rel_path).to_string(), vec![part]);
    }

    let index_offset = payload.len() as u64;
    let pickled = serde_pickle::to_vec(&index_map, serde_pickle::SerOptions::new())
        .expect("failed to serialize pickle index");

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&pickled)
        .expect("failed to compress pickle index");
    let compressed_index = encoder.finish().expect("failed to finish zlib stream");
    payload.extend_from_slice(&compressed_index);

    // Patch the real index offset into the header line (preserving exact byte length)
    header_placeholder = format!("RPA-3.0 {:016x} {:08x}\n", index_offset, key);
    payload[..header_placeholder.len()].copy_from_slice(header_placeholder.as_bytes());

    fs::write(archive_path, &payload).expect("failed to write synthetic archive");
}

/// Builds a synthetic `.pyo` marshal stream containing strings and ints.
fn build_mock_pyo(vc_code: &str, read_len: i32) -> Vec<u8> {
    let mut buf = vec![0u8; 16]; // 16-byte Python 3.x pyc/pyo header

    // Helper to append TYPE_SHORT_ASCII ('z' = 0x7A)
    let push_short_ascii = |out: &mut Vec<u8>, s: &str| {
        out.push(0x7A);
        out.push(s.len() as u8);
        out.extend_from_slice(s.as_bytes());
    };

    // Helper to append TYPE_INT ('i' = 0x69)
    let push_int = |out: &mut Vec<u8>, val: i32| {
        out.push(0x69);
        out.extend_from_slice(&val.to_le_bytes());
    };

    push_short_ascii(&mut buf, "verificationcode");
    push_short_ascii(&mut buf, vc_code);
    push_short_ascii(&mut buf, "sha1");
    push_int(&mut buf, read_len);

    buf
}

#[test]
fn test_archive_version_detection() {
    let tmp = TempDir::new("detect");

    // 1. RPA-3.0 header detection
    let rpa3 = tmp.path().join("game.rpa");
    fs::write(&rpa3, b"RPA-3.0 0000000000000100 12345678\n").unwrap();
    let extractor = UnRPA::new(rpa3, None, 0, false, None, false, None, Some(1)).unwrap();
    assert_eq!(extractor.detect_version().unwrap(), ArchiveVersion::Rpa3);

    // 2. RPA-2.0 header detection
    let rpa2 = tmp.path().join("legacy.rpa");
    fs::write(&rpa2, b"RPA-2.0 0000000000000080\n").unwrap();
    let extractor = UnRPA::new(rpa2, None, 0, false, None, false, None, Some(1)).unwrap();
    assert_eq!(extractor.detect_version().unwrap(), ArchiveVersion::Rpa2);

    // 3. RPA-1.0 extension detection (.rpi)
    let rpi = tmp.path().join("archive.rpi");
    fs::write(&rpi, b"\x78\x9c").unwrap();
    let extractor = UnRPA::new(rpi, None, 0, false, None, false, None, Some(1)).unwrap();
    assert_eq!(extractor.detect_version().unwrap(), ArchiveVersion::Rpa1);

    // 4. Unknown header failure
    let bad = tmp.path().join("unknown.rpa");
    fs::write(&bad, b"NOT-AN-ARCHIVE 1234\n").unwrap();
    let extractor = UnRPA::new(bad, None, 0, false, None, false, None, Some(1)).unwrap();
    assert!(matches!(
        extractor.detect_version(),
        Err(UnRPAError::UnknownArchive(_))
    ));
}

#[test]
fn test_rpa3_extraction_with_prefixes() {
    let tmp = TempDir::new("extract");
    let archive_path = tmp.path().join("data.rpa");
    let out_dir = tmp.path().join("extracted");

    build_rpa3_archive(
        &archive_path,
        0xDEAD_BEEF,
        &[
            ("script.rpy", b"", b"label start:\n    \"Hello Rust!\"\n"),
            ("images/logo.png", b"\x89PNG", b"\r\n\x1a\nFAKE_PNG_DATA"),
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

    extractor.extract_files().expect("extraction should succeed");

    let script = fs::read_to_string(out_dir.join("script.rpy")).unwrap();
    assert_eq!(script, "label start:\n    \"Hello Rust!\"\n");

    let logo = fs::read(out_dir.join("images").join("logo.png")).unwrap();
    assert_eq!(logo, b"\x89PNG\r\n\x1a\nFAKE_PNG_DATA");
}

#[test]
fn test_zip_slip_path_traversal_blocked() {
    let tmp = TempDir::new("zipslip");
    let archive_path = tmp.path().join("malicious.rpa");
    let out_dir = tmp.path().join("safe_out");
    let escaped_target = tmp.path().join("pwned.txt");

    build_rpa3_archive(
        &archive_path,
        0x1337_C0DE,
        &[("../pwned.txt", b"", b"malicious payload")],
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
    assert!(
        result.is_err(),
        "archive with '../' traversal must be rejected"
    );
    assert!(
        !escaped_target.exists(),
        "escaped file must not be written outside output directory"
    );
}

#[test]
fn test_zix_obfuscation_and_pyo_scanner() {
    // 1. Verify obfuscation_sha1 matches Python math
    // code = "12345" -> 12345 + 102464652121606009 = 102464652121618354
    // cbrt(102464652121618354) ≈ 467941.29666... -> round = 467941
    // (467941 / 23) * 109 = 20345.260869... * 109 = 2217633.43478... -> int = 2217633
    assert_eq!(obfuscation_sha1("abc-12345-xyz"), 2_217_633);

    // 2. Verify obfuscation_offset hex slice reordering
    // value[7:5:-1] + value[:3] + value[5:2:-1]
    // For b"01234567": [7:5:-1]="76", [:3]="012", [5:2:-1]="543" -> "76012543"
    assert_eq!(
        obfuscation_offset(b"01234567").unwrap(),
        u64::from_str_radix("76012543", 16).unwrap()
    );

    // 3. Verify symmetric 64-bit XOR cipher (applying twice restores original data)
    let key = 0xCAFE_BABE_1234_5678u64;
    let original = b"0123456789ABCDEFfedcba9876543210"; // 32 bytes (4x 8-byte blocks)
    let mut buffer = original.to_vec();
    obfuscation_run(&mut buffer, key);
    assert_ne!(&buffer, original);
    obfuscation_run(&mut buffer, key);
    assert_eq!(&buffer, original);

    // 4. Verify .pyo marshal scanner finds verification code and read_len
    let pyo_bytes = build_mock_pyo("987654", 1024);
    let (strings, ints) = scan_pyo_constants(&pyo_bytes);
    assert!(strings.contains(&"verificationcode".to_string()));
    assert!(strings.contains(&"987654".to_string()));
    assert!(strings.contains(&"sha1".to_string()));
    assert_eq!(ints, vec![1024]);
}

#[test]
fn test_cli_list_and_error_exit_codes() {
    let tmp = TempDir::new("cli");
    let archive_path = tmp.path().join("cli_test.rpa");
    build_rpa3_archive(
        &archive_path,
        0x4242,
        &[
            ("a/first.txt", b"", b"one"),
            ("b/second.txt", b"", b"two"),
        ],
    );

    let bin = env!("CARGO_BIN_EXE_unrpa");

    // 1. Test `-l` (list) output
    let output = Command::new(bin)
        .arg("-l")
        .arg(&archive_path)
        .output()
        .expect("failed to run unrpa binary");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].ends_with("first.txt"));
    assert!(lines[1].ends_with("second.txt"));

    // 2. Test missing file returns non-zero exit code
    let bad_output = Command::new(bin)
        .arg(tmp.path().join("does_not_exist.rpa"))
        .output()
        .expect("failed to run unrpa binary");
    assert!(!bad_output.status.success());
}
