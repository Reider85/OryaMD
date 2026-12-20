//! CLI plumbing tests for the conversion commands.

use assert_cmd::Command;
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
fn stub_decoder_reports_to_stderr_for_both_thread_counts() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("input.txt");
    std::fs::write(&path, "hello world\n").expect("write input");
    let path = path.to_str().expect("utf-8 path");

    for threads in ["1", "4"] {
        binary()
            .args(["convert", path, "--threads", threads])
            .assert()
            .code(1)
            .stdout("")
            .stderr(contains("E2"));
    }
}
