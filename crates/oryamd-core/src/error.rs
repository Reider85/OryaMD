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

/// Failure while rendering IR to Markdown.
#[derive(Debug, Error)]
pub enum RenderError {
    /// Bytes could not be written.
    #[error("i/o error: {0}")]
    Io(#[from] IoError),
    /// The IR event stream violates a chunk protocol rule.
    #[error("IR stream protocol error: {0}")]
    Protocol(String),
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
}
