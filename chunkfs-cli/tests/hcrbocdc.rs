use std::process::Command;

#[test]
fn hcrbocdc_can_measure_a_file_by_name() {
    let dir = std::env::temp_dir().join(format!("chunkfs-hcrbocdc-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let input = dir.join("input");
    std::fs::write(&input, [42; 65537]).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_chunkfscli"))
        .args([
            "--database",
            "hashmap",
            "--hasher",
            "sha256",
            "--chunker",
            "hcrbocdc",
            "--min",
            "2",
            "--avg",
            "8",
            "--max",
            "64",
            "--report-path",
        ])
        .arg(&dir)
        .args(["measure", "--dataset-path"])
        .arg(&input)
        .args(["--dataset-name", "hcrbo-smoke", "--count", "1"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = std::fs::read_to_string(dir.join("report.csv")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(report.contains("Hcrbo"));
    assert!(report.contains("hcrbo-smoke"));
}
