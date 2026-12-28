use std::process::Command;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_chunkfscli"))
}

#[test]
fn gear_is_listed_in_help() {
    let output = binary().arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("gear"));
}

#[test]
fn gear_measurement_runs_and_invalid_sizes_fail_cleanly() {
    let dir = std::env::temp_dir().join(format!("chunkfs-gear-cli-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let input = dir.join("input");
    std::fs::write(
        &input,
        (0..100_003).map(|i| (i % 251) as u8).collect::<Vec<_>>(),
    )
    .unwrap();
    let run = |(min, avg, max): (&str, &str, &str)| {
        binary()
            .args([
                "--database",
                "hashmap",
                "--hasher",
                "sha256",
                "--chunker",
                "gear",
                "--min",
                min,
                "--avg",
                avg,
                "--max",
                max,
                "--report-path",
            ])
            .arg(&dir)
            .args(["measure", "--dataset-path"])
            .arg(&input)
            .args(["--dataset-name", "gear-smoke", "--count", "1"])
            .output()
            .unwrap()
    };
    let output = run(("2", "4", "8"));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = std::fs::read_to_string(dir.join("report.csv")).unwrap();
    assert!(report.contains("Gear"));
    assert!(report.contains("gear-smoke"));
    for sizes in [("0", "4", "8"), ("8", "4", "16"), ("2", "64", "8")] {
        let output = run(sizes);
        assert!(!output.status.success(), "{sizes:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("invalid chunk sizes"), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
