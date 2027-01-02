//! Conversion options and configuration types.

use std::path::PathBuf;
use std::sync::Arc;

use crate::error::ConfigError;
use crate::profile::DocProfile;
use crate::{TABLE_CHUNK_MAX_BYTES, TABLE_CHUNK_MAX_ROWS};

/// Requested input format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Format {
    /// Detect the format from content and file extension.
    Auto,
    /// Plain text input.
    Txt,
    /// Comma- or delimiter-separated input.
    Csv,
    /// HTML input.
    Html,
}

/// Format detected from the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFormat {
    /// Plain text.
    Txt,
    /// Delimiter-separated values.
    Csv,
    /// HTML.
    Html,
}

/// Character encoding of the input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncodingChoice {
    /// Detect from BOM, byte statistics, then fall back to UTF-8.
    Auto,
    /// UTF-8.
    Utf8,
    /// UTF-16 little endian.
    Utf16Le,
    /// UTF-16 big endian.
    Utf16Be,
    /// Windows-1251.
    Windows1251,
}

/// How structure heuristics are applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectMode {
    /// Apply heuristics to raw blocks.
    Auto,
    /// Force heuristics even on native blocks.
    Force,
    /// Pass raw blocks through unchanged.
    Off,
}

/// Sensitivity of the table heuristic cascade.
///
/// Lower sensitivity demands stronger evidence before a delimiter run is
/// accepted as a table. The thresholds live in `oryamd-detect::rules` and are
/// mapped from these variants; the default is [`Self::Normal`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableSensitivity {
    /// Only high-confidence tables; minimizes false positives.
    Low,
    /// Balanced default matching the MVP golden corpus.
    #[default]
    Normal,
    /// Accepts weaker/borderline table candidates.
    High,
}

/// Destination of the rendered Markdown.
#[derive(Clone, Debug, PartialEq)]
pub enum OutputTarget {
    /// Write Markdown to stdout.
    Stdout,
    /// Write Markdown to a single file.
    File(PathBuf),
    /// Write one Markdown file per input into an existing directory.
    ///
    /// The CLI requires `-o` to point to an existing directory; availability
    /// of the directory is checked by the CLI before conversion.
    Directory(PathBuf),
}

/// Top-level conversion options.
#[derive(Clone, Debug, PartialEq)]
pub struct ConvertOptions {
    /// Requested input format.
    pub format: Format,
    /// Number of pipeline threads; must be at least 1.
    pub threads: usize,
    /// Heuristic mode.
    pub detect: DetectMode,
    /// Sensitivity of the table heuristic cascade.
    pub table_sensitivity: TableSensitivity,
    /// CSS-like selector applied to HTML input only.
    pub html_selector: Option<String>,
    /// Where to write the result.
    pub output: OutputTarget,
}

impl ConvertOptions {
    /// Validates options that can be checked before format detection.
    ///
    /// A selector combined with [`Format::Auto`] is deferred: the pipeline
    /// checks it again once the actual format is known. Filesystem checks for
    /// [`OutputTarget::File`] and [`OutputTarget::Directory`] are performed by
    /// the CLI; this method only rejects empty output paths.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.threads == 0 {
            return Err(ConfigError::InvalidThreads(self.threads));
        }
        if self.html_selector.is_some() && matches!(self.format, Format::Txt | Format::Csv) {
            return Err(ConfigError::SelectorRequiresHtml);
        }
        match &self.output {
            OutputTarget::File(path) | OutputTarget::Directory(path)
                if path.as_os_str().is_empty() =>
            {
                Err(ConfigError::FormatOutputMismatch(
                    "output path is empty".into(),
                ))
            }
            OutputTarget::File(_) | OutputTarget::Directory(_) | OutputTarget::Stdout => Ok(()),
        }
    }
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            format: Format::Auto,
            threads: 1,
            detect: DetectMode::Auto,
            table_sensitivity: TableSensitivity::Normal,
            html_selector: None,
            output: OutputTarget::Stdout,
        }
    }
}

/// Per-decoder configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodeCfg {
    /// Character encoding to use.
    pub encoding: EncodingChoice,
    /// CSS-like selector applied to HTML input only.
    pub html_selector: Option<String>,
    /// Maximum rows in one table chunk.
    pub table_chunk_rows: usize,
    /// Maximum text bytes in one table chunk.
    pub table_chunk_bytes: usize,
}

impl Default for DecodeCfg {
    fn default() -> Self {
        Self {
            encoding: EncodingChoice::Auto,
            html_selector: None,
            table_chunk_rows: TABLE_CHUNK_MAX_ROWS,
            table_chunk_bytes: TABLE_CHUNK_MAX_BYTES,
        }
    }
}

/// Per-detector configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectCfg {
    /// Heuristic mode.
    pub mode: DetectMode,
    /// Optional constant-size document profile shared with the detector.
    ///
    /// Passed by [`Arc`] so no large structures are cloned; `None` means the
    /// detector must rely on local window statistics (online/partial profile).
    pub profile: Option<Arc<DocProfile>>,
    /// Sensitivity of the table heuristic cascade.
    pub table_sensitivity: TableSensitivity,
}

impl Default for DetectCfg {
    fn default() -> Self {
        Self {
            mode: DetectMode::Auto,
            profile: None,
            table_sensitivity: TableSensitivity::Normal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_threads_is_rejected() {
        let mut options = ConvertOptions {
            threads: 0,
            ..Default::default()
        };
        assert!(matches!(
            options.validate(),
            Err(ConfigError::InvalidThreads(0))
        ));
        options.threads = 4;
        assert!(options.validate().is_ok());
    }

    #[test]
    fn selector_is_rejected_only_for_explicit_non_html_formats() {
        let mut options = ConvertOptions {
            format: Format::Txt,
            html_selector: Some("table".into()),
            ..Default::default()
        };
        assert!(matches!(
            options.validate(),
            Err(ConfigError::SelectorRequiresHtml)
        ));

        for format in [Format::Auto, Format::Html] {
            options.format = format;
            assert!(options.validate().is_ok());
        }
        options.format = Format::Csv;
        assert!(matches!(
            options.validate(),
            Err(ConfigError::SelectorRequiresHtml)
        ));
    }

    #[test]
    fn directory_output_is_accepted_and_empty_paths_are_rejected() {
        for output in [
            OutputTarget::Directory(PathBuf::from("out")),
            OutputTarget::File(PathBuf::from("out.md")),
            OutputTarget::Stdout,
        ] {
            let options = ConvertOptions {
                output,
                ..Default::default()
            };
            assert!(options.validate().is_ok());
        }
        for output in [
            OutputTarget::Directory(PathBuf::new()),
            OutputTarget::File(PathBuf::new()),
        ] {
            let options = ConvertOptions {
                output,
                ..Default::default()
            };
            assert!(matches!(
                options.validate(),
                Err(ConfigError::FormatOutputMismatch(_))
            ));
        }
    }

    #[test]
    fn defaults_are_valid() {
        assert!(ConvertOptions::default().validate().is_ok());
        let cfg = DecodeCfg::default();
        assert_eq!(cfg.table_chunk_rows, TABLE_CHUNK_MAX_ROWS);
        assert_eq!(cfg.table_chunk_bytes, TABLE_CHUNK_MAX_BYTES);
        assert_eq!(DetectCfg::default().mode, DetectMode::Auto);
    }
}
