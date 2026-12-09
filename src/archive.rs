use crate::error::UnRPAError;
use crate::zix;
use clap::ValueEnum;
use clap::builder::PossibleValue;
use positioned_io::ReadAt;
use serde::ser::SerializeTuple;
use serde::{Serialize, Serializer};
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum RawIndexPart {
    Simple(u64, u64),
    Complex(u64, u64, Vec<u8>),
}

impl Serialize for RawIndexPart {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Simple(offset, length) => {
                let mut tup = serializer.serialize_tuple(2)?;
                tup.serialize_element(offset)?;
                tup.serialize_element(length)?;
                tup.end()
            }
            Self::Complex(offset, length, prefix) => {
                let mut tup = serializer.serialize_tuple(3)?;
                tup.serialize_element(offset)?;
                tup.serialize_element(length)?;
                tup.serialize_element(&BytesWrapper(prefix))?;
                tup.end()
            }
        }
    }
}

struct BytesWrapper<'a>(&'a [u8]);

impl Serialize for BytesWrapper<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

#[derive(Debug, Clone)]
pub struct ComplexIndexPart {
    pub offset: u64,
    pub length: u64,
    pub prefix: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveVersion {
    Rpa1,
    Rpa2,
    Rpa3,
    Alt1,
    Rpa32,
    Rpa40,
    Zix12A,
    /// Stores `(key, read_amount)` once `find_offset_and_key` inspects `loader.pyo`.
    Zix12B {
        details: Option<(u64, usize)>,
    },
}

impl ValueEnum for ArchiveVersion {
    fn value_variants<'a>() -> &'a [Self] {
        Self::ALL
    }

    fn to_possible_value(&self) -> Option<PossibleValue> {
        Some(PossibleValue::new(self.name()))
    }
}

impl ArchiveVersion {
    pub const ALL: &'static [ArchiveVersion] = &[
        Self::Rpa1,
        Self::Rpa2,
        Self::Rpa3,
        Self::Alt1,
        Self::Zix12A,
        Self::Zix12B { details: None },
        Self::Rpa32,
        Self::Rpa40,
    ];

    pub fn name(&self) -> &'static str {
        match self {
            Self::Rpa1 => "RPA-1.0",
            Self::Rpa2 => "RPA-2.0",
            Self::Rpa3 => "RPA-3.0",
            Self::Alt1 => "ALT-1.0",
            Self::Rpa32 => "RPA-3.2",
            Self::Rpa40 => "RPA-4.0",
            Self::Zix12A => "ZiX-12A",
            Self::Zix12B { .. } => "ZiX-12B",
        }
    }

    pub fn data_path(&self, archive_path: &Path) -> PathBuf {
        match self {
            Self::Rpa1 => archive_path.with_extension("rpa"),
            _ => archive_path.to_path_buf(),
        }
    }

    pub fn detect(&self, extension: &str, first_line: &[u8]) -> bool {
        match self {
            Self::Rpa1 => extension.eq_ignore_ascii_case("rpi"),
            Self::Rpa2 => first_line.starts_with(b"RPA-2.0"),
            Self::Rpa3 => first_line.starts_with(b"RPA-3.0"),
            Self::Alt1 => first_line.starts_with(b"ALT-1.0"),
            Self::Rpa32 => first_line.starts_with(b"RPA-3.2"),
            Self::Rpa40 => first_line.starts_with(b"RPA-4.0"),
            Self::Zix12A => first_line.starts_with(b"ZiX-12A"),
            Self::Zix12B { .. } => first_line.starts_with(b"ZiX-12B"),
        }
    }

    pub fn looks_like_rpa3(first_line: &[u8]) -> bool {
        let Ok(line) = std::str::from_utf8(first_line) else {
            return false;
        };
        let parts: Vec<&str> = line.split_whitespace().collect();
        parts.len() == 3
            && !parts[0].is_empty()
            && u64::from_str_radix(parts[1], 16).is_ok()
            && u64::from_str_radix(parts[2], 16).is_ok()
    }

    pub fn find_offset_and_key<R: Read>(
        &mut self,
        archive: R,
        archive_path: &Path,
    ) -> Result<(u64, Option<u64>), UnRPAError> {
        let mut reader = BufReader::new(archive);
        let mut line = String::new();

        match self {
            Self::Rpa1 => Ok((0, None)),
            Self::Rpa2 => {
                reader.read_line(&mut line)?;
                let hex_str = line.get(8..).unwrap_or("").trim();
                let offset = u64::from_str_radix(hex_str, 16)
                    .map_err(|e| UnRPAError::InvalidArchiveFormat(e.to_string()))?;
                Ok((offset, None))
            }
            Self::Rpa3 | Self::Rpa32 | Self::Rpa40 => {
                reader.read_line(&mut line)?;
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() < 3 {
                    return Err(UnRPAError::InvalidArchiveFormat(
                        "Malformed RPA-3 header".into(),
                    ));
                }
                let offset = u64::from_str_radix(parts[1], 16)
                    .map_err(|e| UnRPAError::InvalidArchiveFormat(e.to_string()))?;
                let key = u64::from_str_radix(parts[2], 16)
                    .map_err(|e| UnRPAError::InvalidArchiveFormat(e.to_string()))?;
                Ok((offset, Some(key)))
            }
            Self::Alt1 => {
                const EXTRA_KEY: u64 = 0xDABE8DF0;
                reader.read_line(&mut line)?;
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() < 3 {
                    return Err(UnRPAError::InvalidArchiveFormat(
                        "Malformed ALT-1.0 header".into(),
                    ));
                }
                let key = u64::from_str_radix(parts[1], 16)
                    .map_err(|e| UnRPAError::InvalidArchiveFormat(e.to_string()))?
                    ^ EXTRA_KEY;
                let offset = u64::from_str_radix(parts[2], 16)
                    .map_err(|e| UnRPAError::InvalidArchiveFormat(e.to_string()))?;
                Ok((offset, Some(key)))
            }
            Self::Zix12A => {
                let (key, _) = zix::inspect_zix_loader(archive_path, false)?;
                let offset = zix::find_zix_offset(reader)?;
                Ok((offset, Some(key)))
            }
            Self::Zix12B { details } => {
                let (key, amount) = zix::inspect_zix_loader(archive_path, true)?;
                let read_len = amount.ok_or(UnRPAError::IncorrectLoader)?;
                *details = Some((key, read_len));
                let offset = zix::find_zix_offset(reader)?;
                Ok((offset, Some(key)))
            }
        }
    }

    pub fn postprocess<R: Read, W: Write>(
        &self,
        mut source: R,
        mut sink: W,
    ) -> Result<(), UnRPAError> {
        match self {
            Self::Zix12B { details } => {
                let (key, amount) = details.ok_or_else(|| {
                    UnRPAError::InvalidArchiveFormat(
                        "find_offset_and_key must be called before postprocess".into(),
                    )
                })?;
                let mut buf = vec![0u8; amount];
                let mut filled = 0;
                while filled < amount {
                    let n = source.read(&mut buf[filled..])?;
                    if n == 0 {
                        break;
                    }
                    filled += n;
                }
                buf.truncate(filled);
                zix::obfuscation_run(&mut buf, key);
                sink.write_all(&buf)?;
                io::copy(&mut source, &mut sink)?;
                Ok(())
            }
            _ => {
                io::copy(&mut source, &mut sink)?;
                Ok(())
            }
        }
    }
}

enum SegmentSource {
    Prefix(Cursor<Vec<u8>>),
    Archive { offset: u64, remaining: u64 },
}

/// Streams one or more archive segments seamlessly via `std::io::Read`.
pub struct ArchiveView<A> {
    archive: Arc<A>,
    segments: VecDeque<SegmentSource>,
}

impl<A: ReadAt> ArchiveView<A> {
    pub fn new(archive: Arc<A>, parts: Vec<ComplexIndexPart>) -> Self {
        let mut segments = VecDeque::with_capacity(parts.len() * 2);

        for part in parts {
            let prefix_len = part.prefix.len() as u64;
            if !part.prefix.is_empty() {
                segments.push_back(SegmentSource::Prefix(Cursor::new(part.prefix)));
            }
            let body_length = part.length.saturating_sub(prefix_len);
            if body_length > 0 {
                segments.push_back(SegmentSource::Archive {
                    offset: part.offset,
                    remaining: body_length,
                });
            }
        }

        Self { archive, segments }
    }
}

impl<A: ReadAt> Read for ArchiveView<A> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        while let Some(front) = self.segments.front_mut() {
            match front {
                SegmentSource::Prefix(cursor) => {
                    let n = cursor.read(buf)?;
                    if n > 0 {
                        return Ok(n);
                    }
                    self.segments.pop_front();
                }
                SegmentSource::Archive { offset, remaining } => {
                    if *remaining == 0 {
                        self.segments.pop_front();
                        continue;
                    }
                    let to_read = (buf.len() as u64).min(*remaining) as usize;
                    let n = self.archive.read_at(*offset, &mut buf[..to_read])?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "End of archive reached before the file should end.",
                        ));
                    }
                    *offset += n as u64;
                    *remaining -= n as u64;
                    if *remaining == 0 {
                        self.segments.pop_front();
                    }
                    return Ok(n);
                }
            }
        }

        Ok(0)
    }
}
