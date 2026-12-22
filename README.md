# OryaMD

**One Rust engine that turns 13 document formats — xls, docx, doc, xlsx, pdf, txt, odt, csv, rtf, epub, html, xml, json — into clean Markdown: streaming, parallel, with explainable structure detection.**

[![Rust](https://img.shields.io/badge/rust-2021%20edition-dea584)](analytics/ARCHITECT.md)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Status](https://img.shields.io/badge/status-architecture%20%26%20roadmap%20%7C%20pre--implementation-FFB347)](analytics/ROADMAP.md)
[![Formats](https://img.shields.io/badge/formats-13%20in%20%2F%20Markdown%20out-blueviolet)](analytics/ARCHITECT.md)
[![Docs](https://img.shields.io/badge/docs-ARCHITECT%20%7C%20ROADMAP%20%7C%20BACKLOG%20%7C%2010%20ADRs-success)](analytics/)
[![GitHub stars](https://img.shields.io/github/stars/Reider85/OryaMD?style=social)](https://github.com/Reider85/OryaMD/stargazers)

---

## Why you should care

- **Any file size, tiny memory** — nothing is ever loaded whole: mmap + chunked readers + bounded channels with backpressure; a 1 GiB txt/csv converts within ≤ 64 MiB of RAM
- **Heuristics are not a black box** — native document structure wins when it is sane, broken markup becomes evidence; every decision carries confidence + machine-readable evidence (`oryamd detect --explain`)
- **JSON/XML become real tables** — arrays of records → GFM tables, nesting → child tables with FK columns, streamed row-chunk by row-chunk
- **13 formats, one pipeline** — every decoder reduces its format to a single IR; adding a format never touches the analyzer or renderer
- **Fast by construction** — heuristic escalation cascade (cheap filters first, X-coordinate clustering only for survivors), zero-copy parsing, rayon parallelism, deterministic output
- **Ship everywhere** — one C-ABI core behind CLI (exe/msi/AppImage/pkg/Docker) and bindings for cargo, Maven/Gradle, pip, npm
- **Priorities are quantified** — TRIZ contradiction analysis + two Pareto passes decide what gets built first: 80 % of the value from 20 % of the mechanisms

## MVP usage

```bash
oryamd convert report.txt                          # Markdown on stdout
oryamd convert report.csv -o report.md             # single output file
oryamd convert a.txt b.html -o ./out/              # <stem>.md per input
oryamd convert report.html --selector h1 --threads 1 --detect auto
oryamd formats
```

Supported inputs: `txt`, `csv`, `html`. `--threads` defaults to the available
parallelism, `--format` and `--detect` default to `auto`. Diagnostics go to
stderr, Markdown goes to stdout or the output file.

## Planned usage

```bash
oryamd convert report.docx -o report.md
oryamd convert ./exports --recursive --parallel 8
oryamd convert api.json --nested=child-table
oryamd detect scan.pdf --explain
```

## Development checks

Synthetic throughput benchmarks (txt/csv/html at 1/16/64 MiB) are manual or scheduled:

```bash
cargo bench -p oryamd-cli
```

The 1 GiB streaming/memory test is ignored by default. It creates temporary txt/csv
files, measures peak heap allocation during conversion (limit: 64 MiB) and prints
throughput:

```bash
cargo test --release -p oryamd-cli --test large_file -- --ignored --nocapture
ORYAMD_LARGE_FILE_BYTES=67108864 cargo test --release -p oryamd-cli --test large_file -- --ignored --nocapture
```

## Release artifacts (MVP)

Pushing a `v*` tag runs [`.github/workflows/release.yml`](.github/workflows/release.yml)
only after the full [`ci.yml`](.github/workflows/ci.yml) gate (format, clippy, docs,
tests, corpus, coverage) passes. The workflow attaches three archives to the GitHub
Release and publishes `oryamd-core` to crates.io — the CLI and experimental crates are
not published:

| Platform | Archive |
|----------|---------|
| Windows x64 (MSVC) | `oryamd-x86_64-pc-windows-msvc.zip` |
| Linux x64 (GNU) | `oryamd-x86_64-unknown-linux-gnu.tar.gz` |
| macOS universal2 (x86_64 + aarch64) | `oryamd-universal2-apple-darwin.tar.gz` |

crates.io publishing requires the `CARGO_REGISTRY_TOKEN` repository secret and never
runs on pull requests. Archive names follow cargo-dist conventions; the workflow is
hand-written because cargo-dist does not build `universal2-apple-darwin` archives yet
(axodotdev/cargo-dist#77).

Local equivalents (nothing is published):

```bash
cargo build --release --locked -p oryamd-cli --target x86_64-pc-windows-msvc
cargo build --release --locked -p oryamd-cli --target x86_64-unknown-linux-gnu
tar -czf oryamd-x86_64-unknown-linux-gnu.tar.gz -C target/x86_64-unknown-linux-gnu/release oryamd
cargo build --release --locked -p oryamd-cli --target x86_64-apple-darwin
cargo build --release --locked -p oryamd-cli --target aarch64-apple-darwin
lipo -create target/x86_64-apple-darwin/release/oryamd \
  target/aarch64-apple-darwin/release/oryamd \
  -output target/universal2-apple-darwin/release/oryamd
cargo package -p oryamd-core --locked
```

The workflow runs `cargo publish -p oryamd-core --locked` with `CARGO_REGISTRY_TOKEN`;
do not run it locally unless intentionally releasing.

> **Design stage.** The architecture spec, roadmap, backlog and ADRs are ready; implementation starts at the MVP milestone — see [ROADMAP](analytics/ROADMAP.md).

## Learn more

**The full architecture — IR, streaming pipeline, heuristics, tabular JSON/XML mapping, TRIZ and Pareto analysis — lives in [`analytics/ARCHITECT.md`](analytics/ARCHITECT.md).**

[Architecture](analytics/ARCHITECT.md) · [Roadmap](analytics/ROADMAP.md) · [Backlog](analytics/BACKLOG.md) · [ADRs](analytics/adr/) · [License](LICENSE)

**Star it · Fork it · Read the spec · Turn everything into Markdown.**
