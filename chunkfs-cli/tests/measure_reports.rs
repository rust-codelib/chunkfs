mod common;

use common::workdir;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn measure_command(dir: &Path, dataset: &Path) -> Command {
    fixed_size_command(dir, dataset, "1", "3")
}

fn fixed_size_command(dir: &Path, dataset: &Path, size: &str, count: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_chunkfscli"));
    command
        .args(["--database", "hashmap", "--hasher", "sha256"])
        .args([
            "--chunker",
            "fixed-size",
            "--min",
            size,
            "--avg",
            size,
            "--max",
            size,
        ])
        .arg("--report-path")
        .arg(dir.join("report"))
        .args(["measure", "--dataset-path"])
        .arg(dataset)
        .arg("--dataset-name")
        .arg(dataset.file_name().unwrap())
        .args(["--count", count]);
    command
}

fn measure(dir: &Path, dataset: &Path, fills: &[&Path]) -> Output {
    let mut command = measure_command(dir, dataset);
    for fill in fills {
        command.arg("--fill-paths").arg(fill);
    }
    command.output().unwrap()
}

fn assert_conflict(output: Output, report: &Path, input: &Path) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    for path in [report, input] {
        assert!(stderr.contains(path.to_str().unwrap()), "{stderr}");
    }
}

#[test]
fn neither_report_can_overwrite_the_dataset() {
    for name in ["report.csv", "distribution.0.json"] {
        let dir = workdir();
        let report = dir.path().join("report");
        let dataset = report.join(name);
        fs::rename(dir.path().join("input"), &dataset).unwrap();
        let before = fs::read(&dataset).unwrap();
        assert_conflict(measure(dir.path(), &dataset, &[]), &dataset, &dataset);
        assert!(fs::read(&dataset).unwrap() == before);
        assert_eq!(fs::read_dir(report).unwrap().count(), 1);
    }
}

#[test]
fn a_late_distribution_linked_to_a_fill_file_leaves_all_reports_untouched() {
    let dir = workdir();
    let dir = dir.path();
    let report = dir.join("report");
    let dataset = dir.join("input");
    let fill = dir.join("fill");
    let last = report.join("distribution.2.json");
    fs::write(&fill, "fill data").unwrap();
    fs::hard_link(&fill, &last).unwrap();
    fs::write(report.join("report.csv"), "previous").unwrap();
    fs::write(report.join("distribution.0.json"), "old").unwrap();
    assert_conflict(measure(dir, &dataset, &[&dataset, &fill]), &last, &fill);
    assert_eq!(fs::read(fill).unwrap(), b"fill data");
    assert_eq!(fs::read(report.join("report.csv")).unwrap(), b"previous");
    assert_eq!(
        fs::read(report.join("distribution.0.json")).unwrap(),
        b"old"
    );
    assert!(!report.join("distribution.1.json").exists());
}

#[cfg(unix)]
#[test]
fn a_csv_symlink_to_the_dataset_is_rejected() {
    let dir = workdir();
    let dataset = dir.path().join("input");
    let report = dir.path().join("report/report.csv");
    std::os::unix::fs::symlink(&dataset, &report).unwrap();
    let before = fs::read(&dataset).unwrap();
    assert_conflict(measure(dir.path(), &dataset, &[]), &report, &dataset);
    assert!(fs::read(dataset).unwrap() == before);
}

#[test]
fn measure_preserves_distributions_across_runs() {
    let dir = workdir();
    let dir = dir.path();
    let report = dir.join("report");
    let dataset = dir.join("input");
    let other = dir.join("other");
    fs::write(&other, [0; 4096]).unwrap();
    // Only the requested indices (0..3) are report paths.
    fs::hard_link(&dataset, report.join("distribution.3.json")).unwrap();

    let mut saved = Vec::new();
    for (input, size, suffixes) in [
        (&dataset, "1", &[""][..]),
        (&dataset, "2", &[".1", "", ""]),
        (&other, "2", &[".2", ".1"]),
        (&other, "2", &[".3", ".2"]),
    ] {
        let count = suffixes.len().to_string();
        let output = fixed_size_command(dir, input, size, &count)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        for (path, data) in &saved {
            assert_eq!(&fs::read(path).unwrap(), data);
        }
        for (index, suffix) in suffixes.iter().enumerate() {
            let path = report.join(format!("distribution.{index}{suffix}.json"));
            let data = fs::read(&path).unwrap();
            let pairs: Vec<(usize, u32)> = serde_json::from_slice(&data).unwrap();
            assert!(!pairs.is_empty());
            saved.push((path, data));
        }
    }
    let csv = fs::read_to_string(report.join("report.csv")).unwrap();
    assert_eq!(csv.lines().count(), 9);
}

#[test]
fn a_link_to_an_input_at_a_numbered_path_is_rejected_before_appending() {
    let dir = workdir();
    let dir = dir.path();
    let report = dir.join("report");
    let dataset = dir.join("input");
    let conflict = report.join("distribution.2.1.json");
    fs::write(report.join("distribution.2.json"), "old").unwrap();
    fs::hard_link(&dataset, &conflict).unwrap();
    assert_conflict(measure(dir, &dataset, &[]), &conflict, &dataset);
    assert_eq!(fs::read_dir(report).unwrap().count(), 2);
}

#[test]
fn zero_measurements_leave_reports_untouched() {
    let dir = workdir();
    let dir = dir.path();
    let output = fixed_size_command(dir, &dir.join("input"), "1", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_dir(dir.join("report")).unwrap().count(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn measure_accepts_more_fill_paths_than_open_files() {
    let dir = workdir();
    let dir = dir.path();
    let mut measure = measure_command(dir, &dir.join("input"));
    for i in 0..80 {
        let fill = dir.join(format!("fill-{i}"));
        fs::write(&fill, format!("chunk {i}")).unwrap();
        measure.arg("--fill-paths").arg(fill);
    }

    // Limit only the child process so other tests can run in parallel.
    let output = Command::new("sh")
        .args(["-c", r#"ulimit -n 64 && exec "$@""#, "sh"])
        .arg(measure.get_program())
        .args(measure.get_args())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(dir.join("report/distribution.2.json").is_file());
}

#[cfg(unix)]
#[test]
fn directories_and_symlinks_are_preserved() {
    use std::os::unix::fs::symlink;
    let dir = workdir();
    let dir = dir.path();
    let report = dir.join("report");
    let existing = dir.join("existing");
    let missing = dir.join("missing");
    fs::write(&existing, "old").unwrap();
    symlink(&existing, report.join("distribution.0.json")).unwrap();
    symlink(&missing, report.join("distribution.1.json")).unwrap();
    let directory = report.join("distribution.2.json");
    fs::create_dir(&directory).unwrap();
    symlink(&directory, report.join("distribution.2.1.json")).unwrap();
    let output = measure(dir, &dir.join("input"), &[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(existing).unwrap(), b"old");
    assert!(!missing.exists());
    assert!(directory.is_dir());
    assert!(report.join("distribution.2.1.json").is_symlink());
    assert!(report.join("distribution.2.2.json").is_file());
    for index in 0..2 {
        assert!(report
            .join(format!("distribution.{index}.json"))
            .is_symlink());
        assert!(report
            .join(format!("distribution.{index}.1.json"))
            .is_file());
    }
}

#[cfg(unix)]
#[test]
fn distributions_can_be_redirected_to_dev_null() {
    let dir = workdir();
    let report = dir.path().join("report");
    std::os::unix::fs::symlink("/dev/null", report.join("distribution.0.json")).unwrap();
    let output = measure(dir.path(), &dir.path().join("input"), &[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(report.join("distribution.2.json").is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn checking_a_fifo_does_not_wait_for_a_writer() {
    let dir = workdir();
    let dataset = dir.path().join("input");
    let report = dir.path().join("report");
    let fifo = report.join("distribution.0.json");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());

    // A later conflict must be detected before opening the FIFO for I/O.
    let conflict = report.join("distribution.1.json");
    fs::hard_link(&dataset, &conflict).unwrap();
    let measure = measure_command(dir.path(), &dataset);
    let output = Command::new("timeout")
        .arg("5")
        .arg(measure.get_program())
        .args(measure.get_args())
        .output()
        .unwrap();
    assert_conflict(output, &conflict, &dataset);
    assert!(!report.join("report.csv").exists());
}
