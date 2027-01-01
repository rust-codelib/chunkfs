mod common;

use std::path::Path;
use std::process::{Command, Output};

fn measure(dir: &Path, chunker: &str, window: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_chunkfscli"));
    if let Some(width) = window {
        command.args(["--lmc-window", width]);
    }
    command
        .args([
            "--database",
            "hashmap",
            "--hasher",
            "sha256",
            "--chunker",
            chunker,
            "--min",
            "1",
            "--avg",
            "4",
            "--max",
            "16",
            "--report-path",
        ])
        .arg(dir.join("report"))
        .args(["measure", "--dataset-path"])
        .arg(dir.join("input"))
        .args(["--dataset-name", "lmc", "--count", "1"])
        .output()
        .unwrap()
}

fn check_report(dir: &Path, output: Output, width: usize, chunks: usize) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut report = csv::Reader::from_path(dir.join("report/report.csv")).unwrap();
    let headers = report.headers().unwrap().clone();
    let column = |name| headers.iter().position(|field| field == name).unwrap();
    let row = report.records().last().unwrap().unwrap();
    assert_eq!(
        &row[column("chunker")],
        format!("LmcChunker-w{width}-min1024-avg4096-max16384")
    );
    assert_eq!(row[column("chunk_count")].parse::<usize>().unwrap(), chunks);
}

fn dataset() -> tempfile::TempDir {
    let dir = common::workdir();
    // Equal peaks two bytes apart survive only radius 1. The next pair
    // survives radii 1 and 2, but the estimated window suppresses both pairs.
    let mut data = vec![0; 4096];
    for index in [1023, 1025, 2079, 2084] {
        data[index] = 255;
    }
    std::fs::write(dir.path().join("input"), data).unwrap();
    dir
}

#[test]
fn window_changes_the_measured_boundaries() {
    let dir = dataset();
    let dir = dir.path();
    for (window, width, count) in [(Some("3"), 3, 3), (Some("5"), 5, 2), (None, 657, 1)] {
        check_report(dir, measure(dir, "lmc", window), width, count);
    }
}

fn run_config(dir: &Path, chunker: &str, width: usize) -> Output {
    let config = format!(
        r#"[args]
database = "hashmap"
hasher = "sha256"
chunker = "{chunker}"
min = 1
avg = 4
max = 16
lmc-window = {width}
report-path = {:?}

[command.measure]
dataset-path = {:?}
dataset-name = "lmc"
count = 1
cleanup = true
"#,
        dir.join("report"),
        dir.join("input"),
    );
    let path = dir.join("config.toml");
    std::fs::write(&path, config).unwrap();
    Command::new(env!("CARGO_BIN_EXE_chunkfscli"))
        .arg("--config")
        .arg(path)
        .arg("run-config")
        .output()
        .unwrap()
}

#[test]
fn run_config_uses_window_in_bytes() {
    let dir = dataset();
    let dir = dir.path();
    check_report(dir, run_config(dir, "lmc", 5), 5, 2);
}

#[test]
fn other_chunkers_reject_lmc_window_in_cli_and_toml() {
    let dir = common::workdir();
    let dir = dir.path();
    for output in [
        measure(dir, "rabin", Some("512")),
        run_config(dir, "rabin", 512),
    ] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains("--lmc-window requires --chunker lmc"),
            "{stderr}"
        );
        assert!(!dir.join("report/report.csv").exists());
    }
}

#[test]
fn invalid_window_is_rejected_before_measurement() {
    let dir = common::workdir();
    let output = measure(dir.path(), "lmc", Some("512"));
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("odd window"));
    assert!(!dir.path().join("report/report.csv").exists());
}
