use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use tempfile::{Builder, TempDir};
use unrpa::archive::{ArchiveVersion, RawIndexPart};
use unrpa::error::UnRPAError;
use unrpa::extractors::{ExtractOptions, UnRPA};
use unrpa::zix::{obfuscation_offset, obfuscation_run, obfuscation_sha1, scan_pyo_constants};

fn temp_test_dir(prefix: &str) -> TempDir {
    Builder::new()
        .prefix(&format!("unrpa_{prefix}_"))
        .tempdir()
        .unwrap()
}

fn build_rpa3_archive(path: &Path, key: u64, entries: &[(&str, &[u8], &[u8])]) {
    // Fixed-width 42-byte header ("RPA-3.0 " + 16 hex + " " + 16 hex + "\n") reserves space before offset is known.
    let mut archive = vec![0u8; 42];
    let mut index: BTreeMap<String, Vec<RawIndexPart>> = BTreeMap::new();

    for &(name, prefix, body) in entries {
        let offset = archive.len() as u64;
        archive.extend_from_slice(body);
        let total_len = (prefix.len() + body.len()) as u64;

        let part = if prefix.is_empty() {
            RawIndexPart::Simple(offset ^ key, total_len ^ key)
        } else {
            RawIndexPart::Complex(offset ^ key, total_len ^ key, prefix.to_vec())
        };
        index.insert(name.to_owned(), vec![part]);
    }

    let index_offset = archive.len() as u64;
    let pickled = serde_pickle::to_vec(&index, serde_pickle::SerOptions::new()).unwrap();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&pickled).unwrap();
    let compressed = encoder.finish().unwrap();
    archive.extend_from_slice(&compressed);

    let header = format!("RPA-3.0 {index_offset:016x} {key:016x}\n");
    archive[..42].copy_from_slice(header.as_bytes());

    fs::write(path, archive).unwrap();
}

#[test]
fn test_archive_version_detection() {
    let dir = temp_test_dir("detect");
    let opts = ExtractOptions {
        jobs: Some(1),
        ..Default::default()
    };

    let rpa3_path = dir.path().join("game.rpa");
    fs::write(&rpa3_path, b"RPA-3.0 000000000000002a 1234567890abcdef\n").unwrap();
    let extractor = UnRPA::new(rpa3_path, opts.clone()).unwrap();
    assert_eq!(extractor.detect_version().unwrap(), ArchiveVersion::Rpa3);

    let custom_rpa3_path = dir.path().join("custom.rpa");
    fs::write(
        &custom_rpa3_path,
        b"CUSTOM-3 000000000000002a 1234567890abcdef\n",
    )
    .unwrap();
    let extractor_custom = UnRPA::new(custom_rpa3_path, opts.clone()).unwrap();
    assert_eq!(
        extractor_custom.detect_version().unwrap(),
        ArchiveVersion::Rpa3
    );

    let rpa2_path = dir.path().join("legacy.rpa");
    fs::write(&rpa2_path, b"RPA-2.0 0000000000000019\n").unwrap();
    let extractor2 = UnRPA::new(rpa2_path, opts.clone()).unwrap();
    assert_eq!(extractor2.detect_version().unwrap(), ArchiveVersion::Rpa2);

    let rpi_path = dir.path().join("old.rpi");
    fs::write(&rpi_path, b"x\x9c").unwrap();
    let extractor1 = UnRPA::new(rpi_path, opts.clone()).unwrap();
    assert_eq!(extractor1.detect_version().unwrap(), ArchiveVersion::Rpa1);

    let bad_path = dir.path().join("unknown.rpa");
    fs::write(&bad_path, b"NOT-AN-ARCHIVE\n").unwrap();
    let extractor_bad = UnRPA::new(bad_path, opts).unwrap();
    assert!(matches!(
        extractor_bad.detect_version(),
        Err(UnRPAError::UnknownArchive(_))
    ));
}

#[test]
fn test_rpa3_extraction_with_prefixes() {
    let dir = temp_test_dir("extract");
    let archive_path = dir.path().join("data.rpa");
    let out_dir = dir.path().join("out");

    // Full 64-bit key (`>= 2^63`) exercises `BigInt` (`LONG1`) pickle deserialization.
    let key = 0xDEAD_BEEF_CAFE_BABE_u64;
    build_rpa3_archive(
        &archive_path,
        key,
        &[
            ("scripts/init.rpy", b"", b"label start:\n    return\n"),
            ("images/logo.txt", b"HDR:", b"PNG_PAYLOAD"),
        ],
    );

    let extractor = UnRPA::new(
        archive_path,
        ExtractOptions {
            output_dir: Some(out_dir.clone()),
            mkdir: true,
            jobs: Some(2),
            ..Default::default()
        },
    )
    .unwrap();
    extractor.extract_files().unwrap();

    assert_eq!(
        fs::read_to_string(out_dir.join("scripts/init.rpy")).unwrap(),
        "label start:\n    return\n"
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("images/logo.txt")).unwrap(),
        "HDR:PNG_PAYLOAD"
    );
}

#[test]
fn test_zip_slip_path_traversal_blocked() {
    let dir = temp_test_dir("zipslip");
    let archive_path = dir.path().join("malicious.rpa");
    let out_dir = dir.path().join("nested").join("out");

    build_rpa3_archive(
        &archive_path,
        0x1122_3344_5566_7788,
        &[("../pwned.txt", b"", b"malicious payload")],
    );

    let extractor = UnRPA::new(
        archive_path,
        ExtractOptions {
            output_dir: Some(out_dir),
            mkdir: true,
            jobs: Some(1),
            ..Default::default()
        },
    )
    .unwrap();

    let result = extractor.extract_files();
    assert!(result.is_err());
    assert!(!dir.path().join("nested").join("pwned.txt").exists());
}

#[test]
fn test_zix_obfuscation_and_pyo_scanner() {
    assert_eq!(obfuscation_sha1("abc12345xyz"), 2_217_605);
    assert_eq!(obfuscation_offset(b"345fed12").unwrap(), 0x21345def);

    let original = b"0123456789abcdefTAIL";
    let mut buf = *original;
    let key = 0xCAFEBABE_DEADBEEF;
    obfuscation_run(&mut buf, key);
    assert_ne!(&buf[..16], &original[..16]);
    assert_eq!(&buf[16..], b"TAIL");
    obfuscation_run(&mut buf, key);
    assert_eq!(&buf, original);

    // Synthetic Python 3 `.pyo` stream (16-byte header + TYPE_SHORT_ASCII_INTERNED / TYPE_INT tags)
    let mut pyo = vec![0u8; 16];
    for s in ["verificationcode", "987654321", "sha1"] {
        pyo.push(0x5A);
        pyo.push(s.len() as u8);
        pyo.extend_from_slice(s.as_bytes());
    }
    pyo.push(0x69);
    pyo.extend_from_slice(&4096i32.to_le_bytes());

    let (strings, ints) = scan_pyo_constants(&pyo);
    assert!(strings.contains(&"verificationcode".to_string()));
    assert!(strings.contains(&"987654321".to_string()));
    assert!(strings.contains(&"sha1".to_string()));
    assert_eq!(ints, vec![4096]);
}

#[test]
fn test_cli_list_and_error_exit_codes() {
    let dir = temp_test_dir("cli");
    let archive_path = dir.path().join("sample.rpa");
    let payload = vec![b'A'; 2048];
    build_rpa3_archive(
        &archive_path,
        0x0102_0304_0506_0708,
        &[("audio/bgm.ogg", b"", &payload)],
    );

    let bin = env!("CARGO_BIN_EXE_unrpa");
    let archive_str = archive_path.to_str().unwrap();

    let list_out = Command::new(bin)
        .args(["-l", archive_str])
        .output()
        .unwrap();
    assert!(
        list_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&list_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&list_out.stdout);
    let stderr = String::from_utf8_lossy(&list_out.stderr);
    assert!(stdout.contains("audio/bgm.ogg"));
    assert!(stderr.contains("Format  : RPA-3.0"));
    assert!(stderr.contains("Files   : 1 (2.00 KiB)"));
    assert!(!stderr.contains("/ 2048 B"));

    let verbose_out = Command::new(bin)
        .args(["-v", "-l", archive_str])
        .output()
        .unwrap();
    assert!(verbose_out.status.success());
    let verbose_stderr = String::from_utf8_lossy(&verbose_out.stderr);
    assert!(verbose_stderr.contains("Files   : 1 (2.00 KiB / 2048 B)"));

    let silent_out = Command::new(bin)
        .args(["-s", "-l", archive_str])
        .output()
        .unwrap();
    assert!(silent_out.status.success());
    assert!(silent_out.stderr.is_empty());
    assert!(String::from_utf8_lossy(&silent_out.stdout).contains("audio/bgm.ogg"));

    let missing_out = Command::new(bin)
        .arg(dir.path().join("does_not_exist.rpa"))
        .output()
        .unwrap();
    assert!(!missing_out.status.success());
}

fn build_rpa1_archive(rpi_path: &Path, rpa_path: &Path, entries: &[(&str, &[u8], &[u8])]) {
    let mut data = Vec::new();
    let mut index: BTreeMap<String, Vec<RawIndexPart>> = BTreeMap::new();

    for &(name, prefix, body) in entries {
        let offset = data.len() as u64;
        data.extend_from_slice(body);
        let total_len = (prefix.len() + body.len()) as u64;

        let part = if prefix.is_empty() {
            RawIndexPart::Simple(offset, total_len)
        } else {
            RawIndexPart::Complex(offset, total_len, prefix.to_vec())
        };
        index.insert(name.to_owned(), vec![part]);
    }

    let pickled = serde_pickle::to_vec(&index, serde_pickle::SerOptions::new()).unwrap();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&pickled).unwrap();
    let compressed_index = encoder.finish().unwrap();

    fs::write(rpi_path, compressed_index).unwrap();
    fs::write(rpa_path, data).unwrap();
}

#[test]
fn test_rpa1_paired_rpi_and_rpa_extraction() {
    let dir = temp_test_dir("rpa1");
    let rpi_path = dir.path().join("archive.rpi");
    let rpa_path = dir.path().join("archive.rpa");
    let out_dir = dir.path().join("out");

    build_rpa1_archive(
        &rpi_path,
        &rpa_path,
        &[
            ("script.rpy", b"", b"label main:\n    pass\n"),
            ("data.bin", b"PRE:", b"BODY_DATA"),
        ],
    );

    let extractor = UnRPA::new(
        rpi_path,
        ExtractOptions {
            output_dir: Some(out_dir.clone()),
            mkdir: true,
            jobs: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    extractor.extract_files().unwrap();

    assert_eq!(
        fs::read_to_string(out_dir.join("script.rpy")).unwrap(),
        "label main:\n    pass\n"
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("data.bin")).unwrap(),
        "PRE:BODY_DATA"
    );
}

#[test]
fn test_cli_extract_and_flag_validation() {
    let dir = temp_test_dir("cli_flags");
    let archive_path = dir.path().join("sample.rpa");
    let out_dir = dir.path().join("extracted");

    build_rpa3_archive(
        &archive_path,
        0x0102_0304_0506_0708,
        &[("audio/bgm.ogg", b"", b"OggS")],
    );

    let bin = env!("CARGO_BIN_EXE_unrpa");
    let archive_str = archive_path.to_str().unwrap();
    let out_str = out_dir.to_str().unwrap();

    let extract_out = Command::new(bin)
        .args(["-m", "-p", out_str, "--force", "rpa-3.0", archive_str])
        .output()
        .unwrap();
    assert!(
        extract_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&extract_out.stderr)
    );
    assert_eq!(fs::read(out_dir.join("audio/bgm.ogg")).unwrap(), b"OggS");

    let mkdir_no_path = Command::new(bin)
        .args(["-m", archive_str])
        .output()
        .unwrap();
    assert!(!mkdir_no_path.status.success());

    let path_with_list = Command::new(bin)
        .args(["-l", "-p", out_str, archive_str])
        .output()
        .unwrap();
    assert!(!path_with_list.status.success());

    let offset_no_key = Command::new(bin)
        .args(["-o", "42", archive_str])
        .output()
        .unwrap();
    assert!(!offset_no_key.status.success());
}
