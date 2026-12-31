# OryaMD

**One Rust engine that turns documents into clean GFM Markdown: streaming, parallel, deterministic. The MVP implements txt, csv and html; 13 formats is the longer-term design target.**

[![Rust](https://img.shields.io/badge/rust-edition%202021%20%7C%20MSRV%201.75-dea584)](Cargo.toml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Status](https://img.shields.io/badge/status-MVP%20implementation-FFB347)](analytics/MVP-PROMPTS.md)
[![Formats](https://img.shields.io/badge/formats-MVP%3A%20txt%20%7C%20csv%20%7C%20html-blueviolet)](analytics/MVP-PROMPTS.md)
[![Docs](https://img.shields.io/badge/docs-ARCHITECT%20%7C%20ROADMAP%20%7C%20BACKLOG%20%7C%2010%20ADRs-success)](analytics/)
[![GitHub stars](https://img.shields.io/github/stars/Reider85/OryaMD?style=social)](https://github.com/Reider85/OryaMD/stargazers)

---

## Why you should care

- **Any file size, tiny memory** — nothing is ever loaded whole: mmap + chunked readers + bounded channels with backpressure; a 1 GiB txt/csv converts within ≤ 64 MiB of RAM
- **Deterministic GFM output** — headings, lists and tables are detected by streaming heuristics (`--detect auto|force|off`); output is byte-identical at any `--threads` and always LF-only
- **One pipeline, clean boundaries** — txt/csv/html decoders reduce their formats to a single IR consumed by the analyzer and GFM renderer; new decoders do not change the analyzer or renderer
- **Fast by construction** — bounded channels with backpressure, rayon parallelism and zero-copy mmap where available
- **Explainable design** — heuristic escalation cascade and machine-readable annotations are part of the architecture; `DocProfile` and `oryamd detect --explain` are planned for ALPHA
- **Ship everywhere (planned)** — the MVP delivers a CLI; a C-ABI core, bindings (cargo, Maven/Gradle, pip, npm) and OS packages come in later stages
- **Priorities are quantified** — TRIZ contradiction analysis + two Pareto passes decide what gets built first: 80 % of the value from 20 % of the mechanisms

## MVP usage

```bash
oryamd convert report.txt                          # Markdown on stdout
oryamd convert report.csv -o report.md             # single output file
oryamd convert a.txt b.html -o ./out/              # <stem>.md per input (existing directory)
oryamd convert report.html --selector h1 --threads 1 --detect auto
oryamd formats
```

Supported inputs: `txt`, `csv`, `html` (`--format auto|txt|csv|html`). `--threads`
defaults to available parallelism; `--detect` defaults to `auto` (`auto|force|off`);
`--selector` is HTML-only and multiple inputs require `-o` to an existing directory.
Diagnostics go to stderr via `ORYAMD_LOG`, Markdown goes only to stdout or the
output file. Exit codes: `0` ok, `1` config/format/unsupported/usage, `2` I/O,
`3` partial batch failure.

## Planned usage (beyond MVP)

```bash
oryamd convert report.docx -o report.md
oryamd convert ./exports --recursive --parallel 8
oryamd convert api.json --nested=child-table
oryamd detect scan.pdf --explain
```

## Development checks

MSRV is 1.75 (workspace `rust-version`); the toolchain is pinned in
`rust-toolchain.toml`. The full check set (same as CI):

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
```

Golden corpus metrics and coverage (the `cargo test` invocation above already
fails on golden mismatches, property failures or table completeness `< 0.70`):

```bash
cargo test -p oryamd-cli --test golden table_completeness_meets_threshold -- --exact --nocapture
cargo llvm-cov -p oryamd-core -p oryamd-detect -p oryamd-decoders --fail-under-lines 80
```

Golden files are regenerated locally only with
`BLESS_GOLDEN=1 cargo test -p oryamd-cli --test golden -- --nocapture`, followed by
manual review of `git diff corpus/`; blessing is forbidden in CI.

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

## Limitations (MVP)

- Only `txt`, `csv` and `html` are implemented; the other 10 advertised formats
  (`xls`, `docx`, `doc`, `xlsx`, `pdf`, `odt`, `rtf`, `epub`, `xml`, `json`) are later stages.
- `DocProfile`, `oryamd detect --explain`, `--explain`, `--preset`, batch conversion
  (`--recursive`, `--parallel`), JSON/XML table mapping, FFI and OS packages are out of MVP scope;
  `oryamd-tabular` is intentionally a stub.
- List line-wrapping/joining is not implemented; HTML selector on void elements ends
  the selection after the matched element.

## Release artifacts (MVP)

Every push to `main` that passes [`ci.yml`](.github/workflows/ci.yml) is released
automatically as a prerelease tagged `v<version>-dev.<run_number>.<short-sha>`:
[`auto-release.yml`](.github/workflows/auto-release.yml) creates and pushes the tag,
then calls [`release.yml`](.github/workflows/release.yml) as a reusable workflow.
Prereleases attach the archives below to a GitHub Release marked as prerelease; they
are never marked as the latest release and do not publish to crates.io.

Stable releases are made by pushing a `v*` tag that matches `oryamd-core`'s version
exactly. That runs [`.github/workflows/release.yml`](.github/workflows/release.yml)
only after the full [`ci.yml`](.github/workflows/ci.yml) gate (format, clippy, docs,
tests, corpus, coverage) passes. The workflow attaches three archives to the GitHub
Release and publishes `oryamd-core` to crates.io — the CLI and experimental crates are
not published:

| Platform | Archive |
|----------|---------|
| Windows x64 (MSVC) | `oryamd-x86_64-pc-windows-msvc.zip` |
| Linux x64 (GNU) | `oryamd-x86_64-unknown-linux-gnu.tar.gz` |
| macOS universal2 (x86_64 + aarch64) | `oryamd-universal2-apple-darwin.tar.gz` |

macOS is verified on an Intel runner: workspace tests and the smoke test run on
`x86_64`, while both `x86_64-apple-darwin` and `aarch64-apple-darwin` release
binaries are built and combined via `lipo`, with `lipo -info`/`lipo -archs`
checking both architectures. No native arm64 runner is used.

crates.io publishing requires the `CARGO_REGISTRY_TOKEN` repository secret and never
runs on pull requests or automatic prereleases (only on stable `v*` tags matching
`oryamd-core`'s version). Archive
names follow cargo-dist conventions; the workflow is hand-written because cargo-dist
does not build `universal2-apple-darwin` archives yet (axodotdev/cargo-dist#77).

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

## Learn more

**The full architecture — IR, streaming pipeline, heuristics, tabular JSON/XML mapping, TRIZ and Pareto analysis — lives in [`analytics/ARCHITECT.md`](analytics/ARCHITECT.md).**

[Architecture](analytics/ARCHITECT.md) · [Roadmap](analytics/ROADMAP.md) · [Backlog](analytics/BACKLOG.md) · [ADRs](analytics/adr/) · [License](LICENSE)

**Star it · Fork it · Read the spec · Turn everything into Markdown.**
