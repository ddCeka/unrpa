use crate::error::UnRPAError;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

pub const LOADER_NAME: &str = "loader.pyo";

const MAGIC_KEYS: [u64; 7] = [
    3621826839565189698,
    8167163782024462963,
    5643161164948769306,
    4940859562182903807,
    2672489546482320731,
    8917212212349173728,
    7093854916990953299,
];

/// Computes the ZiX verification key from the extracted verification code string.
pub fn obfuscation_sha1(code: &str) -> Result<u64, UnRPAError> {
    let digits: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    let parsed: u128 = digits
        .parse()
        .map_err(|_| UnRPAError::IncorrectLoader)?;
    let a = (parsed + 102_464_652_121_606_009) as f64;
    let cube_root = a.cbrt().round();
    Ok(((cube_root / 23.0) * 109.0) as u64)
}

/// Decodes the obfuscated hex offset from the ZiX archive header line.
pub fn obfuscation_offset(value: &[u8]) -> Result<u64, UnRPAError> {
    if value.len() < 8 {
        return Err(UnRPAError::InvalidArchiveFormat(
            "ZiX header offset token is too short".into(),
        ));
    }
    // Mirrors Python: value[7:5:-1] + value[:3] + value[5:2:-1]
    let reordered = [
        value[7], value[6], value[0], value[1], value[2], value[5], value[4], value[3],
    ];
    let hex_str = std::str::from_utf8(&reordered)
        .map_err(|_| UnRPAError::InvalidArchiveFormat("Invalid UTF-8 in ZiX offset".into()))?;
    u64::from_str_radix(hex_str, 16)
        .map_err(|e| UnRPAError::InvalidArchiveFormat(format!("Invalid ZiX hex offset: {e}")))
}

/// Applies 64-bit cyclic XOR deobfuscation in place across 8-byte chunks.
pub fn obfuscation_run(data: &mut [u8], key: u64) {
    for (chunk, &magic) in data
        .chunks_exact_mut(8)
        .zip(MAGIC_KEYS.iter().cycle())
    {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        let decoded = magic ^ key ^ word;
        chunk.copy_from_slice(&decoded.to_le_bytes());
    }
}

enum MarshalRef {
    Str(String),
    Int(i32),
}

/// Version-independent binary scanner for Python 2.7 / 3.x `.pyo` marshal streams.
pub fn scan_pyo_constants(data: &[u8]) -> (Vec<String>, Vec<i32>) {
    let mut strings = Vec::new();
    let mut ints = Vec::new();
    let mut refs: Vec<MarshalRef> = Vec::new();
    let n = data.len();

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
                // TYPE_INT ('i')
                0x69 => {
                    if pos + 4 <= n {
                        let val = i32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
                        pos += 4;
                        ints.push(val);
                        if flagged {
                            refs.push(MarshalRef::Int(val));
                        }
                    }
                }
                // TYPE_STRING ('s'), TYPE_INTERNED ('t'), TYPE_UNICODE ('u')
                0x73 | 0x74 | 0x75 => {
                    if pos + 4 <= n {
                        let length =
                            u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
                        pos += 4;
                        if length <= n - pos {
                            let s = String::from_utf8_lossy(&data[pos..pos + length]).into_owned();
                            pos += length;
                            strings.push(s.clone());
                            if flagged || tag == 0x74 {
                                refs.push(MarshalRef::Str(s));
                            }
                        }
                    }
                }
                // TYPE_SHORT_ASCII ('z'), TYPE_SHORT_ASCII_INTERNED ('Z')
                0x7A | 0x5A => {
                    if pos < n {
                        let length = data[pos] as usize;
                        pos += 1;
                        if pos + length <= n {
                            // Latin-1 byte-to-char mapping
                            let s: String = data[pos..pos + length]
                                .iter()
                                .map(|&b| b as char)
                                .collect();
                            pos += length;
                            strings.push(s.clone());
                            if flagged || tag == 0x5A {
                                refs.push(MarshalRef::Str(s));
                            }
                        }
                    }
                }
                // TYPE_REF ('r') and TYPE_STRINGREF ('R', Python 2.7)
                0x72 | 0x52 => {
                    if pos + 4 <= n {
                        let idx =
                            u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
                        pos += 4;
                        if let Some(MarshalRef::Str(s)) = refs.get(idx) {
                            strings.push(s.clone());
                        }
                    }
                }
                _ => {}
            }
        }

        if strings.iter().any(|s| s == "verificationcode")
            && strings.iter().any(|s| s == "sha1")
        {
            return (strings, ints);
        }
    }

    (strings, ints)
}

/// Extracts ZiX `verificationcode` key and optional read length from `loader.pyo`.
pub fn inspect_zix_loader(
    archive_path: &Path,
    need_read_len: bool,
) -> Result<(u64, Option<usize>), UnRPAError> {
    let loader_path = archive_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(LOADER_NAME);

    if !loader_path.is_file() {
        return Err(UnRPAError::LoaderRequired(loader_path));
    }

    let raw_bytes = fs::read(&loader_path)?;
    let (strings, ints) = scan_pyo_constants(&raw_bytes);

    let ignored = ["verificationcode", "sha1", "_string", "run", "read", "rv"];
    let mut vc_str: Option<&str> = None;

    for (idx, val) in strings.iter().enumerate() {
        if val == "sha1" {
            for offset in [-2isize, -1, 1, 2] {
                let cand_idx = idx as isize + offset;
                if cand_idx >= 0 && (cand_idx as usize) < strings.len() {
                    let cand = strings[cand_idx as usize].as_str();
                    if !ignored.contains(&cand) && cand.len() >= 4 {
                        vc_str = Some(cand);
                        break;
                    }
                }
            }
            if vc_str.is_some() {
                break;
            }
        }
    }

    if vc_str.is_none() {
        vc_str = strings
            .iter()
            .find(|s| s.len() <= 128 && s.chars().filter(|c| c.is_ascii_digit()).count() >= 4)
            .map(String::as_str);
    }

    let code = vc_str.ok_or(UnRPAError::IncorrectLoader)?;
    let key = obfuscation_sha1(code)?;

    let read_len = if need_read_len {
        let valid_len = ints
            .into_iter()
            .find(|&i| (8..=10_485_760).contains(&i) && i % 8 == 0)
            .ok_or(UnRPAError::IncorrectLoader)?;
        Some(valid_len as usize)
    } else {
        None
    };

    Ok((key, read_len))
}

/// Reads the header line from a ZiX archive and decodes its index offset.
pub fn find_zix_offset<R: Read>(archive: R) -> Result<u64, UnRPAError> {
    let mut reader = BufReader::new(archive);
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line)?;

    let last_token = line
        .split(|b| b.is_ascii_whitespace())
        .filter(|tok| !tok.is_empty())
        .last()
        .ok_or_else(|| UnRPAError::InvalidArchiveFormat("Empty ZiX header line".into()))?;

    obfuscation_offset(last_token)
}
