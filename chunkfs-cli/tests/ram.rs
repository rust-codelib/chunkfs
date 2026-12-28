use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_chunkfscli"))
}

fn workdir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("chunkfs-ram-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("report")).unwrap();
    let data: Vec<u8> = (0..100_003).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.join("input"), data).unwrap();
    dir
}

fn assert_ram_is_reported(dir: &Path, output: &Output) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    let report = std::fs::read_to_string(dir.join("report/report.csv")).unwrap();
    assert!(report.contains("RAM"), "{report}");
}

#[test]
fn measure_runs_with_ram_and_reports_it() {
    let dir = workdir("measure");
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
    assert_ram_is_reported(&dir, &output);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn run_config_accepts_ram() {
    let dir = workdir("config");
    let config = format!(
        "[args]\ndatabase = \"hashmap\"\nhasher = \"sha256\"\nchunker = \"ram\"\n\
         min = 2\navg = 8\nmax = 64\nreport-path = {:?}\n\n\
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
    assert_ram_is_reported(&dir, &output);
    std::fs::remove_dir_all(dir).unwrap();
}
