use std::process::Command;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_chunkfscli"))
}

#[test]
fn quickcdc_is_listed_in_help() {
    let output = binary().arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("quick"));
    assert!(help.contains("--quick-jump"));
    assert!(help.contains("--quick-normalization"));
    assert!(help.contains("--quick-no-duplicate-jumps"));
}

#[test]
fn quickcdc_measurement_runs_and_invalid_parameters_fail_cleanly() {
    let dir = std::env::temp_dir().join(format!("chunkfs-quick-cli-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let input = dir.join("input");
    std::fs::write(
        &input,
        (0..100_003).map(|i| (i % 251) as u8).collect::<Vec<_>>(),
    )
    .unwrap();
    let run = |minimum: &str, jump: &str| {
        binary()
            .args([
                "--database",
                "hashmap",
                "--hasher",
                "sha256",
                "--chunker",
                "quick",
                "--min",
                minimum,
                "--avg",
                "4",
                "--max",
                "16",
                "--quick-jump",
                jump,
                "--quick-normalization",
                "1",
                "--report-path",
            ])
            .arg(&dir)
            .args(["measure", "--dataset-path"])
            .arg(&input)
            .args(["--dataset-name", "quick-smoke", "--count", "1"])
            .output()
            .unwrap()
    };
    let output = run("1", "1");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = std::fs::read_to_string(dir.join("report.csv")).unwrap();
    assert!(report.contains("QuickCDC"));
    assert!(report.contains("quick-smoke"));
    for (min, jump) in [("0", "0"), ("8", "8"), ("1", "2")] {
        let output = run(min, jump);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("panicked"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}
