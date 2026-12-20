//! Tabular JSON/XML to Markdown mapper for OryaMD.
//!
//! The full mapper is BETA work (ADR-0007) and is intentionally absent from the MVP scaffold.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "oryamd-tabular");
    }
}
