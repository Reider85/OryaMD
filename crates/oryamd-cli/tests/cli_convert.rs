//! CLI plumbing tests for the conversion commands.

use assert_cmd::Command;
use predicates::prelude::*;
use predicates::str::contains;

fn binary() -> Command {
    Command::new(assert_cmd::cargo_bin!("oryamd"))
}

const EXPECTED_FORMATS: &str = concat!(
    "txt  .txt        Plain text; structure detected by heuristics\n",
    "csv  .csv        Delimited values (comma, semicolon, tab)\n",
    "html .html .htm  HTML documents\n",
);

#[test]
fn formats_lists_supported_formats_in_stable_order() {
    let output = binary().arg("formats").assert().success();
    let stdout = std::str::from_utf8(&output.get_output().stdout).expect("utf-8 stdout");
    assert_eq!(stdout, EXPECTED_FORMATS);
    assert!(stdout.contains("txt") && stdout.contains("csv") && stdout.contains("html"));
    assert!(stdout.contains(".txt") && stdout.contains(".csv"));
    assert!(stdout.contains(".html") && stdout.contains(".htm"));
    assert!(
        output.get_output().stderr.is_empty(),
        "logs leaked into stderr"
    );
}

#[test]
fn formats_output_is_independent_of_log_level() {
    let first = binary().arg("formats").assert().success();
    let second = binary()
        .arg("formats")
        .env("ORYAMD_LOG", "debug")
        .assert()
        .success();
    assert_eq!(first.get_output().stdout, second.get_output().stdout);
    assert_eq!(
        std::str::from_utf8(&first.get_output().stdout).expect("utf-8 stdout"),
        EXPECTED_FORMATS
    );
}

#[test]
fn zero_threads_is_a_config_error_with_clean_stdout() {
    binary()
        .args(["convert", "does-not-matter.txt", "--threads", "0"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("threads must be at least 1"));
}

#[test]
fn selector_requires_html_format() {
    binary()
        .args([
            "convert",
            "does-not-matter.txt",
            "--format",
            "txt",
            "--selector",
            ".x",
        ])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("html selector"));
}

#[test]
fn missing_input_is_an_io_error() {
    binary()
        .arg("convert")
        .arg("definitely-absent-input.txt")
        .assert()
        .code(2)
        .stdout("")
        .stderr(contains("oryamd"));
}

#[test]
fn csv_conversion_is_deterministic_across_thread_counts() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("input.csv");
    std::fs::write(&path, "a,b\nc,d\n").expect("write input");
    let path = path.to_str().expect("utf-8 path");
    let binary = assert_cmd::cargo_bin!("oryamd");
    let expected = "| a | b |\n| --- | --- |\n| c | d |\n";

    let mut outputs = Vec::new();
    for threads in ["1", "4"] {
        let output = std::process::Command::new(binary)
            .args(["convert", path, "--threads", threads])
            .output()
            .expect("run binary");
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("E2"));
        outputs.push(output.stdout);
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn html_conversion_is_deterministic_and_respects_selector() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("input.html");
    std::fs::write(
        &path,
        "<h1>Title</h1><p>keep</p><p class=\"drop\">skip</p>\
         <table><tr><th>a</th><th>b</th></tr><tr><td>c</td><td>d</td></tr></table>",
    )
    .expect("write input");
    let path = path.to_str().expect("utf-8 path");
    let binary_path = assert_cmd::cargo_bin!("oryamd");

    let mut outputs = Vec::new();
    for threads in ["1", "4"] {
        let output = std::process::Command::new(binary_path)
            .args(["convert", path, "--threads", threads])
            .output()
            .expect("run binary");
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!String::from_utf8_lossy(&output.stderr).contains("E2"));
        outputs.push(output.stdout);
    }
    assert_eq!(outputs[0], outputs[1]);
    let markdown = String::from_utf8(outputs[0].clone()).expect("utf8");
    assert!(markdown.starts_with("# Title\n"));
    assert!(markdown.contains("| a | b |"));
    assert!(markdown.contains("| c | d |"));

    binary()
        .args(["convert", path, "--selector", "h1"])
        .assert()
        .success()
        .stdout("# Title\n")
        .stdout(contains("keep").not());
}

#[test]
fn usage_errors_exit_with_code_one() {
    binary()
        .arg("convert")
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("required"));
}

#[test]
fn warnings_go_to_stderr_and_stdout_stays_clean_markdown() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("input.txt");
    std::fs::write(&path, b"hello \x01world here\n").expect("write input");
    let path = path.to_str().expect("utf-8 path");

    binary()
        .args(["convert", path])
        .assert()
        .success()
        .stdout(contains("hello"))
        .stdout(contains("world"))
        .stdout(contains("recovery").not())
        .stderr(contains("recovered corrupt input"));
}

#[test]
fn oryamd_log_off_suppresses_events_but_not_markdown() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("input.txt");
    std::fs::write(&path, b"hello \x01world here\n").expect("write input");
    let path = path.to_str().expect("utf-8 path");

    binary()
        .args(["convert", path])
        .env("ORYAMD_LOG", "off")
        .assert()
        .success()
        .stdout(contains("hello"))
        .stderr(contains("recovered").not());
}

#[test]
fn txt_structure_detection_produces_heading_and_list() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("input.txt");
    std::fs::write(&path, "Introduction\n\n1. First\n2. Second\n").expect("write input");
    let path = path.to_str().expect("utf-8 path");

    binary()
        .args(["convert", path])
        .assert()
        .success()
        .stdout("# Introduction\n\n1. First\n2. Second\n");

    binary()
        .args(["convert", path, "--detect", "off"])
        .assert()
        .success()
        .stdout("Introduction\n\n1. First\n2. Second\n");

    let expected = "# Introduction\n\n1. First\n2. Second\n";
    let binary_path = assert_cmd::cargo_bin!("oryamd");
    for threads in ["1", "4"] {
        let output = std::process::Command::new(binary_path)
            .args(["convert", path, "--threads", threads])
            .output()
            .expect("run binary");
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    }
}

#[test]
fn info_and_debug_events_are_written_to_stderr() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("input.txt");
    std::fs::write(&path, b"hello world\n").expect("write input");
    let path = path.to_str().expect("utf-8 path");

    binary()
        .args(["convert", path])
        .assert()
        .success()
        .stdout(contains("hello world"))
        .stdout(contains("conversion started").not())
        .stderr(contains("conversion started"))
        .stderr(contains("conversion finished"));

    binary()
        .args(["convert", path])
        .env("ORYAMD_LOG", "debug")
        .assert()
        .success()
        .stdout(contains("hello world"))
        .stderr(contains("format detected"));
}

fn entries(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn single_input_writes_to_file_or_directory() {
    let dir = tempfile::tempdir().expect("temp dir");
    let input = dir.path().join("report.txt");
    std::fs::write(&input, "Introduction\n\nsome body sentence.\n").expect("write input");

    let file = dir.path().join("result.md");
    binary()
        .args([
            "convert",
            input.to_str().unwrap(),
            "-o",
            file.to_str().unwrap(),
        ])
        .assert()
        .code(0)
        .stdout("");
    assert_eq!(
        std::fs::read_to_string(&file).expect("read output"),
        "# Introduction\n\nsome body sentence.\n"
    );

    let outdir = dir.path().join("out");
    std::fs::create_dir(&outdir).expect("create dir");
    binary()
        .args([
            "convert",
            input.to_str().unwrap(),
            "-o",
            outdir.to_str().unwrap(),
        ])
        .assert()
        .code(0)
        .stdout("");
    assert_eq!(entries(&outdir), vec!["report.md"]);
    assert_eq!(
        std::fs::read_to_string(outdir.join("report.md")).expect("read output"),
        "# Introduction\n\nsome body sentence.\n"
    );
}

#[test]
fn several_inputs_are_written_into_existing_directory() {
    let dir = tempfile::tempdir().expect("temp dir");
    let first = dir.path().join("one.txt");
    let second = dir.path().join("two.txt");
    std::fs::write(&first, "first\n").expect("write");
    std::fs::write(&second, "second\n").expect("write");
    let outdir = dir.path().join("out");
    std::fs::create_dir(&outdir).expect("create dir");

    binary()
        .args([
            "convert",
            first.to_str().unwrap(),
            second.to_str().unwrap(),
            "-o",
            outdir.to_str().unwrap(),
        ])
        .assert()
        .code(0)
        .stdout("");
    assert_eq!(entries(&outdir), vec!["one.md", "two.md"]);
}

#[test]
fn partial_batch_failure_returns_three_without_temp_files() {
    let dir = tempfile::tempdir().expect("temp dir");
    let good = dir.path().join("good.txt");
    let bad = dir.path().join("bad.txt");
    std::fs::write(&good, "good text\n").expect("write");
    std::fs::write(&bad, b"bad\0binary\n").expect("write");
    let outdir = dir.path().join("out");
    std::fs::create_dir(&outdir).expect("create dir");

    binary()
        .args([
            "convert",
            good.to_str().unwrap(),
            bad.to_str().unwrap(),
            "-o",
            outdir.to_str().unwrap(),
        ])
        .assert()
        .code(3)
        .stdout("")
        .stderr(contains("bad.txt"));
    assert_eq!(entries(&outdir), vec!["good.md"]);
    assert!(
        entries(&outdir).iter().all(|name| !name.ends_with(".tmp")),
        "temporary files were left behind"
    );
}

#[test]
fn stem_collision_and_directory_input_are_config_errors() {
    let dir = tempfile::tempdir().expect("temp dir");
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested).expect("create dir");
    let first = dir.path().join("same.txt");
    let second = nested.join("same.txt");
    std::fs::write(&first, "a\n").expect("write");
    std::fs::write(&second, "b\n").expect("write");
    let outdir = dir.path().join("out");
    std::fs::create_dir(&outdir).expect("create dir");

    binary()
        .args([
            "convert",
            first.to_str().unwrap(),
            second.to_str().unwrap(),
            "-o",
            outdir.to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("collision"));
    assert!(entries(&outdir).is_empty());

    binary()
        .args(["convert", outdir.to_str().unwrap()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("directory inputs"));
}

#[test]
fn invalid_output_targets_are_config_errors() {
    let dir = tempfile::tempdir().expect("temp dir");
    let first = dir.path().join("one.txt");
    let second = dir.path().join("two.txt");
    std::fs::write(&first, "a\n").expect("write");
    std::fs::write(&second, "b\n").expect("write");
    let file = dir.path().join("out.md");

    binary()
        .args(["convert", first.to_str().unwrap(), second.to_str().unwrap()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("existing directory"));

    binary()
        .args([
            "convert",
            first.to_str().unwrap(),
            second.to_str().unwrap(),
            "-o",
            file.to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("existing directory"));

    let missing = dir.path().join("absent");
    let mut missing_dir = missing.to_str().unwrap().to_string();
    missing_dir.push(std::path::MAIN_SEPARATOR);
    binary()
        .args(["convert", first.to_str().unwrap(), "-o", &missing_dir])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("does not exist"));

    binary()
        .args([
            "convert",
            first.to_str().unwrap(),
            "-o",
            missing.join("out.md").to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("does not exist"));

    binary()
        .args(["convert", first.to_str().unwrap(), "-o", ""])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("--output"));

    binary()
        .args([
            "convert",
            first.to_str().unwrap(),
            "-o",
            file.join("child.md").to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("does not exist"));
    assert!(!file.exists());
    assert!(entries(dir.path())
        .iter()
        .all(|name| !name.ends_with(".tmp")));
}

#[test]
fn binary_input_is_a_format_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    let input = dir.path().join("binary.txt");
    std::fs::write(&input, b"a\0b\n").expect("write");

    binary()
        .args(["convert", input.to_str().unwrap()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("oryamd"));
}

#[test]
fn forced_txt_decoder_does_not_build_tables_from_csv() {
    let dir = tempfile::tempdir().expect("temp dir");
    let input = dir.path().join("data.csv");
    std::fs::write(&input, "a,b\nc,d\n").expect("write");

    binary()
        .args(["convert", input.to_str().unwrap(), "--format", "txt"])
        .assert()
        .success()
        .stdout("a,b\nc,d\n")
        .stdout(contains("| a | b |").not());

    binary()
        .args(["convert", input.to_str().unwrap(), "--format", "auto"])
        .assert()
        .success()
        .stdout(contains("| a | b |"));
}

#[test]
fn selector_is_rejected_for_auto_detected_non_html() {
    let dir = tempfile::tempdir().expect("temp dir");
    let input = dir.path().join("plain.txt");
    std::fs::write(&input, "just plain text\n").expect("write");

    binary()
        .args(["convert", input.to_str().unwrap(), "--selector", "h1"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("html selector"));
}

#[test]
fn existing_output_file_is_overwritten_without_temp_leftovers() {
    let dir = tempfile::tempdir().expect("temp dir");
    let input = dir.path().join("input.txt");
    let output = dir.path().join("output.md");
    std::fs::write(&input, "new content\n").expect("write input");
    std::fs::write(&output, "old content\n").expect("write output");

    binary()
        .args([
            "convert",
            input.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
        ])
        .assert()
        .code(0)
        .stdout("");

    assert_eq!(
        std::fs::read_to_string(&output).expect("read output"),
        "# new content\n"
    );
    assert!(
        entries(dir.path())
            .iter()
            .all(|name| !name.ends_with(".tmp")),
        "temporary files were left behind"
    );
}

#[test]
fn failed_conversion_preserves_existing_output_and_leaves_no_temp() {
    let dir = tempfile::tempdir().expect("temp dir");
    let input = dir.path().join("input.txt");
    let output = dir.path().join("output.md");
    std::fs::write(&input, b"bad\0binary\n").expect("write input");
    std::fs::write(&output, "previous content\n").expect("write output");

    binary()
        .args([
            "convert",
            input.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
        ])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("oryamd"));

    assert_eq!(
        std::fs::read_to_string(&output).expect("read output"),
        "previous content\n"
    );
    assert!(
        entries(dir.path())
            .iter()
            .all(|name| !name.ends_with(".tmp") && !name.ends_with(".bak")),
        "temporary files were left behind"
    );
}

#[test]
fn table_sensitivity_controls_cli_acceptance_and_rejects_invalid_values() {
    let dir = tempfile::tempdir().expect("temp dir");
    let input = dir.path().join("three_rows.txt");
    std::fs::write(&input, b"Name|Age|City\nAlice|30|NY\nBob|25|LA\n").expect("write input");

    let low = binary()
        .args([
            "convert",
            input.to_str().unwrap(),
            "--table-sensitivity",
            "low",
        ])
        .assert()
        .success();
    let normal = binary()
        .args([
            "convert",
            input.to_str().unwrap(),
            "--table-sensitivity",
            "normal",
        ])
        .assert()
        .success();
    let high = binary()
        .args([
            "convert",
            input.to_str().unwrap(),
            "--table-sensitivity",
            "high",
        ])
        .assert()
        .success();
    assert!(
        !String::from_utf8_lossy(&low.get_output().stdout).contains("| Name | Age | City |"),
        "low sensitivity must reject the disputed table"
    );
    assert_eq!(normal.get_output().stdout, high.get_output().stdout);
    assert!(
        String::from_utf8_lossy(&normal.get_output().stdout).contains("| Name | Age | City |"),
        "normal/high sensitivity must accept the disputed table"
    );

    binary()
        .args([
            "convert",
            input.to_str().unwrap(),
            "--table-sensitivity",
            "extreme",
        ])
        .assert()
        .code(1)
        .stdout("")
        .stderr(contains("table-sensitivity"));
}

#[test]
fn high_sensitivity_accepts_short_delimiter_runs() {
    let dir = tempfile::tempdir().expect("temp dir");
    let input = dir.path().join("two_rows.txt");
    std::fs::write(&input, b"Name|Age|City\nAlice|30|NY\n").expect("write input");

    let normal = binary()
        .args(["convert", input.to_str().unwrap()])
        .assert()
        .success();
    let high = binary()
        .args([
            "convert",
            input.to_str().unwrap(),
            "--table-sensitivity",
            "high",
        ])
        .assert()
        .success();
    assert!(!String::from_utf8_lossy(&normal.get_output().stdout).contains("| Name |"));
    assert!(String::from_utf8_lossy(&high.get_output().stdout).contains("| Name | Age | City |"));
}

#[test]
fn profile_backed_cli_conversion_matches_corpus_golden_and_is_thread_deterministic() {
    let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("corpus")
        .join("txt")
        .join("txt_09_table_pipe_separator.txt");
    let golden = corpus.with_extension("golden.md");
    let expected = std::fs::read(&golden).expect("read golden");
    for threads in ["1", "4"] {
        let output = binary()
            .args(["convert", corpus.to_str().unwrap(), "--threads", threads])
            .assert()
            .success();
        assert_eq!(output.get_output().stdout, expected, "threads={threads}");
    }
}
