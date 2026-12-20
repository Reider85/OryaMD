//! Delimiter-separated decoder identity and sniffing for the MVP reader task.

use oryamd_core::{ByteSource, DecodeCfg, DecodeError, FileFormat, IrStream, Unsupported};

use crate::detect::{classify_head, format_id};

/// Decoder for CSV input.
pub struct CsvDecoder;

impl CsvDecoder {
    /// Creates a CSV decoder.
    pub fn new() -> Self {
        Self
    }
}

impl Default for CsvDecoder {
    fn default() -> Self {
        Self
    }
}

impl crate::Decoder for CsvDecoder {
    fn id(&self) -> &'static str {
        format_id(FileFormat::Csv)
    }

    fn sniff(&self, head: &[u8], ext: Option<&str>) -> bool {
        classify_head(head, ext).is_ok_and(|format| format == FileFormat::Csv)
    }

    fn decode(&self, _src: ByteSource, _cfg: &DecodeCfg) -> Result<IrStream, DecodeError> {
        Err(DecodeError::Unsupported(Unsupported::Format(
            "csv decoding is implemented in E2".into(),
        )))
    }
}
