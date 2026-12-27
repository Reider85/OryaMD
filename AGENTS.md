# AGENTS.md — OryaMD

## Verify before you finish
All four pass on the current tree; run them in this order:
- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`

For focused checks: `cargo test -p <crate>`, `cargo test -p oryamd-cli --test cli_convert`.

## Layout & entrypoints
- Rust workspace, edition 2021, MSRV 1.75, stable toolchain (`rust-toolchain.toml` = stable + rustfmt + clippy).
- Crates: `oryamd-core` (IR, options, source, errors, pipeline, GFM renderer), `oryamd-decoders` (txt/csv/html + format sniffing + encoding), `oryamd-detect` (heading/list/table heuristics), `oryamd-tabular` (BETA stub), `oryamd-cli` (binary `oryamd`).
- Pipeline: source → format detect → decoder → IR → detect → render → writer. Wiring is in `crates/oryamd-cli/src/main.rs` via `run_pipeline` + `PipelineHooks`. Don't introduce a second orchestrator.
- MVP scope is txt/csv/html only. The other 10 advertised formats and `DocProfile`/`--explain`/`--preset`/batch are later stages. `oryamd-tabular` is intentionally a stub — leave it that way unless asked.

## Rules that are not Cargo defaults
- `unsafe` is forbidden in every crate except two isolated, local `#[allow(unsafe_code)]` sites (BF-12): the `memmap2` helper in `oryamd-core::source` and the test-only counting `GlobalAlloc` in `crates/oryamd-cli/tests/large_file.rs` (ignored 6.5 memory test), both with `// SAFETY:` comments. Core uses `#![deny(unsafe_code)]` so `#[allow]` can override; the other crates use `#![forbid(unsafe_code)]`. Keep that split and never add `unsafe` to library paths.
- Output must be deterministic and LF-only, including on Windows: no timestamps, RNG, OS/absolute paths, and no `HashMap`/`HashSet` for anything affecting output, block/column order or annotation traversal (use `Vec`/`BTreeMap`/`IndexMap`). Same input must produce byte-identical output at any `--threads`.
- Public API must be documented (`#![warn(missing_docs)]`); docs must build with `-D warnings`.
- Never buffer the whole document: ~4 MiB read buffers, bounded channels, and the `TABLE_CHUNK_MAX_ROWS` / `TABLE_CHUNK_MAX_BYTES` / `PARAGRAPH_MAX_BYTES` caps from `oryamd-core`.
- Logs go to stderr only via `tracing`, level from `ORYAMD_LOG` (default `info`); Markdown goes only to stdout or the output file. Only the CLI initializes the subscriber; libraries never do. Keep stdout clean on errors.
- CLI exit codes: 0 ok, 1 config/format/unsupported/usage, 2 I/O, 3 partial batch failure. Multi-input requires `-o` to an existing directory; outputs are written through a sibling `.name.oryamd.tmp` and renamed on success; stem collisions are errors; `--selector` is HTML-only.
- Tests: proptest regression seeds in `crates/oryamd-detect/tests/analyze.proptest-regressions` are checked in — preserve them. Heavy memory/permission/large-file tests are `#[ignore]`; ordinary `cargo test --workspace` must stay fast.

## References
- `analytics/MVP-PROMPTS.md` §2.1 is the binding agent contract (in Russian); implementation tasks are its numbered sections (e.g. 5.4, 6.2), and commit messages append that number. Design context: `analytics/ARCHITECT.md`, `ROADMAP.md`, `BACKLOG.md`, `adr/`.
- README's "design stage" status badge is stale — MVP implementation is underway; trust code and scripts over it.
