use crate::error::UnRPAError;
use std::fs;
use std::io::BufRead;
use std::path::Path;

const LOADER_NAME: &str = "loader.pyo";

const MAGIC_KEYS: [u64; 7] = [
    3621826839565189698,
    8167163782024462963,
    5643161164948769306,
    4940859562182903807,
    2672489546482320731,
    8917212212349173728,
    7093854916990953299,
];

#[derive(Clone)]
enum RefValue {
    Str(String),
    Int(i32),
}

pub fn obfuscation_sha1(code: &str) -> u64 {
    let digits: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    let base: u128 = digits.parse().unwrap_or(0) + 102_464_652_121_606_009;
    let cube_root = (base as f64).cbrt().round() as u64;
    (cube_root / 23) * 109
}

pub fn obfuscation_offset(value: &[u8]) -> Result<u64, UnRPAError> {
    if value.len() < 8 {
        return Err(UnRPAError::InvalidArchiveFormat("ZiX header token too short".into()));
    }
    let reordered = [
        value[7], value[6], value[0], value[1], value[2], value[5], value[4], value[3],
    ];
    let hex_str = std::str::from_utf8(&reordered)
        .map_err(|_| UnRPAError::InvalidArchiveFormat("Invalid UTF-8 in ZiX offset".into()))?;
    u64::from_str_radix(hex_str, 16)
        .map_err(|e| UnRPAError::InvalidArchiveFormat(e.to_string()))
}

pub fn obfuscation_run(data: &mut [u8], key: u64) {
    for (idx, chunk) in data.chunks_exact_mut(8).enumerate() {
        let mk = MAGIC_KEYS[idx % MAGIC_KEYS.len()];
        let part = u64::from_le_bytes(chunk.try_into().unwrap());
        let decoded = mk ^ key ^ part;
        chunk.copy_from_slice(&decoded.to_le_bytes());
    }
}

/// Scans Python 2.7 / 3.x `.pyo` marshal bytecode without relying on a specific Python runtime.
pub fn scan_pyo_constants(data: &[u8]) -> (Vec<String>, Vec<i32>) {
    let mut strings = Vec::new();
    let mut ints = Vec::new();
    let mut refs: Vec<RefValue> = Vec::new();
    let n = data.len();

    // `.pyo` headers vary in length (8, 12, or 16 bytes) across Python versions.
    for start in [8usize, 12, 16] {
        if start >= n {
            continue;
        }
        let mut pos = start;
        strings.clear();
        ints.clear();
        refs.clear();

        while pos < n {
            let raw_tag = data[pos];
            pos += 1;
            let flagged = (raw_tag & 0x80) != 0;
            let tag = raw_tag & 0x7F;

            match tag {
                0x69 => {
                    if pos + 4 <= n {
                        let val = i32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
                        pos += 4;
                        ints.push(val);
                        if flagged {
                            refs.push(RefValue::Int(val));
                        }
                    }
                }
                0x73 | 0x74 | 0x75 => {
                    if pos + 4 <= n {
                        let length = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
                        pos += 4;
                        if length <= n - pos {
                            let s = String::from_utf8_lossy(&data[pos..pos + length]).into_owned();
                            pos += length;
                            strings.push(s.clone());
                            if flagged || tag == 0x74 {
                                refs.push(RefValue::Str(s));
                            }
                        }
                    }
                }
                0x7A | 0x5A => {
                    if pos < n {
                        let length = data[pos] as usize;
                        pos += 1;
                        if pos + length <= n {
                            let s: String = data[pos..pos + length].iter().map(|&b| b as char).collect();
                            pos += length;
                            strings.push(s.clone());
                            if flagged || tag == 0x5A {
                                refs.push(RefValue::Str(s));
                            }
                        }
                    }
                }
                0x72 | 0x52 => {
                    if pos + 4 <= n {
                        let idx = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
                        pos += 4;
                        if let Some(RefValue::Str(s)) = refs.get(idx) {
                            strings.push(s.clone());
                        }
                    }
                }
                _ => {}
            }
        }

        if strings.iter().any(|s| s == "verificationcode") && strings.iter().any(|s| s == "sha1") {
            return (strings, ints);
        }
    }

    (strings, ints)
}

pub fn inspect_zix_loader(
    archive_path: &Path,
    need_read_len: bool,
) -> Result<(u64, Option<usize>), UnRPAError> {
    let parent = archive_path.parent().unwrap_or_else(|| Path::new("."));
    let loader_path = parent.join(LOADER_NAME);
    if !loader_path.is_file() {
        return Err(UnRPAError::LoaderRequired(loader_path));
    }

    let raw_bytes = fs::read(&loader_path)?;
    let (strings, ints) = scan_pyo_constants(&raw_bytes);
    let mut vc_str: Option<&str> = None;

    'outer: for (idx, val) in strings.iter().enumerate() {
        if val == "sha1" {
            for offset in [-2isize, -1, 1, 2] {
                let cand_idx = idx as isize + offset;
                if cand_idx >= 0 && (cand_idx as usize) < strings.len() {
                    let cand = strings[cand_idx as usize].as_str();
                    let is_noise = matches!(
                        cand,
                        "verificationcode" | "sha1" | "_string" | "run" | "read" | "rv"
                    );
                    if !is_noise && cand.len() >= 4 {
                        vc_str = Some(cand);
                        break 'outer;
                    }
                }
            }
        }
    }

    if vc_str.is_none() {
        vc_str = strings
            .iter()
            .find(|s| s.len() <= 128 && s.chars().filter(|c| c.is_ascii_digit()).count() >= 4)
            .map(|s| s.as_str());
    }

    let code = vc_str.ok_or(UnRPAError::IncorrectLoader)?;

    let read_len = if need_read_len {
        let len = ints
            .into_iter()
            .find(|&i| (8..=10_485_760).contains(&i) && i % 8 == 0)
            .ok_or(UnRPAError::IncorrectLoader)?;
        Some(len as usize)
    } else {
        None
    };

    Ok((obfuscation_sha1(code), read_len))
}

pub fn find_zix_offset<R: BufRead>(mut reader: R) -> Result<u64, UnRPAError> {
    let mut line = Vec::new();
    reader.read_until(b'
', &mut line)?;
    let last_token = line
        .split(|b| b.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .last()
        .ok_or_else(|| UnRPAError::InvalidArchiveFormat("Empty ZiX header line".into()))?;
    obfuscation_offset(last_token)
}
