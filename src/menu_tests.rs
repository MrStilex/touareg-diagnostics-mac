use super::*;

fn identified_module(
    address: &str,
    part: &str,
    software: &str,
    asam: &str,
    version: &str,
) -> Value {
    json!({"address":address,"fields":[
        {"request":"22F187","text":part},
        {"request":"22F189","text":software},
        {"request":"22F19E","text":asam},
        {"request":"22F1A2","text":version}
    ]})
}

fn coding_report() -> Value {
    json!({"mode":"live","scan_error":"synthetic timeout","modules":[
        {"address":"09","fields":[
            {"request":"22F187","text":"4H0907063BC"},
            {"request":"22F189","text":"0100"},
            {"request":"220600","data_hex":"000000000000000000000000000000000000460000000000000000000000"}
        ]},
        {"address":"52","fields":[
            {"request":"22F187","text":"4H0959792F"},
            {"request":"22F189","text":"0166"},
            {"request":"220600","data_hex":"00000000DE00000000000000"}
        ]},
        {"address":"72","fields":[{"request":"220600","data_hex":"AA"}]}
    ]})
}

fn gateway_row() -> Value {
    json!({"address":"19","status":"dtc_read","fields":[
        {"request":"22F19E","text":"EV_GatewVW526UDS"},
        {"request":"222A26","data_hex":"E0"},
        {"request":"2204A3","data_hex":"F0"},
        {"request":"222A2A","data_hex":"0104185600000000"},
        {"request":"222A29","data_hex":"0101020200000000"},
        {"request":"222A28","data_hex":"00"}
    ]})
}

#[test]
fn resume_only_repeats_failed_exchange_and_skipped_modules() {
    let report = json!({"modules":[{"address":"19","status":"dtc_read"},{"address":"56","status":"no_reply"},{"address":"62","status":"partial"},{"address":"65","status":"exchange_error"},{"address":"72","status":"skipped_after_error"}]});
    assert_eq!(unfinished_addresses(&report), ["65", "72"]);
    assert_eq!(
        unfinished_addresses(
            &json!({"modules":[{"address":"01","status":"skipped_after_interrupt"}]})
        ),
        ["01"]
    );
}

#[test]
fn report_sessions_keep_previous_files_and_reject_invalid_vin() {
    let home = std::env::temp_dir().join(format!(
        "touareg-archive-test-{}-{}",
        std::process::id(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let vin = "WVGZZZ7PZAA000001";
    assert!(create_report_dir(&home, "../invalid").is_err());
    let first = create_report_dir(&home, vin).unwrap();
    std::fs::write(first.join("module-72-1.json.jsonl"), b"checkpoint").unwrap();
    let second = create_report_dir(&home, vin).unwrap();
    assert_ne!(first, second);
    assert!(first.parent().unwrap().ends_with(vin));
    assert_eq!(
        std::fs::read(first.join("module-72-1.json.jsonl")).unwrap(),
        b"checkpoint"
    );
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn parking_aid_requires_observed_identity_and_preserves_unknown_values() {
    let mut row = identified_module("10", "7P6919475B", "0021", "EV_VW526ParkiAssis2", "001011");
    let fields = row["fields"].as_array_mut().unwrap();
    for (request, raw) in [
        ("22254E", "01"),
        ("22254F", "02"),
        ("22254E", "06"),
        ("22254F", "0001"),
    ] {
        fields.push(json!({"request":request,"data_hex":raw}));
    }
    let menu = actions(&row);
    let values = &menu
        .iter()
        .find(|(name, _)| name.starts_with("Парктроник"))
        .unwrap()
        .1;
    assert_eq!(values[0]["value"], "Включена задняя передача");
    assert_eq!(values[1]["value"], "Скорость автомобиля");
    assert!(values[2]["value"].is_null());
    assert_eq!(values[2]["raw"], "06");
    assert!(values[3]["value"].is_null());
    assert_eq!(values[3]["raw"], "0001");
    for request in ["22F187", "22F189", "22F19E", "22F1A2"] {
        let mut other = row.clone();
        let field = other["fields"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|field| field["request"] == request)
            .unwrap();
        field["text"] = json!("other");
        assert!(
            !actions(&other)
                .iter()
                .any(|(name, _)| name.starts_with("Парктроник"))
        );
    }
}

#[test]
fn transmission_measurement_uses_catalog_scale_and_preserves_unknown_shape() {
    let read = |request, data| {
        transmission_measurement(&json!({"request":request,"data_hex":data})).unwrap()
    };
    assert_eq!(read("222104", "50")["value"], 40);
    assert_eq!(read("227073", "17")["value"], 690);
    assert!(read("222104", "0050")["value"].is_null());
}

#[test]
fn climate_adaptation_keeps_unexpected_payload_raw() {
    let field = |data| json!({"request":"222754","data_hex":data});
    assert_eq!(climate_adaptation(&field("0A")).unwrap()["minutes"], 10);
    assert!(climate_adaptation(&field("000A")).unwrap()["minutes"].is_null());
}

#[test]
fn pasm_requires_exact_identity_and_payload_size() {
    let mut row = json!({"address":"34","fields":[
        {"request":"22F187","text":"7P0907553K"},
        {"request":"22F19E","text":"EV_PASMConti"},
        {"request":"22F1A2","text":"001004"},
        {"request":"22F189","text":"1110"},
        {"request":"220005","data_hex":"7B3233000000000000"},
        {"request":"220000","data_hex":"000000FF0102FE00000000000000"},
        {"request":"220009","data_hex":"1234"}
    ]});
    let values = pasm_catalog_values(&row);
    assert_eq!(values.len(), 2);
    assert_eq!(values[0]["values"]["pressure_bar"].as_f64(), Some(12.3));
    assert_eq!(
        values[1]["values"]["offset_from_adapted_height_mm"],
        json!([-1, 1, 2, -2])
    );
    row["fields"][2]["text"] = json!("001005");
    assert!(pasm_catalog_values(&row).is_empty());
}

#[test]
fn synthetic_heater_groups_have_four_fields_and_preserve_unknowns() {
    let mut row = json!({"address":"18","fields":[
        {"request":"22F187","text":"7P0963272C"},
        {"request":"22F189","text":"0241"}
    ]});
    for group in 1..=8 {
        row["fields"].as_array_mut().unwrap().push(json!({
            "request":format!("21{group:02X}"),"data_hex":"1A005406640A4B0001FF0000"
        }));
    }
    let groups = heater_group_values(&row);
    assert_eq!(groups.len(), 8);
    assert!(
        groups
            .iter()
            .all(|group| group["fields"].as_array().unwrap().len() == 4)
    );
    assert_eq!(
        groups[1]["fields"][0]["generic_kwp"]["value"].as_f64(),
        Some(84.0)
    );
    assert!(groups[1]["fields"][3]["generic_kwp"].is_null());
}

#[test]
fn synthetic_epb_air_gaps_are_decoded() {
    let row = json!({"address":"53","fields":[
        {"request":"22F19E","text":"EV_ParkbA7"},
        {"request":"22F1A2","text":"000006"},
        {"request":"220005","data_hex":"03E807D0"},
        {"request":"220EEF","data_hex":"0BB80FA0"}
    ]});
    let gaps = epb_air_gaps(&row);
    assert_eq!(gaps.len(), 2);
    assert_eq!(
        (gaps[0]["left"].as_f64(), gaps[0]["right"].as_f64()),
        (Some(1.0), Some(2.0))
    );
    assert_eq!(
        (gaps[1]["left"].as_f64(), gaps[1]["right"].as_f64()),
        (Some(3.0), Some(4.0))
    );
}

#[test]
fn coding_history_names_only_verified_feature_bits() {
    let old = "000000000000000000000000000000000000470000000000000000000000";
    let new = "000000000000000000000000000000000000460000000000000000000000";
    assert_eq!(
        named_coding_changes("09", "4H0907063BC", "0100", old, new),
        ["Омыватели фар: вкл. → выкл."]
    );
    assert!(named_coding_changes("09", "4H0907063BC", "0101", old, new).is_empty());
    assert!(named_coding_changes("09", "4H0907063BC", "0100", old, &new[..48]).is_empty());
    assert_eq!(
        named_coding_changes(
            "52",
            "4H0959792F",
            "0166",
            "00000000D200000000000000",
            "00000000DE00000000000000"
        ),
        [
            "Наклон правого зеркала: выкл. → вкл.",
            "Память положения зеркала: выкл. → вкл."
        ]
    );
}

#[test]
fn coding_diff_uses_zero_based_indices_and_keeps_unknown_layouts_separate() {
    let original = "00000000DE00000000000000";
    assert_eq!(
        coding_byte_changes(original, "00000000D200000000000000"),
        ["Байт 4: DE → D2 (биты 2: 1 → 0, 3: 1 → 0)."]
    );
    assert!(coding_byte_changes(original, &original.to_lowercase()).is_empty());
    assert_eq!(
        coding_byte_changes("FF", "00FF"),
        ["Длина кодировки: 1 → 2 байт."]
    );
    assert!(coding_byte_changes("Я", "00")[0].contains("неверный формат"));
}

#[test]
fn old_cluster_snapshot_stays_readable_without_assuming_asam() {
    let mut r: CodingReading =
        serde_json::from_value(json!(["7P6920880P", "0239", "0001000000000000000000"])).unwrap();
    assert_eq!(r.sweep("17"), None);
    r.asam = Some("EV_KombiUDSRBVW526".into());
    r.asam_version = Some("001013".into());
    assert_eq!(r.sweep("17"), Some(true));
    r.coding.replace_range(2..4, "00");
    assert_eq!(r.sweep("17"), Some(false));
    r.asam_version = Some("001014".into());
    assert_eq!(r.sweep("17"), None);
}

#[test]
fn coding_history_keeps_only_identified_readings_from_the_scan() {
    let dir = std::env::temp_dir().join(format!(
        "vcds-coding-test-{}",
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let mut report: Value = coding_report();
    save_coding_scan(&dir, "WVGZZZ7PZAA000001", &report).unwrap();
    report["modules"]
        .as_array_mut()
        .unwrap()
        .retain(|m| m["address"] == "52");
    save_coding_scan(&dir, "WVGZZZ7PZAA000001", &report).unwrap();
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|p| p.unwrap().path())
        .collect();
    paths.sort();
    assert_eq!(paths.len(), 2);
    let load =
        |i: usize| serde_json::from_slice::<Value>(&std::fs::read(&paths[i]).unwrap()).unwrap();
    let old = load(0);
    let new = load(1);
    assert_eq!(old["vin"], "WVGZZZ7PZAA000001");
    assert!(load_coding_snapshot(&paths[0], "WVGZZZ7PZAA000002").is_err());
    assert_eq!(
        load_coding_snapshot(&paths[0], "WVGZZZ7PZAA000001")
            .unwrap()
            .len(),
        2
    );
    let old = &old["blocks"];
    let new = &new["blocks"];
    assert_eq!(old.as_object().unwrap().len(), 2);
    assert_eq!(new.as_object().unwrap().len(), 1);
    assert_eq!(old["52"], new["52"]);
    assert_eq!(
        new["52"],
        json!({"part":"4H0959792F","software":"0166","coding":"00000000DE00000000000000","asam":null,"asam_version":null})
    );
    let mut resumed: Value = coding_report();
    resumed["modules"]
        .as_array_mut()
        .unwrap()
        .retain(|r| r["address"] == "09");
    let coding = resumed["modules"][0]["fields"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["request"] == "220600")
        .unwrap();
    let mut changed = coding["data_hex"].as_str().unwrap().to_owned();
    let byte = u8::from_str_radix(&changed[36..38], 16).unwrap() ^ 1;
    changed.replace_range(36..38, &format!("{byte:02X}"));
    coding["data_hex"] = json!(changed);
    save_coding_scan(&dir, "WVGZZZ7PZAA000001", &resumed).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn usb_detection_waits_only_after_a_successful_empty_list() {
    for (samples, expected, waits) in [
        (vec![1], Some(1), 0),
        (vec![0, 1], Some(1), 1),
        (vec![0, 0], Some(0), 1),
        (vec![0, 2], Some(2), 1),
        (vec![-1], None, 0),
        (vec![0, -1], None, 1),
    ] {
        let mut samples = samples.into_iter();
        let mut slept = 0;
        let count = detect_hex_usb(
            || {
                let n = samples.next().unwrap();
                Ok((
                    n >= 0,
                    "[supported] 0403:fa24 device\n".repeat(n.max(0) as usize),
                    String::new(),
                ))
            },
            || slept += 1,
        );
        assert_eq!(count.ok(), expected);
        assert_eq!(slept, waits);
        assert!(samples.next().is_none());
    }
}

#[test]
fn version_probe_recovers_only_a_specific_rejection_once() {
    let rejection = "adapter rejected command: [ff, 20]";
    for (replies, expected) in [
        (vec![(false, rejection), (true, ""), (true, "")], true),
        (
            vec![(false, rejection), (true, ""), (false, rejection)],
            false,
        ),
        (vec![(false, rejection), (false, "busy")], false),
        (vec![(false, "HC response timed out")], false),
        (vec![(true, "")], true),
    ] {
        let count = replies.len();
        let mut replies = replies.into_iter();
        let mut commands = Vec::new();
        let result = probe_adapter_version(|args| {
            commands.push(args.join(" "));
            let (ok, err) = replies.next().unwrap();
            Ok((ok, String::new(), err.into()))
        })
        .unwrap();
        assert_eq!(result.0, expected);
        assert_eq!(
            commands.as_slice(),
            &[
                "adapter-version --device 0403:fa24",
                "query k-mode --device 0403:fa24",
                "adapter-version --device 0403:fa24"
            ][..count]
        );
    }
}

#[test]
fn session_vin_requires_agreement_between_obd_responders() {
    let vin = "WVGZZZ7PZAA000001";
    assert_eq!(session_vin(&format!("  VIN: {vin}")), Ok(vin));
    assert_eq!(session_vin(&format!("  VIN: {vin}\n  VIN: {vin}")), Ok(vin));
    assert!(session_vin(&format!("  VIN: {vin}\n  VIN: WVGZZZ7PZAA000002")).is_err());
    assert!(session_vin("  VIN unavailable").is_err());
    assert!(session_vin("  VIN: WVWZZZ1KZAA000001").is_err());
}

#[test]
fn backup_requires_matching_live_reread() {
    let mut report: Value = coding_report();
    let original = mirror_coding(&report).unwrap();
    assert!(checked_mirror_preview(&original, &report).is_err());
    report["scan_error"] = Value::Null;
    assert_eq!(
        checked_mirror_preview(&original, &report).unwrap(),
        original
    );
    assert!(checked_mirror_preview("00000000DA00000000000000", &report).is_err());
    report["scan_interrupted"] = json!(true);
    assert!(checked_mirror_preview(&original, &report).is_err());
}

#[test]
fn completed_mirror_backup_preserves_original_and_changes_only_tilt() {
    let root = std::env::temp_dir().join(format!(
        "vcds-mirror-{}",
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let vin = "WVGZZZ7PZAA000001";
    let raw = "00000000DA00000000000000";
    let enabled = "00000000DE00000000000000";
    assert!(save_mirror_preview(&root, vin, enabled).is_err());
    assert!(!root.exists());
    save_mirror_preview(&root, vin, raw).unwrap();
    let dir = root
        .join("Library/Application Support/Touareg Diagnostics/Backups")
        .join(vin);
    let entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].extension().unwrap(), "json");
    let copy: Value = serde_json::from_slice(&std::fs::read(&entries[0]).unwrap()).unwrap();
    assert_eq!(copy["original"], raw);
    assert_eq!(copy["proposed"], "00000000DE00000000000000");
    assert_eq!(copy["vin"], vin);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn hidden_functions_only_list_read_states() {
    let empty = hidden_function_lines(None, None, None, None);
    assert_eq!(empty.len(), 1);
    assert!(empty[0].contains("ни одна настройка"));
    assert_eq!(
        hidden_function_lines(Some(false), None, None, None),
        ["17 — тест стрелок: выкл."]
    );
    let mirror = hidden_function_lines(None, Some(0), None, None);
    assert_eq!(mirror.len(), 2);
    assert!(mirror[1].starts_with("1 —"));
    assert_eq!(hidden_function_lines(None, Some(4), None, None).len(), 1);
}

#[test]
fn home_lighting_requires_documented_bcm_revision() {
    let mut row = json!({"address":"09","fields":[
        {"request":"22F187","text":"4H0907063CC"},
        {"request":"22F189","text":"0130"},
        {"request":"220600","data_hex":"0000000000005D0000000000000000000000000000000000000000000000"}
    ]});
    let state = home_lighting(&row).unwrap();
    assert_eq!(state["Coming Home"], "выкл.");
    assert_eq!(state["Leaving Home"], "вкл.");
    assert_eq!(state["Регулировка в меню CAR"], "вкл.");
    row["fields"][1]["text"] = json!("0100");
    assert!(home_lighting(&row).is_none());
}

#[test]
fn washer_requires_a_matching_controller_and_complete_coding() {
    let report: Value = coding_report();
    let mut row = report["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["address"] == "09")
        .unwrap()
        .clone();
    assert_eq!(washer_byte(&row), Some(0x46));
    let code = row["fields"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["request"] == "220600")
        .unwrap();
    code["data_hex"] = json!("000000000000000000000000000000000000470000000000000000000000");
    assert_eq!(washer_byte(&row), Some(0x47));
    row["address"] = json!("46");
    assert_eq!(washer_byte(&row), None);
    assert_eq!(washer_byte(&json!({"address":"09","fields":[]})), None);
}

#[test]
fn mirror_coding_checks_block_and_decodes_separate_flags() {
    let mut report: Value = coding_report();
    let coding = mirror_coding(&report).unwrap();
    assert_eq!(coding, "00000000DE00000000000000");
    assert_eq!(mirror_byte(Some(&coding)), Some(0xDE));
    let rows = report["modules"].as_array_mut().unwrap();
    let row = rows.iter_mut().find(|row| row["address"] == "52").unwrap();
    let fields = row["fields"].as_array_mut().unwrap();
    fields
        .iter_mut()
        .find(|f| f["request"] == "22F189")
        .unwrap()["text"] = json!("0162");
    assert_eq!(mirror_coding(&report), None);
    let mut wrong_address = coding_report();
    let row = wrong_address["modules"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["address"] == "52")
        .unwrap();
    row["address"] = json!("42");
    assert_eq!(mirror_coding(&wrong_address), None);
    let snap = |coding: &str| Snapshot {
        time_utc: String::new(),
        blocks: Default::default(),
        needle_sweep: None,
        mirror_coding: Some(coding.into()),
        headlight_washers: None,
    };
    assert_eq!(
        snapshot_changes(
            &snap("00000000DE00000000000000"),
            &snap("00000000D600000000000000")
        ),
        ["52 — память положения зеркала: вкл. → выкл."]
    );
}

#[test]
fn washer_snapshot_compares_known_states_and_reads_legacy_files() {
    let old: Snapshot = serde_json::from_value(json!({"time_utc":"", "blocks":{}})).unwrap();
    let mut current: Snapshot =
        serde_json::from_value(serde_json::to_value(&old).unwrap()).unwrap();
    current.headlight_washers = Some(false);
    assert_eq!(
        snapshot_changes(&old, &current),
        ["09 — состояние омывателей фар теперь прочитано."]
    );
    assert_eq!(
        snapshot_changes(&current, &old),
        ["09 — состояние омывателей фар сейчас не прочитано."]
    );
    let mut enabled: Snapshot =
        serde_json::from_value(serde_json::to_value(&current).unwrap()).unwrap();
    enabled.headlight_washers = Some(true);
    assert_eq!(
        snapshot_changes(&current, &enabled),
        ["09 — омыватели фар: выкл. → вкл."]
    );
    assert!(snapshot_changes(&enabled, &enabled).is_empty());
}

#[test]
fn snapshot_diff_separates_presence_and_function_read_failures() {
    let snapshot = |present, needle_sweep| Snapshot {
        time_utc: String::new(),
        blocks: [(
            "17".into(),
            BlockState {
                configured: true,
                present,
                protocol_code: 1,
            },
        )]
        .into(),
        needle_sweep,
        mirror_coding: None,
        headlight_washers: None,
    };
    let old = snapshot(true, Some(true));
    assert_eq!(
        snapshot_changes(&old, &snapshot(false, None)),
        [
            "17 — шлюз перестал видеть блок.",
            "17 — состояние теста стрелок сейчас не прочитано."
        ]
    );
    assert_eq!(
        snapshot_changes(&old, &snapshot(true, Some(false))),
        ["17 — тест стрелок: включён → выключен."]
    );
    assert!(snapshot_changes(&old, &old).is_empty());
}

#[test]
fn needle_sweep_requires_matching_identity_and_live_coding() {
    let response = concat!(
        "F187 Raw DID: [37, 50, 36, 39, 32, 30, 38, 38, 30, 50, 20]\n",
        "F189 Raw DID: [30, 32, 33, 39]\n",
        "F19E Raw DID: [45, 56, 5f, 4b, 6f, 6d, 62, 69, 55, 44, 53, 52, 42, 56, 57, 35, 32, 36, 00]\n",
        "F1A2 Raw DID: [30, 30, 31, 30, 31, 33]\n",
        "0600 Raw DID: [00, 01, 00, 00, 00, 00, 00, 00, 00, 00, 02]\n",
    );
    assert_eq!(needle_sweep(response, true), Some(true));
    assert_eq!(
        needle_sweep(&response.replace("[00, 01,", "[00, 00,"), true),
        Some(false)
    );
    assert_eq!(
        needle_sweep(&response.replace("31, 33]", "31, 34]"), true),
        None
    );
    assert_eq!(
        needle_sweep(&response.replace("00, 02]", "02]"), true),
        None
    );
    assert_eq!(needle_sweep(response, false), None);
}

#[test]
fn g85_field_from_group_033() {
    assert_eq!(g85_raw_field("000000000000510102000000"), Some("510102"));
    assert!(g85_raw_field("510102").is_none());
    assert!(g85_raw_field("00000000000051010200000G").is_none());
}

#[test]
fn airbag_counter_widths_and_identity() {
    let mut row = identified_module("15", "7P0959655C", "0025", "EV_AirbaVW10BPAVW526", "001001");
    row["fields"].as_array_mut().unwrap().extend([
        json!({"request":"2203DE","data_hex":"0102"}),
        json!({"request":"222353","data_hex":"00"}),
        json!({"request":"222354","data_hex":"0001"}),
    ]);
    let entries = actions(&row);
    let counters = &entries
        .iter()
        .find(|(name, _)| name.starts_with("Счётчики"))
        .unwrap()
        .1;
    assert_eq!(counters.as_array().unwrap().len(), 2);
    assert_eq!(counters[0]["значение"], 258);
    assert_eq!(counters[1]["значение"], 0);
    row["fields"][0]["text"] = json!("other");
    assert!(
        !actions(&row)
            .iter()
            .any(|(name, _)| name.starts_with("Счётчики"))
    );
}

#[test]
fn cluster_mileage_requires_exact_identity_and_three_bytes() {
    let mut row = identified_module("17", "7P6920880P", "0239", "EV_KombiUDSRBVW526", "001013");
    row["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"request":"222203","data_hex":"010203"}));
    let mileage = |r: &Value| {
        actions(r)
            .into_iter()
            .find(|(k, _)| *k == "Пробег на приборной панели")
            .map(|(_, v)| v["пробег, км"].clone())
    };
    assert_eq!(mileage(&row), Some(json!(0x010203)));
    row["fields"].as_array_mut().unwrap().last_mut().unwrap()["data_hex"] = json!("0100");
    assert!(mileage(&row).is_none());
    row["fields"].as_array_mut().unwrap().last_mut().unwrap()["data_hex"] = json!("010203");
    row["fields"][0]["text"] = json!("other");
    assert!(mileage(&row).is_none());
}

#[test]
fn afs_signed_angle_and_independent_motor_positions() {
    for (request, raw, want) in [
        ("220307", "FF85", -12.3),
        ("22030D", "7D", 50.0),
        ("22030E", "FA", 100.0),
    ] {
        assert_eq!(
            afs_measurement(&json!({"request":request,"data_hex":raw})).unwrap()["value"],
            want
        );
    }
    assert!(afs_measurement(&json!({"request":"220307","data_hex":"FF"})).is_none());
}

#[test]
fn tpms_sensor_layout_and_identity() {
    let mut row = identified_module("65", "7P6907273F", "0008", "EV_RDKBERU25", "003006");
    let fields = row["fields"].as_array_mut().unwrap();
    fields.push(json!({"request":"220307","data_hex":"123456780000182DFF"}));
    let menu = actions(&row);
    let value = &menu
        .iter()
        .find(|(name, _)| name.starts_with("TPMS"))
        .unwrap()
        .1[0];
    for (request, wheel) in [
        ("220307", "Переднее левое"),
        ("220308", "Переднее правое"),
        ("220309", "Заднее левое"),
        ("22030A", "Заднее правое"),
    ] {
        let field = json!({"request":request,"data_hex":"123456780000182DFF"});
        assert_eq!(
            tpms_sensor(&field).unwrap()["колесо по данным блока"],
            wheel
        );
    }
    assert_eq!(value["ID датчика"], "12345678");
    assert_eq!(value["последнее относительное давление, бар"], 2.4);
    assert_eq!(value["последняя температура, °C"], 5);
    assert!(value["заданное давление, бар"].is_null());
    let archived = json!({"request":"220308","data_hex":"1234567800001B27170000000000000000"});
    let decoded = tpms_sensor(&archived).unwrap();
    assert_eq!(decoded["последнее относительное давление, бар"], 2.7);
    assert_eq!(decoded["последняя температура, °C"], -1);
    assert_eq!(decoded["raw"], archived["data_hex"]);
    row["fields"][0]["text"] = json!("other");
    assert!(
        !actions(&row)
            .iter()
            .any(|(name, _)| name.starts_with("TPMS"))
    );
    assert!(tpms_sensor(&json!({"data_hex":"1234"})).is_none());
}

#[test]
fn checkpoint_recovers_inventory_from_completed_gateway_row() {
    let mut interrupted = serde_json::to_vec(&gateway_row()).unwrap();
    interrupted.push(b'\n');
    interrupted.extend_from_slice(br#"{"address":"01"#);
    let recovered = read_checkpoint(&interrupted).unwrap();
    assert_eq!(recovered["gateway_inventory_decoded"], true);
    assert_eq!(recovered["gateway_inventory"][3]["address"], "56");
    assert_eq!(recovered["gateway_inventory"][3]["present"], false);
    assert_eq!(recovered["incomplete_last_row"], true);
    assert_eq!(recovered["modules"].as_array().unwrap().len(), 1);
    let missing = read_checkpoint(br#"{"address":"19","status":"partial"}"#).unwrap();
    assert_eq!(missing["gateway_inventory_decoded"], false);
}

#[test]
fn archived_gateway_exposes_inventory_and_available_raw_tables() {
    let row = gateway_row();
    let mut report = read_checkpoint(&serde_json::to_vec(&row).unwrap()).unwrap();
    let entries = gateway_actions(&report, &row);
    let inventory = entries[0].1.as_array().unwrap();
    assert_eq!(inventory.len(), 4);
    assert!(
        inventory
            .iter()
            .any(|r| r["адрес"] == "56" && r["настроен"] == true && r["виден шлюзу"] == false)
    );
    assert_eq!(entries[1].1.as_array().unwrap().len(), 5);
    assert!(gateway_actions(&report, &json!({"address":"18"})).is_empty());
    report["gateway_inventory_decoded"] = json!(false);
    assert_eq!(
        gateway_actions(&report, &row)[0].0,
        "Исходные таблицы шлюза"
    );
}

#[test]
fn interrupted_door_read_can_show_only_the_requested_module() {
    let mut report: Value = coding_report();
    assert!(partial_module(&report, "72").is_none());
    let door = report["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["address"] == "72")
        .unwrap()
        .clone();
    report["modules"] = json!([door]);
    let row = partial_module(&report, "72").unwrap();
    assert!(actions(row).iter().any(|(title, _)| *title == "Кодировка"));
    assert!(partial_module(&report, "62").is_none());
    report["modules"][0]["fields"] = json!([]);
    report["modules"][0]["dtc"] = Value::Null;
    assert!(partial_module(&report, "72").is_none());
}

#[test]
fn synthetic_touareg_inventory_and_module_actions() {
    let mut report = read_checkpoint(&serde_json::to_vec(&gateway_row()).unwrap()).unwrap();
    report["modules"] = json!([
        {"address":"18","route":{"protocol":"kwp2000-tp20"},"dtc":{"records":[]}},
        {"address":"01","environment":[{"raw_response_hex":"590400000001"}]}
    ]);
    let slots = report["gateway_inventory"].as_array().unwrap();
    let modules = report["modules"].as_array().unwrap();
    let slot = |address| slots.iter().find(|row| row["address"] == address).unwrap();
    let module = |address| {
        modules
            .iter()
            .find(|row| row["address"] == address)
            .unwrap()
    };
    assert_eq!(slot("56")["present"], false);
    assert!(configured_without_presence(slots).contains(&"56"));
    assert!(!configured_without_presence(slots).contains(&"04"));
    assert!(
        configured_without_presence(&[
            json!({"address":"19", "configured":false, "present":false}),
            json!({"address":"56", "configured":true}),
        ])
        .is_empty()
    );
    assert!(
        slots
            .iter()
            .any(|row| row["address"] == "04" && row["present"] == true)
    );
    assert!(compatible(slot("18"), module("18")));
    assert_eq!(
        actions(module("18"))
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>(),
        ["Память ошибок"]
    );
    assert!(
        actions(module("01"))
            .iter()
            .any(|(name, _)| *name == "Данные на момент ошибки")
    );
}

#[test]
fn menu_uses_only_returned_data() {
    let module = json!({
        "fields":[{"request":"222A26"}],
        "dtc":{"records":[]},
        "environment":[{"error":"NRC12"}]
    });
    assert_eq!(
        actions(&module)
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>(),
        ["Память ошибок"]
    );
    assert!(is_touareg("WVGZZZ7PZAA000001"));
    assert!(!is_touareg("WVWZZZ1KZAA000001"));
    assert!(!compatible(
        &json!({"protocol_code":0}),
        &json!({"route":{"protocol":"uds-isotp"}})
    ));
}
