//! Command-line entry point for OryaMD.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};
use oryamd_core::{
    run_pipeline, ByteSource, ConfigError, ConvertOptions, DecodeCfg, DecodeError, DetectCfg,
    DetectMode, Format, IoError, OutputTarget, PipelineError, PipelineHooks, RenderError,
    Unsupported, BUFFER_DEFAULT_BYTES,
};
use oryamd_decoders::{format_id, DecoderRegistry};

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

fn main() {
    let args = Args::parse();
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
    let decode_cfg = DecodeCfg::default();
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
        Box::new(|stream, _cfg| stream),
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

fn exit_code(error: &PipelineError) -> i32 {
    match error {
        PipelineError::Config(_) => 1,
        PipelineError::Io(_) => 2,
        PipelineError::Decode(error) => match error {
            DecodeError::Io(_) => 2,
            _ => 1,
        },
        PipelineError::Render(error) => match error {
            RenderError::Io(_) => 2,
            _ => 1,
        },
    }
}
