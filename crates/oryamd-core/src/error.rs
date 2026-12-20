//! Error types shared across the OryaMD pipeline.

use std::io;
use thiserror::Error;

/// Failure to interpret the format of an input document.
#[derive(Debug, Error)]
pub enum FormatError {
    /// The input has a structure that does not match the declared format.
    #[error("invalid format: {0}")]
    Invalid(String),
    /// The input is malformed at a known byte offset.
    #[error("malformed input at byte {offset}: {message}")]
    Malformed {
        /// Byte offset where the problem was detected.
        offset: usize,
        /// Human-readable description of the problem.
        message: String,
    },
    /// A table exceeds a configured structural limit.
    #[error("table exceeds a structural limit: {0}")]
    TableLimit(String),
}

impl FormatError {
    /// Returns a stable machine-readable code for this error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "format_invalid",
            Self::Malformed { .. } => "format_malformed",
            Self::TableLimit(_) => "format_table_limit",
        }
    }
}

/// Failure while reading or writing bytes.
#[derive(Debug, Error)]
pub enum IoError {
    /// An underlying I/O operation failed.
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    /// The I/O configuration is invalid.
    #[error("invalid i/o configuration: {0}")]
    Config(String),
}

impl IoError {
    /// Creates an I/O configuration error with a human-readable message.
    pub fn config(message: impl Into<String>) -> Self {
        Self::Config(message.into())
    }

    /// Returns a stable machine-readable code for this error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "io",
            Self::Config(_) => "io_config",
        }
    }
}

/// An explicitly unsupported format or encoding.
#[derive(Debug, Error)]
pub enum Unsupported {
    /// The document format is not supported.
    #[error("unsupported format: {0}")]
    Format(String),
    /// The character encoding is not supported.
    #[error("unsupported encoding: {0}")]
    Encoding(String),
}

impl Unsupported {
    /// Returns a stable machine-readable code for this error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Format(_) => "unsupported_format",
            Self::Encoding(_) => "unsupported_encoding",
        }
    }
}

/// Invalid command-line or library configuration.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// The thread count is zero.
    #[error("threads must be at least 1, got {0}")]
    InvalidThreads(usize),
    /// An HTML selector was requested for a non-HTML format.
    #[error("html selector is only allowed for html format")]
    SelectorRequiresHtml,
    /// The format and the output target cannot be combined.
    #[error("incompatible format and output target: {0}")]
    FormatOutputMismatch(String),
    /// Another invalid configuration value.
    #[error("invalid configuration: {0}")]
    Other(String),
}

impl ConfigError {
    /// Returns a stable machine-readable code for this error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidThreads(_) => "config_invalid_threads",
            Self::SelectorRequiresHtml => "config_selector_requires_html",
            Self::FormatOutputMismatch(_) => "config_format_output_mismatch",
            Self::Other(_) => "config_other",
        }
    }
}

/// Failure while decoding an input into IR.
#[derive(Debug, Error)]
pub enum DecodeError {
    /// The input format is invalid or malformed.
    #[error("format error: {0}")]
    Format(#[from] FormatError),
    /// Bytes could not be read.
    #[error("i/o error: {0}")]
    Io(#[from] IoError),
    /// Decoder configuration is invalid.
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    /// The format or encoding is not supported.
    #[error("unsupported input: {0}")]
    Unsupported(#[from] Unsupported),
    /// The IR event stream violates a protocol rule.
    #[error("IR stream protocol error: {0}")]
    Protocol(String),
}

impl DecodeError {
    /// Returns a stable machine-readable code for this error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Format(_) => "decode_format",
            Self::Io(_) => "decode_io",
            Self::Config(_) => "decode_config",
            Self::Unsupported(_) => "decode_unsupported",
            Self::Protocol(_) => "decode_protocol",
        }
    }
}

/// Failure while rendering IR to Markdown.
#[derive(Debug, Error)]
pub enum RenderError {
    /// Bytes could not be written.
    #[error("i/o error: {0}")]
    Io(#[from] IoError),
    /// The IR event stream violates a chunk protocol rule.
    #[error("IR stream protocol error: {0}")]
    Protocol(String),
    /// A decode error propagated through the IR stream.
    #[error("decode error: {0}")]
    Decode(#[from] DecodeError),
}

impl RenderError {
    /// Returns a stable machine-readable code for this error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "render_io",
            Self::Protocol(_) => "render_protocol",
            Self::Decode(_) => "render_decode",
        }
    }
}

impl From<io::Error> for RenderError {
    fn from(error: io::Error) -> Self {
        Self::Io(IoError::from(error))
    }
}

/// Failure while orchestrating the pipeline.
#[derive(Debug, Error)]
pub enum PipelineError {
    /// Invalid pipeline configuration.
    #[error("pipeline configuration error: {0}")]
    Config(#[from] ConfigError),
    /// An I/O error occurred in the pipeline.
    #[error("pipeline i/o error: {0}")]
    Io(#[from] IoError),
    /// A decoder failed.
    #[error("pipeline decode error: {0}")]
    Decode(#[from] DecodeError),
    /// The renderer failed.
    #[error("pipeline render error: {0}")]
    Render(#[from] RenderError),
}

impl PipelineError {
    /// Returns a stable machine-readable code for this error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(_) => "pipeline_config",
            Self::Io(_) => "pipeline_io",
            Self::Decode(_) => "pipeline_decode",
            Self::Render(_) => "pipeline_render",
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;

    #[test]
    fn pipeline_error_preserves_source_chain() {
        let io = IoError::from(io::Error::new(io::ErrorKind::NotFound, "missing"));
        let decode = DecodeError::from(io);
        let pipeline = PipelineError::from(decode);
        let first = pipeline.source().expect("decode source must be present");
        assert!(first.source().is_some(), "io source must be preserved");
        assert!(format!("{pipeline}").contains("missing"));
    }

    #[test]
    fn errors_have_stable_display_messages() {
        assert_eq!(
            ConfigError::InvalidThreads(0).to_string(),
            "threads must be at least 1, got 0"
        );
        assert_eq!(
            DecodeError::Protocol("bad chunk".into()).to_string(),
            "IR stream protocol error: bad chunk"
        );
    }

    #[test]
    fn every_variant_has_a_stable_machine_code() {
        assert_eq!(FormatError::Invalid("x".into()).code(), "format_invalid");
        assert_eq!(
            FormatError::Malformed {
                offset: 0,
                message: "x".into()
            }
            .code(),
            "format_malformed"
        );
        assert_eq!(
            FormatError::TableLimit("x".into()).code(),
            "format_table_limit"
        );
        assert_eq!(IoError::from(io::Error::other("x")).code(), "io");
        assert_eq!(IoError::config("x").code(), "io_config");
        assert_eq!(Unsupported::Format("x".into()).code(), "unsupported_format");
        assert_eq!(
            Unsupported::Encoding("x".into()).code(),
            "unsupported_encoding"
        );
        assert_eq!(
            ConfigError::InvalidThreads(0).code(),
            "config_invalid_threads"
        );
        assert_eq!(
            ConfigError::SelectorRequiresHtml.code(),
            "config_selector_requires_html"
        );
        assert_eq!(
            ConfigError::FormatOutputMismatch("x".into()).code(),
            "config_format_output_mismatch"
        );
        assert_eq!(ConfigError::Other("x".into()).code(), "config_other");
        assert_eq!(DecodeError::Protocol("x".into()).code(), "decode_protocol");
        assert_eq!(RenderError::Protocol("x".into()).code(), "render_protocol");
        assert_eq!(
            RenderError::Decode(DecodeError::Protocol("x".into())).code(),
            "render_decode"
        );
        assert_eq!(
            PipelineError::Config(ConfigError::Other("x".into())).code(),
            "pipeline_config"
        );
        assert_eq!(
            PipelineError::Io(IoError::config("x")).code(),
            "pipeline_io"
        );
        assert_eq!(
            PipelineError::Decode(DecodeError::Protocol("x".into())).code(),
            "pipeline_decode"
        );
        assert_eq!(
            PipelineError::Render(RenderError::Protocol("x".into())).code(),
            "pipeline_render"
        );
    }

    #[test]
    fn render_decode_error_preserves_the_whole_source_chain() {
        let io = IoError::from(io::Error::new(io::ErrorKind::NotFound, "missing"));
        let render = RenderError::from(DecodeError::from(io));
        let pipeline = PipelineError::from(render);
        let render_source = pipeline
            .source()
            .expect("render source must be present")
            .downcast_ref::<RenderError>()
            .expect("render error");
        assert_eq!(render_source.code(), "render_decode");
        let decode_source = render_source
            .source()
            .expect("decode source must be present")
            .downcast_ref::<DecodeError>()
            .expect("decode error");
        assert_eq!(decode_source.code(), "decode_io");
        assert!(
            decode_source.source().is_some(),
            "io source must be preserved"
        );
    }
}
