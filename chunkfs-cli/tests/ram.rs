mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::workdir;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_chunkfscli"))
}

/// Checks the average length of unique chunks, which depends on the cut rule and the window.
///
/// The input repeats the bytes 0..=250. Every full chunk starts with 0 and ends with the first 250
/// after the window, so there are two unique chunks: the full one and the shorter last one.
fn assert_ram_is_reported(dir: &Path, output: &Output, avg_chunk_size: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");

    let mut report = csv::Reader::from_path(dir.join("report/report.csv")).unwrap();
    let headers = report.headers().unwrap().clone();
    let row = report.records().next().unwrap().unwrap();
    let field = |name: &str| &row[headers.iter().position(|header| header == name).unwrap()];

    assert!(field("chunker").starts_with("RAM, "), "{row:?}");
    assert_eq!(field("avg_chunk_size"), avg_chunk_size, "{row:?}");
}

#[test]
fn measure_runs_with_ram_and_reports_it() {
    let dir = workdir();
    let dir = dir.path();

    let output = binary()
        .args([
            "--database",
            "hashmap",
            "--hasher",
            "sha256",
            "--chunker",
            "ram",
        ])
        .args(["--min", "2", "--avg", "8", "--max", "64", "--report-path"])
        .arg(dir.join("report"))
        .args(["measure", "--dataset-path"])
        .arg(dir.join("input"))
        .args(["--dataset-name", "smoke", "--count", "1"])
        .output()
        .unwrap();

    // The window is avg - 256 = 7936: chunks of 8032 bytes and a tail of 3619.
    assert_ram_is_reported(dir, &output, "5825");
}

#[test]
fn run_config_accepts_ram() {
    let dir = workdir();
    let dir = dir.path();
    let config = format!(
        "[args]\ndatabase = \"hashmap\"\nhasher = \"sha256\"\nchunker = \"ram\"\n\
         min = 8\navg = 8\nmax = 64\nreport-path = {:?}\n\n\
         [command.measure]\ndataset-path = {:?}\ndataset-name = \"smoke\"\ncount = 1\ncleanup = true\n",
        dir.join("report"),
        dir.join("input"),
    );
    let path = dir.join("config.toml");
    std::fs::write(&path, config).unwrap();

    let output = binary()
        .arg("--config")
        .arg(&path)
        .arg("run-config")
        .output()
        .unwrap();

    // The window is min - 1 = 8191: chunks of 8283 bytes and a tail of 607.
    assert_ram_is_reported(dir, &output, "4445");
}
