use std::process::Command;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_vcds-cli"))
}

#[test]
fn rejects_live_and_external_transport_before_creating_a_report() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["auto-scan", "--live", "--report", "scan.json"][..],
        &["--test-adapter", "127.0.0.1:5555", "diagnose"],
        &["adapter-version"],
        &["read-dtc", "--ecu", "engine"],
        &["clear-dtc", "--ecu", "gateway"],
    ] {
        let output = cli().current_dir(dir.path()).args(args).output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("офлайн"));
    }
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn demo_report_cannot_be_confused_with_a_verified_vehicle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("demo.json");
    let output = cli()
        .args(["auto-scan", "--demo", "--report"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success());
    let bytes = std::fs::read(path).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(report["mode"], "simulation");
    assert_eq!(report["vehicle_identity_verified"], false);
    assert!(report["vehicle_vin"].is_null());
    assert_eq!(report["modules"].as_array().unwrap().len(), 23);
}
