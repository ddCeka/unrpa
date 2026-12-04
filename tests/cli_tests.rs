use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use unrpa::archive::{ArchiveVersion, RawIndexPart};
use unrpa::error::UnRPAError;
use unrpa::extractors::UnRPA;
use unrpa::zix::{obfuscation_offset, obfuscation_run, obfuscation_sha1, scan_pyo_constants};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_test_dir(prefix: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("unrpa_test_{}_{}_{}", prefix, std::process::id(), id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("failed to create temp test dir");
    dir
}

fn build_rpa3_archive(path: &Path, key: u64, entries: &[(&str, &[u8], &[u8])]) {
    let mut file = File::create(path).expect("failed to create archive");
    // Reserve fixed-width header (RPA-3.0 + 16-hex offset + 16-hex key + newline = 42 bytes).
    file.write_all(&[b' '; 41]).unwrap();
    file.write_all(b"
").unwrap();

    let mut current_offset: u64 = 42;
    let mut index: BTreeMap<String, Vec<RawIndexPart>> = BTreeMap::new();

    for &(name, prefix, body) in entries {
        file.write_all(body).unwrap();
        let total_len = (prefix.len() + body.len()) as u64;
        let obf_offset = current_offset ^ key;
        let obf_len = total_len ^ key;

        let part = if prefix.is_empty() {
            RawIndexPart::Simple(obf_offset, obf_len)
        } else {
            RawIndexPart::Complex(obf_offset, obf_len, prefix.to_vec())
        };

        index.insert(name.to_string(), vec![part]);
        current_offset += body.len() as u64;
    }

    let index_offset = current_offset;
    let pickled = serde_pickle::to_vec(&index, serde_pickle::SerOptions::new()).unwrap();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&pickled).unwrap();
    let compressed = encoder.finish().unwrap();
    file.write_all(&compressed).unwrap();

    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0)).unwrap();
    let header = format!("RPA-3.0 {:016x} {:016x}
", index_offset, key);
    assert_eq!(header.len(), 42);
    file.write_all(header.as_bytes()).unwrap();
}

#[test]
fn test_archive_version_detection() {
    let dir = temp_test_dir("detect");

    let rpa3_path = dir.join("game.rpa");
    build_rpa3_archive(&rpa3_path, 0x12345678, &[("hello.txt", b"", b"world")]);
    let extractor = UnRPA::new(rpa3_path, None, 0, false, None, false, None, Some(1)).unwrap();
    assert_eq!(extractor.detect_version().unwrap(), ArchiveVersion::Rpa3);

    let rpa2_path = dir.join("legacy.rpa");
    fs::write(&rpa2_path, b"RPA-2.0 0000000000000020
").unwrap();
    let extractor2 = UnRPA::new(rpa2_path, None, 0, false, None, false, None, Some(1)).unwrap();
    assert_eq!(extractor2.detect_version().unwrap(), ArchiveVersion::Rpa2);

    let rpi_path = dir.join("old.rpi");
    fs::write(&rpi_path, b"dummy").unwrap();
    let extractor1 = UnRPA::new(rpi_path, None, 0, false, None, false, None, Some(1)).unwrap();
    assert_eq!(extractor1.detect_version().unwrap(), ArchiveVersion::Rpa1);

    let bad_path = dir.join("unknown.rpa");
    fs::write(&bad_path, b"NOT-AN-RPA-FILE
").unwrap();
    let extractor_bad = UnRPA::new(bad_path, None, 0, false, None, false, None, Some(1)).unwrap();
    assert!(matches!(extractor_bad.detect_version(), Err(UnRPAError::UnknownArchive(_))));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_rpa3_extraction_with_prefixes() {
    let dir = temp_test_dir("extract");
    let archive_path = dir.join("data.rpa");
    let out_dir = dir.join("extracted");

    build_rpa3_archive(
        &archive_path,
        0xDEADBEEFCAFEBABE,
        &[
            ("script.rpy", b"", b"label start:
    return
"),
            ("images/logo.bin", b"PNG_", b"DATA_PAYLOAD"),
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
        fs::read_to_string(out_dir.join("script.rpy")).unwrap(),
        "label start:
    return
"
    );
    assert_eq!(
        fs::read(out_dir.join("images").join("logo.bin")).unwrap(),
        b"PNG_DATA_PAYLOAD"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_zip_slip_path_traversal_blocked() {
    let dir = temp_test_dir("zipslip");
    let archive_path = dir.join("malicious.rpa");
    let out_dir = dir.join("nested").join("output");

    build_rpa3_archive(
        &archive_path,
        0x42424242,
        &[("../escaped.txt", b"", b"malicious payload")],
    );

    let extractor = UnRPA::new(
        archive_path,
        Some(out_dir.clone()),
        0,
        true,
        None,
        false,
        None,
        Some(1),
    )
    .unwrap();

    let res = extractor.extract_files();
    assert!(res.is_err());
    assert!(!dir.join("nested").join("escaped.txt").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_zix_obfuscation_and_pyo_scanner() {
    assert_eq!(obfuscation_sha1("12345"), 2_217_633);
    assert_eq!(obfuscation_offset(b"00112233").unwrap(), 0x3322001132);

    let original = b"0123456789ABCDEF";
    let mut buf = *original;
    let key = 0x0102030405060708;
    obfuscation_run(&mut buf, key);
    assert_ne!(&buf, original);
    obfuscation_run(&mut buf, key);
    assert_eq!(&buf, original);

    let mut pyo_blob = vec![0u8; 16];
    // Marshal tags: `Z` (0x5A) = short ASCII interned, `z` (0x7A) = short ASCII, `i` (0x69) = 32-bit int.
    for word in ["verificationcode", "987654", "sha1"] {
        pyo_blob.push(0x5A);
        pyo_blob.push(word.len() as u8);
        pyo_blob.extend_from_slice(word.as_bytes());
    }
    pyo_blob.push(0x69);
    pyo_blob.extend_from_slice(&1024i32.to_le_bytes());

    let (strings, ints) = scan_pyo_constants(&pyo_blob);
    assert_eq!(strings, vec!["verificationcode", "987654", "sha1"]);
    assert_eq!(ints, vec![1024]);
}

#[test]
fn test_cli_list_and_error_exit_codes() {
    let dir = temp_test_dir("cli");
    let archive_path = dir.join("cli_test.rpa");
    build_rpa3_archive(
        &archive_path,
        0x99887766,
        &[("b.txt", b"", b"2"), ("a.txt", b"", b"1")],
    );

    let bin = env!("CARGO_BIN_EXE_unrpa");
    let list_out = Command::new(bin)
        .args(["-l", archive_path.to_str().unwrap()])
        .output()
        .expect("failed to execute binary");

    assert!(
        list_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&list_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&list_out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["a.txt", "b.txt"]);

    let err_out = Command::new(bin)
        .arg(dir.join("missing.rpa"))
        .output()
        .expect("failed to execute binary");
    assert!(!err_out.status.success());

    let _ = fs::remove_dir_all(&dir);
}
