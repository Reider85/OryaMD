//! HTML decoder identity and sniffing for the MVP reader task.

use oryamd_core::{ByteSource, DecodeCfg, DecodeError, FileFormat, IrStream, Unsupported};

use crate::detect::{classify_head, format_id};

/// Decoder for HTML input.
pub struct HtmlDecoder;

impl HtmlDecoder {
    /// Creates an HTML decoder.
    pub fn new() -> Self {
        Self
    }
}

impl Default for HtmlDecoder {
    fn default() -> Self {
        Self
    }
}

impl crate::Decoder for HtmlDecoder {
    fn id(&self) -> &'static str {
        format_id(FileFormat::Html)
    }

    fn sniff(&self, head: &[u8], ext: Option<&str>) -> bool {
        classify_head(head, ext).is_ok_and(|format| format == FileFormat::Html)
    }

    fn decode(&self, _src: ByteSource, _cfg: &DecodeCfg) -> Result<IrStream, DecodeError> {
        Err(DecodeError::Unsupported(Unsupported::Format(
            "html decoding is implemented in E2".into(),
        )))
    }
}
