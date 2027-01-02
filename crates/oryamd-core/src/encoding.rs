//! Bounded character-encoding resolution shared by the profile scanner and
//! decoders.
//!
//! Keeping the BOM/statistical choice here avoids duplicating heuristics in
//! `oryamd-decoders` and guarantees that [`crate::profile::DocProfile`] reports
//! the same encoding that the decoders use.

use encoding_rs::{Encoding as RsEncoding, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1251};

use crate::{DecodeError, EncodingChoice, FormatError};

/// Maximum number of bytes used as a statistical encoding-detection sample.
pub const ENCODING_SAMPLE_MAX_BYTES: usize = 64 * 1024;

/// Compact encoding tag stored in a document profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// UTF-8 (with or without BOM).
    Utf8,
    /// UTF-16 little endian (BOM or explicit choice).
    Utf16Le,
    /// UTF-16 big endian (BOM or explicit choice).
    Utf16Be,
    /// Windows-1251 (statistical detection or explicit choice).
    Windows1251,
    /// Encoding could not be narrowed down to one of the known tags.
    Unknown,
}

impl Encoding {
    /// Maps an `encoding_rs` encoding to its profile tag.
    pub fn from_rs(encoding: &'static RsEncoding) -> Self {
        if encoding == UTF_8 {
            Self::Utf8
        } else if encoding == UTF_16LE {
            Self::Utf16Le
        } else if encoding == UTF_16BE {
            Self::Utf16Be
        } else if encoding == WINDOWS_1251 {
            Self::Windows1251
        } else {
            Self::Unknown
        }
    }

    /// Stable name of the tag for diagnostics.
    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16Le => "utf-16le",
            Self::Utf16Be => "utf-16be",
            Self::Windows1251 => "windows-1251",
            Self::Unknown => "unknown",
        }
    }
}

/// Returns the encoding declared by a leading BOM, if one is present.
pub fn bom_encoding(sample: &[u8]) -> Option<&'static RsEncoding> {
    if sample.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Some(UTF_8)
    } else if sample.starts_with(&[0xFF, 0xFE]) {
        Some(UTF_16LE)
    } else if sample.starts_with(&[0xFE, 0xFF]) {
        Some(UTF_16BE)
    } else {
        None
    }
}

/// Resolves an [`EncodingChoice`] against a bounded input sample.
///
/// A BOM wins over statistical detection; [`EncodingChoice::Auto`] falls back
/// to `chardetng`. Unknown replacement encodings are reported as
/// [`DecodeError::Format`] rather than being silently replaced.
pub fn resolve_encoding(
    choice: &EncodingChoice,
    sample: &[u8],
) -> Result<&'static RsEncoding, DecodeError> {
    let encoding = match choice {
        EncodingChoice::Auto => match bom_encoding(sample) {
            Some(encoding) => encoding,
            None => {
                let mut detector = chardetng::EncodingDetector::new();
                detector.feed(sample, false);
                detector.guess(None, true)
            }
        },
        EncodingChoice::Utf8 => UTF_8,
        EncodingChoice::Utf16Le => UTF_16LE,
        EncodingChoice::Utf16Be => UTF_16BE,
        EncodingChoice::Windows1251 => WINDOWS_1251,
    };
    if encoding == encoding_rs::REPLACEMENT || encoding == encoding_rs::X_USER_DEFINED {
        return Err(DecodeError::Format(FormatError::Invalid(format!(
            "unsupported encoding: {}",
            encoding.name()
        ))));
    }
    Ok(encoding)
}

/// Resolves a profile encoding tag using the same rules as the decoders.
pub fn resolve_profile_encoding(
    choice: &EncodingChoice,
    sample: &[u8],
) -> Result<Encoding, DecodeError> {
    Ok(Encoding::from_rs(resolve_encoding(choice, sample)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boms_take_precedence_over_statistical_detection() {
        assert_eq!(
            resolve_profile_encoding(&EncodingChoice::Auto, &[0xEF, 0xBB, 0xBF]).unwrap(),
            Encoding::Utf8
        );
        assert_eq!(
            resolve_profile_encoding(&EncodingChoice::Auto, &[0xFF, 0xFE, b'a', 0]).unwrap(),
            Encoding::Utf16Le
        );
        assert_eq!(
            resolve_profile_encoding(&EncodingChoice::Auto, &[0xFE, 0xFF, 0, b'a']).unwrap(),
            Encoding::Utf16Be
        );
        assert_eq!(Encoding::Utf8.name(), "utf-8");
        assert_eq!(Encoding::Unknown.name(), "unknown");
    }

    #[test]
    fn explicit_choices_map_to_stable_tags() {
        assert_eq!(
            resolve_profile_encoding(&EncodingChoice::Utf8, b"x").unwrap(),
            Encoding::Utf8
        );
        assert_eq!(
            resolve_profile_encoding(&EncodingChoice::Utf16Le, b"x").unwrap(),
            Encoding::Utf16Le
        );
        assert_eq!(
            resolve_profile_encoding(&EncodingChoice::Utf16Be, b"x").unwrap(),
            Encoding::Utf16Be
        );
        assert_eq!(
            resolve_profile_encoding(&EncodingChoice::Windows1251, b"x").unwrap(),
            Encoding::Windows1251
        );
    }
}
