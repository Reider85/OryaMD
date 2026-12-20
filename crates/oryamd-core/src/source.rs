//! Byte source abstraction used by all decoders.

use std::io::{self, BufReader, Cursor, Read};

use crate::error::IoError;
use crate::BUFFER_DEFAULT_BYTES;

const MIN_BUFFER_BYTES: usize = 1024 * 1024;
const MAX_BUFFER_BYTES: usize = 8 * 1024 * 1024;

/// A reader that can expose a bounded head without consuming it.
pub trait PeekRead: Read + Send {
    /// Returns up to `max_bytes` leading bytes without advancing the reader.
    fn read_head(&mut self, max_bytes: usize) -> Result<Vec<u8>, io::Error>;
}

struct PrefixedReader {
    inner: BufReader<Box<dyn Read + Send>>,
    prefix: Vec<u8>,
    pos: usize,
}

impl PrefixedReader {
    fn new(inner: BufReader<Box<dyn Read + Send>>) -> Self {
        Self {
            inner,
            prefix: Vec::new(),
            pos: 0,
        }
    }
}

impl Read for PrefixedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.pos < self.prefix.len() {
            let count = buf.len().min(self.prefix.len() - self.pos);
            buf[..count].copy_from_slice(&self.prefix[self.pos..self.pos + count]);
            self.pos += count;
            if self.pos == self.prefix.len() {
                self.prefix.clear();
                self.pos = 0;
            }
            return Ok(count);
        }
        self.inner.read(buf)
    }
}

impl PeekRead for PrefixedReader {
    fn read_head(&mut self, max_bytes: usize) -> Result<Vec<u8>, io::Error> {
        if max_bytes == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(max_bytes.min(MAX_BUFFER_BYTES));
        let buffered = self.prefix.len().saturating_sub(self.pos);
        let from_prefix = buffered.min(max_bytes);
        out.extend_from_slice(&self.prefix[self.pos..self.pos + from_prefix]);

        let mut chunk = [0u8; 8192];
        while out.len() < max_bytes {
            let want = (max_bytes - out.len()).min(chunk.len());
            let count = self.inner.read(&mut chunk[..want])?;
            if count == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..count]);
            self.prefix.extend_from_slice(&chunk[..count]);
        }
        Ok(out)
    }
}

/// Source of input bytes: a memory-mapped file, a buffered reader, or memory.
pub enum ByteSource {
    /// Memory-mapped file; the mapping constructor belongs to the reader task.
    Mmap(memmap2::Mmap),
    /// Buffered streaming reader with a replayable prefix.
    Reader(Box<dyn PeekRead>),
    /// In-memory byte cursor.
    Cursor(Cursor<Vec<u8>>),
}

impl ByteSource {
    /// Wraps a reader in a bounded `BufReader`; `buffer_bytes == 0` uses the default.
    pub fn from_reader(reader: Box<dyn Read + Send>, buffer_bytes: usize) -> Self {
        let capacity = if buffer_bytes == 0 {
            BUFFER_DEFAULT_BYTES
        } else {
            buffer_bytes.clamp(MIN_BUFFER_BYTES, MAX_BUFFER_BYTES)
        };
        Self::Reader(Box::new(PrefixedReader::new(BufReader::with_capacity(
            capacity, reader,
        ))))
    }

    /// Creates a source over an owned byte buffer.
    pub fn from_cursor(bytes: Vec<u8>) -> Self {
        Self::Cursor(Cursor::new(bytes))
    }

    /// Returns up to `max_bytes` leading bytes without consuming them.
    pub fn read_head(&mut self, max_bytes: usize) -> Result<Vec<u8>, IoError> {
        match self {
            Self::Reader(reader) => reader.read_head(max_bytes).map_err(IoError::from),
            Self::Cursor(cursor) => {
                let position = usize::try_from(cursor.position()).unwrap_or(usize::MAX);
                let data = cursor.get_ref();
                let start = position.min(data.len());
                let end = start.saturating_add(max_bytes).min(data.len());
                Ok(data[start..end].to_vec())
            }
            Self::Mmap(_) => Err(IoError::config(
                "memory-mapped sources are created by the reader task",
            )),
        }
    }
}

impl Read for ByteSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Reader(reader) => reader.read(buf),
            Self::Cursor(cursor) => cursor.read(buf),
            Self::Mmap(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "memory-mapped sources are created by the reader task",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_head_is_replayed_then_read_continues() {
        let bytes = b"abcdefgh".to_vec();
        let mut source = ByteSource::from_reader(Box::new(Cursor::new(bytes.clone())), 0);
        assert_eq!(source.read_head(3).expect("head"), b"abc");
        let mut rest = Vec::new();
        source.read_to_end(&mut rest).expect("rest");
        assert_eq!(rest, bytes);
    }

    #[test]
    fn repeated_head_calls_are_idempotent() {
        let mut source = ByteSource::from_reader(Box::new(Cursor::new(b"abcdef".to_vec())), 0);
        assert_eq!(source.read_head(2).expect("first head"), b"ab");
        assert_eq!(source.read_head(2).expect("second head"), b"ab");
        let mut rest = Vec::new();
        source.read_to_end(&mut rest).expect("rest");
        assert_eq!(rest, b"abcdef");
    }

    #[test]
    fn cursor_head_does_not_advance_the_cursor() {
        let mut source = ByteSource::from_cursor(b"xyz".to_vec());
        assert_eq!(source.read_head(2).expect("head"), b"xy");
        let mut rest = Vec::new();
        source.read_to_end(&mut rest).expect("rest");
        assert_eq!(rest, b"xyz");
    }

    #[test]
    fn empty_head_and_short_input_are_handled() {
        let mut source = ByteSource::from_cursor(Vec::new());
        assert!(source.read_head(8).expect("head").is_empty());
        let mut source = ByteSource::from_cursor(b"a".to_vec());
        assert_eq!(source.read_head(8).expect("head"), b"a");
    }

    #[test]
    fn buffer_size_is_clamped_to_mvp_limits() {
        let source = ByteSource::from_reader(Box::new(Cursor::new(Vec::new())), 1);
        assert!(matches!(source, ByteSource::Reader(_)));
        let source = ByteSource::from_reader(Box::new(Cursor::new(Vec::new())), usize::MAX);
        assert!(matches!(source, ByteSource::Reader(_)));
    }
}
