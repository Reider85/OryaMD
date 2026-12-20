//! Command-line entry point for OryaMD.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use clap::Parser;

/// Minimal command-line interface; conversion logic arrives in the CLI epic.
#[derive(Debug, Parser)]
#[command(name = "oryamd", version, about = "Convert documents to Markdown")]
struct Args {}

fn main() {
    let _args = Args::parse();
}
