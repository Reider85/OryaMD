//! Command-line entry point for OryaMD.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::error::ErrorKind;
use clap::{Parser, Subcommand, ValueEnum};
use oryamd_core::{
    run_pipeline, ByteSource, ConfigError, ConvertOptions, DecodeCfg, DecodeError, DetectCfg,
    DetectMode, DocProfile, FileFormat, Format, IoError, OutputTarget, PipelineError,
    PipelineHooks, RenderError, TableSensitivity, Unsupported, BUFFER_DEFAULT_BYTES,
    HEAD_SNIFF_BYTES,
};
use oryamd_decoders::{format_id, DecoderRegistry};
use tracing_subscriber::EnvFilter;

#[derive(Clone, Debug, ValueEnum)]
enum CliFormat {
    Auto,
    Txt,
    Csv,
    Html,
}

impl From<CliFormat> for Format {
    fn from(value: CliFormat) -> Self {
        match value {
            CliFormat::Auto => Format::Auto,
            CliFormat::Txt => Format::Txt,
            CliFormat::Csv => Format::Csv,
            CliFormat::Html => Format::Html,
        }
    }
}

#[derive(Clone, Debug, ValueEnum)]
enum CliDetectMode {
    Auto,
    Force,
    Off,
}

impl From<CliDetectMode> for DetectMode {
    fn from(value: CliDetectMode) -> Self {
        match value {
            CliDetectMode::Auto => DetectMode::Auto,
            CliDetectMode::Force => DetectMode::Force,
            CliDetectMode::Off => DetectMode::Off,
        }
    }
}

#[derive(Clone, Debug, ValueEnum)]
enum CliTableSensitivity {
    Low,
    Normal,
    High,
}

impl From<CliTableSensitivity> for TableSensitivity {
    fn from(value: CliTableSensitivity) -> Self {
        match value {
            CliTableSensitivity::Low => TableSensitivity::Low,
            CliTableSensitivity::Normal => TableSensitivity::Normal,
            CliTableSensitivity::High => TableSensitivity::High,
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "oryamd", version, about = "Convert documents to Markdown")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

const FORMATS: [(&str, &str, &str); 3] = [
    (
        "txt",
        ".txt",
        "Plain text; structure detected by heuristics",
    ),
    ("csv", ".csv", "Delimited values (comma, semicolon, tab)"),
    ("html", ".html .htm", "HTML documents"),
];

fn print_formats() {
    for (id, extensions, description) in FORMATS {
        println!("{id:<4} {extensions:<11} {description}");
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    Convert {
        #[arg(required = true)]
        input: Vec<PathBuf>,
        #[arg(long, value_enum, default_value = "auto")]
        format: CliFormat,
        #[arg(long, value_enum, default_value = "auto")]
        detect: CliDetectMode,
        #[arg(long, value_enum, default_value = "normal")]
        table_sensitivity: CliTableSensitivity,
        #[arg(long)]
        selector: Option<String>,
        #[arg(long, short)]
        output: Option<PathBuf>,
        #[arg(long, default_value_t = default_threads())]
        threads: usize,
    },
    Formats,
}

/// Default worker count derived from the available parallelism.
fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |count| count.get())
}

/// Output destination after resolving `-o` against the input list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ResolvedOutput {
    Stdout,
    File(PathBuf),
    Directory(PathBuf),
}

fn config_error(message: impl Into<String>) -> PipelineError {
    PipelineError::Config(ConfigError::Other(message.into()))
}

fn looks_like_directory(path: &Path) -> bool {
    let text = path.as_os_str().to_string_lossy();
    path.is_dir()
        || text.ends_with(std::path::MAIN_SEPARATOR)
        || (std::path::MAIN_SEPARATOR != '/' && text.ends_with('/'))
}

fn validate_file_output(path: &Path) -> Result<(), PipelineError> {
    if path.as_os_str().is_empty() {
        return Err(config_error("output path is empty"));
    }
    if path.file_name().is_none() {
        return Err(config_error("output path has no file name"));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err(config_error(format!(
                "output directory does not exist: {}",
                parent.display()
            )));
        }
    }
    Ok(())
}

fn resolve_output(
    output: Option<PathBuf>,
    inputs: &[PathBuf],
) -> Result<ResolvedOutput, PipelineError> {
    let Some(path) = output else {
        if inputs.len() > 1 {
            return Err(config_error(
                "several inputs require -o to an existing directory",
            ));
        }
        return Ok(ResolvedOutput::Stdout);
    };
    if looks_like_directory(&path) {
        if !path.is_dir() {
            return Err(config_error(format!(
                "output directory does not exist: {}",
                path.display()
            )));
        }
        return Ok(ResolvedOutput::Directory(path));
    }
    if inputs.len() > 1 {
        return Err(config_error(
            "-o must be an existing directory for several inputs",
        ));
    }
    validate_file_output(&path)?;
    Ok(ResolvedOutput::File(path))
}

fn validate_inputs(inputs: &[PathBuf]) -> Result<(), PipelineError> {
    for input in inputs {
        if input.is_dir() {
            return Err(PipelineError::Decode(DecodeError::Unsupported(
                Unsupported::Format(format!(
                    "directory inputs are not supported: {}",
                    input.display()
                )),
            )));
        }
    }
    Ok(())
}

fn output_paths(
    inputs: &[PathBuf],
    output: &ResolvedOutput,
) -> Result<Vec<Option<PathBuf>>, PipelineError> {
    let mut paths = Vec::with_capacity(inputs.len());
    let mut seen = BTreeSet::new();
    for input in inputs {
        let path = match output {
            ResolvedOutput::Stdout => None,
            ResolvedOutput::File(path) => Some(path.clone()),
            ResolvedOutput::Directory(dir) => {
                let mut name =
                    PathBuf::from(input.file_stem().unwrap_or_else(|| OsStr::new("input")));
                name.set_extension("md");
                Some(dir.join(name))
            }
        };
        if let Some(path) = &path {
            let key = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if !seen.insert(key) {
                return Err(config_error(format!(
                    "output name collision: {}",
                    path.display()
                )));
            }
        }
        paths.push(path);
    }
    Ok(paths)
}

/// A sibling temporary file that is removed unless conversion succeeds.
struct TempOutput {
    final_path: PathBuf,
    temp_path: PathBuf,
    file: Option<std::fs::File>,
}

impl TempOutput {
    fn new(final_path: &Path) -> Result<Self, PipelineError> {
        let name = final_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| config_error("output path has no file name"))?;
        let temp_path = final_path.with_file_name(format!(".{name}.oryamd.tmp"));
        if temp_path.exists() {
            std::fs::remove_file(&temp_path).map_err(IoError::from)?;
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(IoError::from)?;
        Ok(Self {
            final_path: final_path.to_path_buf(),
            temp_path,
            file: Some(file),
        })
    }

    fn file(&mut self) -> &mut std::fs::File {
        self.file
            .as_mut()
            .expect("temporary output must be open before commit")
    }

    fn commit(mut self) -> Result<(), PipelineError> {
        drop(self.file.take());
        commit_with_rename(&self.final_path, &self.temp_path, |from, to| {
            std::fs::rename(from, to)
        })
    }
}

/// Replaces `final_path` with `temp_path` without deleting the existing file
/// before a successful rename.
///
/// A direct `rename` atomically replaces an existing regular file on Unix. If
/// the platform refuses to replace an existing file, the old file is moved to
/// a deterministic sibling backup and the rename is retried; if that retry
/// fails, the backup is restored. Non-file destinations (for example, a
/// directory) are never moved aside.
fn commit_with_rename(
    final_path: &Path,
    temp_path: &Path,
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), PipelineError> {
    match rename(temp_path, final_path) {
        Ok(()) => Ok(()),
        Err(first_error) => {
            if !final_path.is_file() {
                return Err(IoError::from(first_error).into());
            }
            let backup_path = backup_path(final_path)?;
            rename(final_path, &backup_path).map_err(IoError::from)?;
            match rename(temp_path, final_path) {
                Ok(()) => {
                    if let Err(error) = std::fs::remove_file(&backup_path) {
                        tracing::warn!(
                            backup = %backup_path.display(),
                            %error,
                            "failed to remove backup file after commit"
                        );
                    }
                    Ok(())
                }
                Err(second_error) => {
                    if rename(&backup_path, final_path).is_err()
                        && std::fs::copy(&backup_path, final_path).is_ok()
                    {
                        let _ = std::fs::remove_file(&backup_path);
                    }
                    Err(IoError::from(second_error).into())
                }
            }
        }
    }
}

/// Returns a deterministic, unused sibling path for backing up an old output.
fn backup_path(final_path: &Path) -> Result<PathBuf, PipelineError> {
    let name = final_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| config_error("output path has no file name"))?;
    for attempt in 0..1024 {
        let file_name = if attempt == 0 {
            format!(".{name}.oryamd.bak")
        } else {
            format!(".{name}.oryamd.bak.{attempt}")
        };
        let candidate = final_path.with_file_name(file_name);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(config_error("no free backup path for output"))
}

impl Drop for TempOutput {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.temp_path);
    }
}

/// Installs the only tracing subscriber in the process, writing to stderr.
///
/// The level comes from `ORYAMD_LOG` and defaults to `info`. A second
/// initialization attempt is ignored instead of panicking.
fn init_logging() {
    let filter = EnvFilter::try_from_env("ORYAMD_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .try_init();
}

fn main() {
    init_logging();
    let args = match Args::try_parse() {
        Ok(args) => args,
        Err(error) => {
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                print!("{error}");
                let _ = std::io::stdout().flush();
            } else {
                eprint!("{error}");
                std::process::exit(1);
            }
            return;
        }
    };
    std::process::exit(run_command(args));
}

#[allow(clippy::too_many_arguments)]
fn convert_one(
    input: &Path,
    target: Option<&Path>,
    format: Format,
    detect: DetectMode,
    table_sensitivity: TableSensitivity,
    selector: Option<String>,
    threads: usize,
    registry: &Arc<DecoderRegistry>,
) -> Result<(), PipelineError> {
    let options = ConvertOptions {
        format,
        threads,
        detect,
        table_sensitivity,
        html_selector: selector,
        output: match target {
            Some(path) => OutputTarget::File(path.to_path_buf()),
            None => OutputTarget::Stdout,
        },
    };
    options.validate()?;

    tracing::info!(input = %input.display(), "conversion started");

    let mut source = ByteSource::from_path(input, BUFFER_DEFAULT_BYTES)?;
    let decode_cfg = DecodeCfg {
        html_selector: options.html_selector.clone(),
        ..DecodeCfg::default()
    };
    let resolved_format = match options.format {
        Format::Auto => {
            let head = source.read_head(HEAD_SNIFF_BYTES)?;
            oryamd_decoders::detect_format(registry.as_slice(), Some(input), &head)?
        }
        Format::Txt => FileFormat::Txt,
        Format::Csv => FileFormat::Csv,
        Format::Html => FileFormat::Html,
    };
    let profile = DocProfile::scan(&mut source, resolved_format, &decode_cfg)?;
    tracing::debug!(
        format = ?resolved_format,
        complete = profile.complete,
        "document profile scanned"
    );
    let detect_cfg = DetectCfg {
        mode: options.detect,
        profile: Some(Arc::new(profile)),
        table_sensitivity: options.table_sensitivity,
    };
    let format_registry = Arc::clone(registry);
    let decoder_registry = Arc::clone(registry);
    let hooks = PipelineHooks::new(
        Box::new(move |head, path| {
            oryamd_decoders::detect_format(format_registry.as_slice(), path, head)
        }),
        Box::new(move |src, file_format, cfg| {
            let id = format_id(file_format);
            let decoder = decoder_registry.get(id).ok_or_else(|| {
                DecodeError::Unsupported(Unsupported::Format(format!("no decoder for '{id}'")))
            })?;
            decoder.decode(src, cfg)
        }),
        Box::new(oryamd_detect::analyze),
    );

    match target {
        None => {
            let stdout = std::io::stdout();
            let mut writer = BufWriter::with_capacity(1024 * 1024, stdout.lock());
            let result = run_pipeline(
                source,
                Some(input),
                &options,
                &decode_cfg,
                &detect_cfg,
                hooks,
                &mut writer,
            );
            writer.flush().map_err(IoError::from)?;
            let _ = result?;
        }
        Some(path) => {
            let mut temp = TempOutput::new(path)?;
            {
                let mut writer = BufWriter::with_capacity(1024 * 1024, temp.file());
                let result = run_pipeline(
                    source,
                    Some(input),
                    &options,
                    &decode_cfg,
                    &detect_cfg,
                    hooks,
                    &mut writer,
                );
                writer.flush().map_err(IoError::from)?;
                let _ = result?;
            }
            temp.commit()?;
        }
    }
    Ok(())
}

fn batch_exit_code(total: usize, succeeded: usize, failures: &[i32]) -> i32 {
    if failures.is_empty() {
        return 0;
    }
    if total == 1 || succeeded == 0 {
        return failures[0];
    }
    3
}

fn run_command(args: Args) -> i32 {
    let Command::Convert {
        input,
        format,
        detect,
        table_sensitivity,
        selector,
        output,
        threads,
    } = args.command
    else {
        print_formats();
        return 0;
    };

    let output = match resolve_output(output, &input) {
        Ok(output) => output,
        Err(error) => {
            eprintln!("oryamd: {error}");
            return 1;
        }
    };
    if let Err(error) = validate_inputs(&input) {
        eprintln!("oryamd: {error}");
        return 1;
    }
    let targets = match output_paths(&input, &output) {
        Ok(targets) => targets,
        Err(error) => {
            eprintln!("oryamd: {error}");
            return 1;
        }
    };

    let format: Format = format.into();
    let detect: DetectMode = detect.into();
    let table_sensitivity: TableSensitivity = table_sensitivity.into();
    let registry = Arc::new(DecoderRegistry::with_threads(threads));
    let mut succeeded = 0usize;
    let mut failures = Vec::new();

    for (path, target) in input.iter().zip(targets) {
        let result = convert_one(
            path,
            target.as_deref(),
            format.clone(),
            detect,
            table_sensitivity,
            selector.clone(),
            threads,
            &registry,
        );
        match result {
            Ok(()) => {
                succeeded += 1;
                if let Some(target) = target {
                    tracing::info!(
                        input = %path.display(),
                        output = %target.display(),
                        "conversion finished"
                    );
                }
            }
            Err(error) => {
                let code = exit_code(&error);
                eprintln!("oryamd: {}: {}", path.display(), error);
                failures.push(code);
            }
        }
    }

    batch_exit_code(input.len(), succeeded, &failures)
}

/// Maps an error to a CLI exit code: 0 success, 1 format/config/unsupported,
/// 2 I/O. Code 3 is reserved for partial success of multi-input batches.
fn exit_code(error: &PipelineError) -> i32 {
    match error {
        PipelineError::Config(_) => 1,
        PipelineError::Io(_) => 2,
        PipelineError::Decode(error) => decode_exit_code(error),
        PipelineError::Render(error) => match error {
            RenderError::Io(_) => 2,
            RenderError::Decode(error) => decode_exit_code(error),
            RenderError::Protocol(_) => 1,
        },
    }
}

fn decode_exit_code(error: &DecodeError) -> i32 {
    match error {
        DecodeError::Io(_) => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use oryamd_core::FormatError;

    use super::*;

    #[test]
    fn exit_codes_follow_the_error_category() {
        assert_eq!(
            exit_code(&PipelineError::Config(ConfigError::Other("x".into()))),
            1
        );
        assert_eq!(exit_code(&PipelineError::Io(IoError::config("x"))), 2);
        assert_eq!(
            exit_code(&PipelineError::Decode(DecodeError::Io(IoError::config(
                "x"
            )))),
            2
        );
        assert_eq!(
            exit_code(&PipelineError::Decode(DecodeError::Unsupported(
                Unsupported::Format("x".into())
            ))),
            1
        );
        assert_eq!(
            exit_code(&PipelineError::Decode(DecodeError::Format(
                FormatError::Invalid("x".into())
            ))),
            1
        );
        assert_eq!(
            exit_code(&PipelineError::Render(RenderError::Io(IoError::config(
                "x"
            )))),
            2
        );
        assert_eq!(
            exit_code(&PipelineError::Render(RenderError::Protocol("x".into()))),
            1
        );
        assert_eq!(
            exit_code(&PipelineError::Render(RenderError::Decode(
                DecodeError::Io(IoError::config("x"))
            ))),
            2
        );
        assert_eq!(
            exit_code(&PipelineError::Render(RenderError::Decode(
                DecodeError::Protocol("x".into())
            ))),
            1
        );
    }

    #[test]
    fn output_resolution_follows_input_count() {
        let dir = tempfile::tempdir().expect("temp dir");
        let one = vec![PathBuf::from("one.txt")];
        let two = vec![PathBuf::from("one.txt"), PathBuf::from("two.txt")];
        assert_eq!(resolve_output(None, &one).unwrap(), ResolvedOutput::Stdout);
        assert!(resolve_output(None, &two).is_err());
        assert_eq!(
            resolve_output(Some(PathBuf::from("out.md")), &one).unwrap(),
            ResolvedOutput::File(PathBuf::from("out.md"))
        );
        assert!(resolve_output(Some(PathBuf::from("out.md")), &two).is_err());
        assert_eq!(
            resolve_output(Some(dir.path().to_path_buf()), &one).unwrap(),
            ResolvedOutput::Directory(dir.path().to_path_buf())
        );
        assert!(resolve_output(Some(PathBuf::new()), &one).is_err());
        assert!(resolve_output(Some(dir.path().join("missing/out.md")), &one).is_err());
    }

    #[test]
    fn commit_direct_rename_replaces_existing_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let final_path = dir.path().join("out.md");
        let temp_path = dir.path().join(".out.md.oryamd.tmp");
        std::fs::write(&final_path, "old").expect("write old");
        std::fs::write(&temp_path, "new").expect("write temp");

        let mut calls = 0;
        commit_with_rename(&final_path, &temp_path, |from, to| {
            calls += 1;
            std::fs::rename(from, to)
        })
        .expect("commit");

        assert_eq!(calls, 1);
        assert_eq!(
            std::fs::read_to_string(&final_path).expect("read final"),
            "new"
        );
        assert!(!temp_path.exists());
    }

    #[test]
    fn commit_uses_backup_when_direct_rename_is_rejected() {
        let dir = tempfile::tempdir().expect("temp dir");
        let final_path = dir.path().join("out.md");
        let temp_path = dir.path().join(".out.md.oryamd.tmp");
        let backup = dir.path().join(".out.md.oryamd.bak");
        std::fs::write(&final_path, "old").expect("write old");
        std::fs::write(&temp_path, "new").expect("write temp");

        let mut calls = 0;
        commit_with_rename(&final_path, &temp_path, |from, to| {
            calls += 1;
            if calls == 1 {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            std::fs::rename(from, to)
        })
        .expect("commit");

        assert_eq!(calls, 3);
        assert_eq!(
            std::fs::read_to_string(&final_path).expect("read final"),
            "new"
        );
        assert!(!backup.exists());
        assert!(!temp_path.exists());
    }

    #[test]
    fn commit_restores_backup_when_retry_fails() {
        let dir = tempfile::tempdir().expect("temp dir");
        let final_path = dir.path().join("out.md");
        let temp_path = dir.path().join(".out.md.oryamd.tmp");
        let backup = dir.path().join(".out.md.oryamd.bak");
        std::fs::write(&final_path, "old").expect("write old");
        std::fs::write(&temp_path, "new").expect("write temp");

        let mut calls = 0;
        let result = commit_with_rename(&final_path, &temp_path, |from, to| {
            calls += 1;
            match calls {
                1 => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
                3 => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
                _ => std::fs::rename(from, to),
            }
        });
        assert!(result.is_err());

        assert_eq!(calls, 4);
        assert_eq!(
            std::fs::read_to_string(&final_path).expect("read final"),
            "old"
        );
        assert!(!backup.exists());
        assert!(temp_path.exists());
    }

    #[test]
    fn commit_does_not_move_a_directory_destination() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("target");
        let temp_path = dir.path().join(".target.oryamd.tmp");
        std::fs::create_dir(&target).expect("create dir");
        std::fs::write(&temp_path, "new").expect("write temp");

        let mut calls = 0;
        let result = commit_with_rename(&target, &temp_path, |_, _| {
            calls += 1;
            Err(io::Error::from(io::ErrorKind::AlreadyExists))
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
        assert!(target.is_dir());
        assert_eq!(std::fs::read_dir(&target).expect("read dir").count(), 0);
        assert!(temp_path.exists());
    }

    #[test]
    fn temp_output_commit_error_removes_temp_and_keeps_existing_target() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("target");
        std::fs::create_dir(&target).expect("create dir");

        let mut temp = TempOutput::new(&target).expect("temp output");
        temp.file().write_all(b"new").expect("write temp");
        assert!(matches!(
            temp.commit(),
            Err(PipelineError::Io(IoError::Io(_)))
        ));

        assert!(target.is_dir());
        assert_eq!(std::fs::read_dir(&target).expect("read dir").count(), 0);
        assert!(!dir.path().join(".target.oryamd.tmp").exists());
    }

    #[test]
    fn output_paths_detect_stem_collisions() {
        let dir = PathBuf::from("out");
        let inputs = vec![PathBuf::from("a/one.txt"), PathBuf::from("b/one.txt")];
        let output = ResolvedOutput::Directory(dir.clone());
        assert!(output_paths(&inputs, &output).is_err());
        let inputs = vec![PathBuf::from("a/one.txt"), PathBuf::from("b/two.txt")];
        assert_eq!(
            output_paths(&inputs, &output).unwrap(),
            vec![Some(dir.join("one.md")), Some(dir.join("two.md"))]
        );
    }

    #[test]
    fn batch_code_is_three_only_on_partial_success() {
        assert_eq!(batch_exit_code(2, 2, &[]), 0);
        assert_eq!(batch_exit_code(2, 1, &[2]), 3);
        assert_eq!(batch_exit_code(2, 0, &[2, 1]), 2);
        assert_eq!(batch_exit_code(1, 0, &[1]), 1);
    }

    #[test]
    fn default_threads_is_positive() {
        assert!(default_threads() >= 1);
    }

    #[test]
    fn format_table_matches_decoder_registry() {
        let ids: Vec<&str> = FORMATS.map(|(id, _, _)| id).into();
        assert_eq!(ids, DecoderRegistry::new().ids().collect::<Vec<_>>());
    }
}
