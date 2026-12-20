//! Plain-text decoder identity and sniffing for the MVP reader task.

use oryamd_core::{ByteSource, DecodeCfg, DecodeError, FileFormat, IrStream, Unsupported};

use crate::detect::{classify_head, format_id};

/// Decoder for plain text input.
pub struct TxtDecoder;

impl TxtDecoder {
    /// Creates a TXT decoder.
    pub fn new() -> Self {
        Self
    }
}

impl Default for TxtDecoder {
    fn default() -> Self {
        Self
    }
}

impl crate::Decoder for TxtDecoder {
    fn id(&self) -> &'static str {
        format_id(FileFormat::Txt)
    }

    fn sniff(&self, head: &[u8], ext: Option<&str>) -> bool {
        classify_head(head, ext).is_ok_and(|format| format == FileFormat::Txt)
    }

    fn decode(&self, _src: ByteSource, _cfg: &DecodeCfg) -> Result<IrStream, DecodeError> {
        Err(DecodeError::Unsupported(Unsupported::Format(
            "txt decoding is implemented in E2".into(),
        )))
    }
}
