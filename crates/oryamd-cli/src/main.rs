//! Command-line entry point for OryaMD.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;

use clap::error::ErrorKind;
use clap::{Parser, Subcommand, ValueEnum};
use oryamd_core::{
    run_pipeline, ByteSource, ConfigError, ConvertOptions, DecodeCfg, DecodeError, DetectCfg,
    DetectMode, Format, IoError, OutputTarget, PipelineError, PipelineHooks, RenderError,
    Unsupported, BUFFER_DEFAULT_BYTES,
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

#[derive(Debug, Parser)]
#[command(name = "oryamd", version, about = "Convert documents to Markdown")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    Convert {
        input: PathBuf,
        #[arg(long, value_enum, default_value = "auto")]
        format: CliFormat,
        #[arg(long, value_enum, default_value = "auto")]
        detect: CliDetectMode,
        #[arg(long)]
        selector: Option<String>,
        #[arg(long, short)]
        output: Option<PathBuf>,
        #[arg(long, default_value_t = 1)]
        threads: usize,
    },
    Formats,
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
    match run_command(args) {
        Ok(()) => {}
        Err(error) => {
            eprintln!("oryamd: {error}");
            std::process::exit(exit_code(&error));
        }
    }
}

fn run_command(args: Args) -> Result<(), PipelineError> {
    let Command::Convert {
        input,
        format,
        detect,
        selector,
        output,
        threads,
    } = args.command
    else {
        println!("txt\ncsv\nhtml");
        return Ok(());
    };

    let options = ConvertOptions {
        format: format.into(),
        threads,
        detect: detect.into(),
        html_selector: selector,
        output: match output {
            Some(path) => OutputTarget::File(path),
            None => OutputTarget::Stdout,
        },
    };
    options.validate()?;

    let source = ByteSource::from_path(&input, BUFFER_DEFAULT_BYTES)?;
    let decode_cfg = DecodeCfg {
        html_selector: options.html_selector.clone(),
        ..DecodeCfg::default()
    };
    let detect_cfg = DetectCfg {
        mode: options.detect,
    };
    let registry = Arc::new(DecoderRegistry::new());
    let format_registry = Arc::clone(&registry);
    let hooks = PipelineHooks::new(
        Box::new(move |head, path| {
            oryamd_decoders::detect_format(format_registry.as_slice(), path, head)
        }),
        Box::new(move |src, file_format, cfg| {
            let id = format_id(file_format);
            let decoder = registry.get(id).ok_or_else(|| {
                DecodeError::Unsupported(Unsupported::Format(format!("no decoder for '{id}'")))
            })?;
            decoder.decode(src, cfg)
        }),
        Box::new(oryamd_detect::analyze),
    );

    match options.output.clone() {
        OutputTarget::Stdout => {
            let stdout = std::io::stdout();
            let mut writer = BufWriter::with_capacity(1024 * 1024, stdout.lock());
            let result = run_pipeline(
                source,
                Some(&input),
                &options,
                &decode_cfg,
                &detect_cfg,
                hooks,
                &mut writer,
            );
            writer.flush().map_err(IoError::from)?;
            let _ = result?;
        }
        OutputTarget::File(path) => {
            let file = std::fs::File::create(&path).map_err(IoError::from)?;
            let mut writer = BufWriter::with_capacity(1024 * 1024, file);
            let result = run_pipeline(
                source,
                Some(&input),
                &options,
                &decode_cfg,
                &detect_cfg,
                hooks,
                &mut writer,
            );
            writer.flush().map_err(IoError::from)?;
            let _ = result?;
        }
        OutputTarget::Directory(_) => {
            return Err(PipelineError::Config(ConfigError::Other(
                "directory output is not supported".into(),
            )))
        }
    }

    Ok(())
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
}
