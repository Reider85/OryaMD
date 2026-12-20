//! Format decoders for OryaMD (MVP: txt, csv, html).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "oryamd-decoders");
    }
}
