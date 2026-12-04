use crate::error::UnRPAError;
use crate::zix;
use positioned_io::ReadAt;
use serde::de::{self, Deserializer, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::path::Path;
use std::sync::Arc;

/// Accepts `u128`/`i128` via `FlexU64` because `serde-pickle` emits `BigInt` (`LONG1`) for values >= `2^63`.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum RawIndexPart {
    Simple(u64, u64),
    Complex(u64, u64, #[serde(with = "serde_bytes")] Vec<u8>),
}

struct FlexU64(u64);

impl<'de> Deserialize<'de> for FlexU64 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct U64Visitor;

        impl<'de> Visitor<'de> for U64Visitor {
            type Value = FlexU64;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an unsigned 64-bit integer")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(FlexU64(v))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                u64::try_from(v)
                    .map(FlexU64)
                    .map_err(|_| E::custom("negative integer in index"))
            }

            fn visit_u128<E: de::Error>(self, v: u128) -> Result<Self::Value, E> {
                u64::try_from(v)
                    .map(FlexU64)
                    .map_err(|_| E::custom("integer exceeds u64::MAX"))
            }

            fn visit_i128<E: de::Error>(self, v: i128) -> Result<Self::Value, E> {
                u64::try_from(v)
                    .map(FlexU64)
                    .map_err(|_| E::custom("integer out of u64 range"))
            }
        }

        deserializer.deserialize_any(U64Visitor)
    }
}

struct FlexBytes(Vec<u8>);

impl<'de> Deserialize<'de> for FlexBytes {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BytesVisitor;

        impl<'de> Visitor<'de> for BytesVisitor {
            type Value = FlexBytes;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a byte buffer or string")
            }

            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                Ok(FlexBytes(v.to_vec()))
            }

            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
                Ok(FlexBytes(v))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(FlexBytes(v.as_bytes().to_vec()))
            }
        }

        deserializer.deserialize_any(BytesVisitor)
    }
}

impl<'de> Deserialize<'de> for RawIndexPart {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct PartVisitor;

        impl<'de> Visitor<'de> for PartVisitor {
            type Value = RawIndexPart;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a 2- or 3-element RPA index tuple")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let FlexU64(offset) = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(0, &self))?;
                let FlexU64(length) = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(1, &self))?;

                match seq.next_element::<FlexBytes>()? {
                    Some(FlexBytes(prefix)) => Ok(RawIndexPart::Complex(offset, length, prefix)),
                    None => Ok(RawIndexPart::Simple(offset, length)),
                }
            }
        }

        deserializer.deserialize_seq(PartVisitor)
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
    /// `details` stores `(key, read_amount)` populated when `find_offset_and_key` parses `loader.pyo`.
    Zix12B { details: Option<(u64, usize)> },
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
                    return Err(UnRPAError::InvalidArchiveFormat("Malformed RPA-3 header".into()));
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
                    return Err(UnRPAError::InvalidArchiveFormat("Malformed ALT-1.0 header".into()));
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
                let amount = amount.ok_or(UnRPAError::IncorrectLoader)?;
                *details = Some((key, amount));
                let offset = zix::find_zix_offset(reader)?;
                Ok((offset, Some(key)))
            }
        }
    }

    pub fn postprocess<R: Read, W: Write>(&self, mut source: R, mut sink: W) -> Result<(), UnRPAError> {
        match self {
            Self::Zix12B { details } => {
                let (key, amount) = details.ok_or_else(|| {
                    UnRPAError::InvalidArchiveFormat(
                        "find_offset_and_key must be called before postprocess".into(),
                    )
                })?;

                let mut buf = vec![0u8; amount];
                let mut filled = 0;
                // Loop because `ArchiveView::read` yields one segment per call.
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

/// Concatenates in-memory prefix bytes and on-disk archive slices into a single `Read` stream.
pub struct ArchiveView<A> {
    archive: Arc<A>,
    segments: VecDeque<SegmentSource>,
}

impl<A: ReadAt> ArchiveView<A> {
    pub fn new(archive: Arc<A>, parts: &[ComplexIndexPart]) -> Self {
        let mut segments = VecDeque::new();

        for part in parts {
            let prefix_len = part.prefix.len() as u64;
            if !part.prefix.is_empty() {
                segments.push_back(SegmentSource::Prefix(Cursor::new(part.prefix.clone())));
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
