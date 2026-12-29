use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_vcds-cli"))
        .args(args)
        .output()
        .unwrap()
}
#[test]
fn demo_identification_and_dtc_are_explicitly_synthetic() {
    let output = run(&["ecu-info", "--demo", "--session", "3", "--trace"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("SIMULATED ECU")
            && text.contains("SIMULATEDVIN00001")
            && text.contains("DEMO-SW-0001")
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("CAN TX 000007E0: [30, 08, 00"));
    let output = run(&["read-dtc", "--demo"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("123456") && text.contains("ABCDEF") && text.contains("confirmedDTC"));
}
#[test]
fn bad_or_missing_hardware_parameters_fail_before_usb_access() {
    for args in [
        vec!["ecu-info", "--tx-id", "7e0"],
        vec!["read-dtc", "--demo", "--status-mask", "00"],
        vec!["ecu-info", "--demo", "--device", "0403:fa24"],
        vec!["ecu-info", "--demo", "--tx-id", "800"],
        vec!["ecu-info", "--demo", "--session", "2"],
    ] {
        let output = run(&args);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Selected USB adapter"));
    }
}
#[test]
fn unsupported_did_is_not_printed_as_a_successful_value() {
    let output = run(&["ecu-info", "--demo", "--did", "abcd,f189"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("not available (NRC31)"));
    let output = run(&["ecu-info", "--demo", "--did", "abcd"]);
    assert!(!output.status.success());
}

#[test]
fn count_only_demo_reports_format_and_filtered_count() {
    let output = run(&["read-dtc", "--demo", "--count-only", "--status-mask", "04"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("SIMULATED ECU"));
    assert!(text.contains("format identifier (raw): 0x01"));
    assert!(text.contains("1 DTC record(s) matching mask 0x04"));
}

#[test]
fn dtc_detail_demo_reads_multiframe_records_and_rejects_bad_arguments() {
    for kind in ["snapshot", "extended"] {
        let output = run(&[
            "dtc-detail",
            "--demo",
            "--dtc",
            "123456",
            "--kind",
            kind,
            "--trace",
        ]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("SIMULATED ECU") && text.contains("DTC 123456 status=09"));
        assert!(text.contains("Raw record stream"));
        assert!(String::from_utf8_lossy(&output.stderr).contains("CAN TX 000007E0: [30, 08, 00"));
    }
    for args in [
        vec!["dtc-detail", "--dtc", "1000000", "--kind", "snapshot"],
        vec![
            "dtc-detail",
            "--demo",
            "--dtc",
            "123456",
            "--kind",
            "extended",
            "--record",
            "00",
        ],
        vec![
            "dtc-detail",
            "--dtc",
            "123456",
            "--kind",
            "snapshot",
            "--rx-id",
            "77a",
        ],
    ] {
        let output = run(&args);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Selected USB adapter"));
    }
}

#[test]
fn gateway_demo_preserves_unknown_layout_and_reports_unavailable_table() {
    let output = run(&["gateway-list", "--demo"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("SIMULATED_GATEWAY"));
    assert!(text.contains("byte[1]: configured-only mask=08"));
    assert!(text.contains("2A2D Bus identification: not available (NRC31)"));
    assert!(text.contains("positions are not module addresses"));
    let output = run(&["gateway-list", "--rx-id", "77a"]);
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Selected USB adapter"));
}

#[test]
fn label_connect_matches_the_queried_part_without_loading_target() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/demo-labels.lbl"
    );
    let output = run(&["label-connect", "--demo", "--file", file, "--trace"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("DEMO-PART-NUMBER -> demo-unavailable.clb"));
    assert!(text.contains("Target file was not loaded"));
    let trace = String::from_utf8_lossy(&output.stderr);
    assert!(trace.contains("[03, 22, f1, 87"));
    assert!(!trace.contains("[03, 2e"));
}

#[test]
fn named_ecu_routes_reach_the_requested_can_pair() {
    for (name, tx, rx) in [
        ("engine", "7E0", "7E8"),
        ("gateway", "710", "77A"),
        ("transmission", "7E1", "7E9"),
        ("abs", "713", "77D"),
        ("instruments", "714", "77E"),
        ("climate", "746", "7B0"),
        ("parking-brake", "752", "7BC"),
        ("airbag", "715", "77F"),
    ] {
        let output = run(&["ecu-info", "--demo", "--ecu", name, "--trace"]);
        assert!(output.status.success(), "{name}: {:?}", output.stderr);
        assert!(String::from_utf8_lossy(&output.stdout).contains(&format!("TX={tx} RX={rx}")));
        let trace = String::from_utf8_lossy(&output.stderr);
        assert!(trace.contains(&format!("CAN TX 00000{tx}:")));
        assert!(trace.contains(&format!("CAN RX 00000{rx}:")));
    }
    let output = run(&["gateway-list", "--demo", "--trace"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("TX=710 RX=77A"));
    let output = run(&["read-dtc", "--demo", "--tx-id", "701", "--rx-id", "702"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("TX=701 RX=702 (manual)"));
}

#[test]
fn contradictory_routes_are_rejected_before_hardware() {
    for args in [
        vec!["--ecu", "abs", "--tx-id", "713", "--rx-id", "77d"],
        vec!["--ecu", "abs", "--extended-id"],
        vec!["--rx-id", "77d"],
        vec!["--tx-id", "713"],
        vec!["--extended-id"],
        vec!["--ecu", "nonexistent"],
    ] {
        let mut command = vec!["read-dtc"];
        command.extend(args);
        let output = run(&command);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Selected USB adapter"));
    }
}

#[test]
fn obd_vehicle_info_discovers_routes_then_reads_vin_without_manual_ids() {
    for (format, functional, physical) in [
        ("auto", "000007DF", "000007E0"),
        ("extended", "18DB33F1", "18DA10F1"),
    ] {
        let output = run(&[
            "vehicle-info",
            "--demo",
            "--discovery-ms",
            "20",
            "--can-format",
            format,
            "--trace",
        ]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("SIMULATED OBD"));
        assert!(text.contains("2 OBD responder(s)"));
        assert_eq!(text.matches("VIN: WVWZZZ1JZYW000001").count(), 2);
        let trace = String::from_utf8_lossy(&output.stderr);
        assert!(trace.contains(&format!("CAN TX {functional}: [02, 01, 00")));
        assert!(trace.contains(&format!("CAN TX {physical}: [02, 09, 02")));
        assert!(trace.contains(&format!("CAN TX {physical}: [30, 08, 00")));
        assert!(!trace.contains("[03, 22")); // OBD discovery is not evidence of UDS support.
    }
}

#[test]
fn obd_options_reject_manual_addresses_invalid_timeouts_and_demo_device() {
    for args in [
        vec!["--tx-id", "7e0"],
        vec!["--ecu", "engine"],
        vec!["--discovery-ms", "0"],
        vec!["--can-format", "kline"],
        vec!["--demo", "--device", "0403:fa24"],
    ] {
        let mut command = vec!["vehicle-info"];
        command.extend(args);
        let output = run(&command);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Selected USB adapter"));
    }
}

#[test]
fn diagnose_uses_obd_mapping_without_protocol_or_address_options() {
    let output = run(&["diagnose", "--demo", "--discovery-ms", "20"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("Связь установлена"));
    assert!(text.contains("Блок 1: DEMO-PART-NUMBER"));
    assert!(text.contains("Блок 2: DEMO-PART-NUMBER"));
    assert!(!text.contains("TX=") && !text.contains("RX=") && !text.contains("UDS"));
}
