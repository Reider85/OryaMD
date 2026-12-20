//! CLI plumbing tests for the conversion commands.

use assert_cmd::Command;
use predicates::prelude::*;
use predicates::str::contains;

fn binary() -> Command {
    Command::new(assert_cmd::cargo_bin!("oryamd"))
}

#[test]
fn formats_lists_supported_formats() {
    binary()
        .arg("formats")
        .assert()
        .success()
        .stdout(contains("txt"))
        .stdout(contains("csv"))
        .stdout(contains("html"));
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
