use std::{fs::OpenOptions, io::Write, path::Path};

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use vcds_cli::{isotp::CanLink, simulator::DemoEcu};

use crate::{cli::EcuTarget, usb::UsbSelector};

#[derive(Clone, Copy)]
enum Route {
    Existing(EcuTarget),
    Uds(u32, u32),
    Tp20(u8),
}

impl Route {
    fn uds_ids(self) -> Option<(u32, u32)> {
        match self {
            Self::Existing(target) => Some(target.route()),
            Self::Uds(tx, rx) => Some((tx, rx)),
            Self::Tp20(_) => None,
        }
    }

    fn report(self) -> Value {
        let project = "Volkswagen VW526 runtime project 1905.2.154";
        match self {
            Self::Tp20(dest) => json!({
                "protocol": "kwp2000-tp20", "destination": format!("{dest:02X}"),
                "setup_tx": "200", "setup_rx": format!("{:03X}", 0x200 + u32::from(dest)),
                "source": project,
            }),
            other => {
                let (tx, rx) = other.uds_ids().expect("UDS route");
                let source = if matches!(other, Self::Existing(_)) {
                    "VAG UDS route, hardware compatibility depends on controller"
                } else {
                    project
                };
                json!({"protocol": "uds-isotp", "tx": format!("{tx:03X}"),
                       "rx": format!("{rx:03X}"), "source": source})
            }
        }
    }
}

struct Module {
    address: &'static str,
    name: &'static str,
    route: Route,
    note: &'static str,
}

const fn module(address: &'static str, name: &'static str, route: Route) -> Module {
    Module {
        address,
        name,
        route,
        note: "",
    }
}

// Address list from the 7P-VW52 (7P6) scan of 12 November 2026.
const PROFILE: &[Module] = &[
    module(
        "19",
        "Диагностический шлюз",
        Route::Existing(EcuTarget::Gateway),
    ),
    module("01", "Двигатель", Route::Existing(EcuTarget::Engine)),
    module(
        "02",
        "Коробка передач",
        Route::Existing(EcuTarget::Transmission),
    ),
    module("03", "Тормозная система", Route::Existing(EcuTarget::Abs)),
    module("05", "Доступ и запуск", Route::Tp20(0x31)),
    module("08", "Климат", Route::Existing(EcuTarget::Climate)),
    Module {
        note: "TP2.0, адрес назначения 0x20",
        ..module("09", "Бортовая сеть", Route::Tp20(0x20))
    },
    module("10", "Парковочный ассистент", Route::Uds(0x70a, 0x774)),
    module(
        "15",
        "Подушки безопасности",
        Route::Existing(EcuTarget::Airbag),
    ),
    module("16", "Рулевая колонка", Route::Tp20(0x2a)),
    module(
        "17",
        "Комбинация приборов",
        Route::Existing(EcuTarget::Instruments),
    ),
    module("18", "Автономный отопитель", Route::Tp20(0x2f)),
    module(
        "34",
        "Регулировка дорожного просвета",
        Route::Uds(0x755, 0x7bf),
    ),
    module("36", "Сиденье водителя", Route::Tp20(0x26)),
    module("42", "Дверь водителя", Route::Tp20(0x22)),
    module("46", "Система комфорта", Route::Tp20(0x21)),
    module("52", "Дверь переднего пассажира", Route::Tp20(0x23)),
    module(
        "53",
        "Стояночный тормоз",
        Route::Existing(EcuTarget::ParkingBrake),
    ),
    module("55", "Корректор фар", Route::Uds(0x754, 0x7be)),
    Module {
        note: "При замене штатной магнитолы блок может не ответить",
        ..module("56", "Штатная магнитола", Route::Tp20(0x52))
    },
    module("62", "Левая задняя дверь", Route::Tp20(0x24)),
    module("65", "Давление в шинах", Route::Uds(0x70b, 0x775)),
    module("72", "Правая задняя дверь", Route::Tp20(0x25)),
];

pub(crate) fn is_touareg(vin: &str) -> bool {
    vin.len() == 17
        && vin.as_bytes().get(6..8) == Some(b"7P")
        && vin
            .bytes()
            .all(|b| b.is_ascii_digit() || (b.is_ascii_uppercase() && !b"IOQ".contains(&b)))
}

pub(crate) const PLATFORM_PROFILE: &str = "Touareg 7P-VW52 (7P6)";

pub(crate) fn is_verified_crca(row: &Value) -> bool {
    row["address"] == "01"
        && row["fields"].as_array().is_some_and(|fields| {
            [
                ("22F187", "7P0907401G"),
                ("22F189", "0002"),
                ("22F19E", "EV_ECM30TDI0117P0907401G"),
                ("22F1A2", "001004"),
            ]
            .iter()
            .all(|(did, text)| {
                fields
                    .iter()
                    .any(|f| f["request"] == *did && f["text"] == *text)
            })
        })
}

pub(crate) fn covered_profile(rows: &[Value]) -> bool {
    rows.len() == PROFILE.len()
        && PROFILE.iter().all(|module| {
            rows.iter().any(|row| {
                row["address"] == module.address
                    && matches!(
                        row["status"].as_str(),
                        Some("dtc_read" | "partial" | "no_reply")
                    )
            })
        })
}

pub fn run(
    report_path: &Path,
    demo: bool,
    live: bool,
    selector: Option<&UsbSelector>,
    selection: &[String],
    details: bool,
    trace: bool,
) -> Result<()> {
    for address in selection {
        anyhow::ensure!(
            PROFILE
                .iter()
                .any(|m| m.address.eq_ignore_ascii_case(address)),
            "unknown Touareg profile address: {address}"
        );
    }
    let modules: Vec<_> = PROFILE
        .iter()
        .filter(|module| {
            selection.is_empty()
                || selection
                    .iter()
                    .any(|a| module.address.eq_ignore_ascii_case(a))
        })
        .collect();
    let stop = Arc::new(AtomicBool::new(false));
    if live {
        let signal = Arc::clone(&stop);
        ctrlc::set_handler(move || signal.store(true, Ordering::Relaxed))
            .context("install Auto-Scan interrupt handler")?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(report_path)
        .with_context(|| format!("create report {}", report_path.display()))?;
    let started = OffsetDateTime::now_utc().format(&Rfc3339)?;
    let mut rows: Vec<_> = modules
        .iter()
        .map(|module| {
            json!({"address": module.address, "name": module.name, "note": module.note,
               "route": module.route.report(), "status": "not_attempted"})
        })
        .collect();
    let result = if live {
        let checkpoint_path = report_path.with_added_extension("jsonl");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&checkpoint_path)
            .with_context(|| format!("create checkpoint {}", checkpoint_path.display()))
            .and_then(|mut checkpoint| {
                hardware(
                    &modules,
                    &mut rows,
                    selector,
                    &mut checkpoint,
                    &stop,
                    details,
                    trace,
                )
            })
    } else if demo {
        demo_scan(&modules, &mut rows, details)
    } else {
        Ok(())
    };
    let interrupted = result.is_ok()
        && stop.load(Ordering::Relaxed)
        && rows.iter().any(|row| row["status"] == "not_attempted");
    if result.is_err() || interrupted {
        for row in &mut rows {
            if row["status"] == "not_attempted" {
                row["status"] = json!(if interrupted {
                    "skipped_after_interrupt"
                } else {
                    "skipped_after_error"
                });
            }
        }
    }
    if live {
        for row in &mut rows {
            annotate_uds_faults(row);
        }
    }
    let mut counts = std::collections::BTreeMap::new();
    for row in &rows {
        if let Some(status) = row["status"].as_str() {
            *counts.entry(status).or_insert(0_u32) += 1;
        }
    }
    let engine_vin = rows
        .iter()
        .find(|row| row["address"] == "01")
        .and_then(|row| row["fields"].as_array())
        .and_then(|fields| fields.iter().find(|field| field["request"] == "22F190"))
        .and_then(|field| field["text"].as_str())
        .filter(|vin| live && is_touareg(vin));
    let inventory = gateway_inventory(&rows);
    let report = json!({
        "schema_version": 2,
        "started_utc": started,
        "profile": PLATFORM_PROFILE,
        "engine_profile": (live && rows.iter().any(is_verified_crca)).then_some("CRCA"),
        "profile_source": "Touareg 7P research profile (vdApp 25.7 / VW526)",
        "mode": if live {"live"} else if demo {"simulation"} else {"plan"},
        "gateway_inventory_decoded": inventory.is_some(),
        "gateway_inventory": inventory,
        "checkpoint_file": live.then(|| report_path.with_added_extension("jsonl")),
        "vehicle_identity_verified": engine_vin.is_some(),
        "vehicle_vin": engine_vin,
        "vehicle_vin_source": engine_vin.map(|_| "01/22F190"),
        "scan_complete_for_profile": live && result.is_ok() && !interrupted && covered_profile(&rows),
        "scan_interrupted": interrupted,
        "scan_error": result.as_ref().err().map(|error| format!("{error:#}")),
        "counts": counts,
        "modules": rows,
    });
    serde_json::to_writer_pretty(&mut file, &report)?;
    writeln!(file)?;
    file.sync_all()?;
    println!("{}", report_path.display());
    if interrupted {
        anyhow::bail!(
            "Опрос остановлен по Ctrl+C. Отчёт сохранён в {}",
            report_path.display()
        );
    }
    result
}

pub(crate) fn annotate_uds_faults(row: &mut Value) {
    // Rebuild derived labels against this report's identity and the current catalog.
    if let Some(records) = row
        .get_mut("dtc")
        .and_then(|d| d.get_mut("records"))
        .and_then(Value::as_array_mut)
    {
        for record in records.iter_mut().filter_map(Value::as_object_mut) {
            record.remove("component_protection");
            if record.get("label").is_some_and(|label| {
                matches!(
                    label["source"].as_str(),
                    Some("ODIS VW526 1905.2.154" | "Touareg 7P subset")
                )
            }) {
                record.remove("label");
            }
        }
    }
    if row["route"]["protocol"] != "uds-isotp" {
        return;
    }
    let Some(fields) = row["fields"].as_array() else {
        return;
    };
    let get = |request| {
        fields
            .iter()
            .find(|f| f["request"] == request)
            .and_then(|f| f["text"].as_str())
    };
    let Some(asam) = get("22F19E") else { return };
    let live_version = get("22F1A2").unwrap_or_default();
    let source_version = match asam {
        "EV_AirCondiFront" => "004001",
        "EV_ECM30TDI0117P0907401G" => "001008",
        "EV_GatewVW526UDS" => "001009",
        "EV_ParkbA7" => "001012",
        "EV_RDKBERU25" => "003007",
        _ => return,
    };
    let exact = live_version == source_version;
    let key = format!("{asam}_{}", &source_version[..3]);
    let mut labels = std::collections::BTreeMap::new();
    for line in include_str!("../data/faults.tsv").lines() {
        let mut columns = line.splitn(4, '\t');
        if let (Some(variant), Some(raw), Some(code), Some(text)) = (
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
        ) && variant == key
        {
            labels
                .entry(raw)
                .and_modify(|previous| {
                    if *previous != Some((code, text)) {
                        *previous = None;
                    }
                })
                .or_insert(Some((code, text)));
        }
    }
    let available = row["dtc"]["status_availability"]
        .as_u64()
        .and_then(|n| u8::try_from(n).ok());
    if let Some(entries) = row
        .get_mut("dtc")
        .and_then(|d| d.get_mut("records"))
        .and_then(Value::as_array_mut)
    {
        for dtc in entries {
            if let Some(Some((code, text))) = dtc["code"].as_str().and_then(|raw| labels.get(raw)) {
                dtc["label"] = json!({"code":code,"text":text,"source":"Touareg 7P subset",
                    "asam_version":source_version,"exact_version_match":exact});
                if exact {
                    let meaning = match *code {
                        "U110100" => Some("Защита компонентов активна (значение кода)"),
                        "U110000" => {
                            Some("Отсутствует базовая настройка защиты компонентов (значение кода)")
                        }
                        _ => None,
                    };
                    if let Some(meaning) = meaning {
                        let status = dtc["status"]
                            .as_str()
                            .and_then(|s| u8::from_str_radix(s, 16).ok());
                        let bit = |mask: u8| {
                            available
                                .filter(|a| a & mask != 0)
                                .and(status)
                                .map(|s| s & mask != 0)
                        };
                        dtc["component_protection"] = json!({
                            "description": meaning,
                            "test_failed_at_read": bit(1),
                            "test_not_completed_since_clear": bit(0x10),
                            "replacement_procedure": "Штатная привязка заменённого блока через ODIS Service онлайн с правами FAZIT/GeKo"
                        });
                    }
                }
            }
        }
    }
}

pub(crate) fn gateway_inventory(rows: &[Value]) -> Option<Vec<vcds_cli::gateway::InstalledModule>> {
    let gateway = rows.iter().find(|row| row["address"] == "19")?;
    let fields = gateway["fields"].as_array()?;
    if !fields
        .iter()
        .any(|field| field["request"] == "22F19E" && field["text"] == "EV_GatewVW526UDS")
    {
        return None;
    }
    let table = |request: &str| -> Option<Vec<u8>> {
        let hex = fields.iter().find(|field| field["request"] == request)?["data_hex"].as_str()?;
        let chunks = hex.as_bytes().chunks_exact(2);
        if !chunks.remainder().is_empty() {
            return None;
        }
        chunks
            .map(|chunk| u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok())
            .collect()
    };
    vcds_cli::gateway::decode_vw526(
        &table("222A26")?,
        &table("2204A3")?,
        &table("222A2A")?,
        table("222A29").as_deref(),
    )
    .ok()
}

fn timed_probe(row: &mut Value, probe: impl FnOnce(&mut Value) -> Result<()>) -> Result<()> {
    row["probe_started_utc"] = json!(OffsetDateTime::now_utc().format(&Rfc3339)?);
    let result = probe(row);
    row["probe_finished_utc"] = json!(OffsetDateTime::now_utc().format(&Rfc3339)?);
    result
}

fn demo_scan(modules: &[&Module], rows: &mut [Value], details: bool) -> Result<()> {
    for (module, row) in modules.iter().zip(rows) {
        timed_probe(row, |row| {
            if let Some((tx, rx)) = module.route.uds_ids() {
                probe_uds(
                    DemoEcu::new(tx, rx, false),
                    (tx, rx),
                    module.address,
                    row,
                    details,
                )?;
            } else if let Route::Tp20(dest) = module.route {
                probe_tp20_details(DemoTp20::new(dest), dest, module.address, row, details)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn until_interrupt<I: Iterator>(items: I, stop: &AtomicBool) -> impl Iterator<Item = I::Item> {
    items.take_while(|_| !stop.load(Ordering::Relaxed))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hardware(
    modules: &[&Module],
    rows: &mut [Value],
    selector: Option<&UsbSelector>,
    checkpoint: &mut std::fs::File,
    stop: &AtomicBool,
    details: bool,
    trace: bool,
) -> Result<()> {
    use crate::{diagnostics, usb};

    let devices = usb::list_devices()?;
    let device = usb::select_device(&devices, selector.cloned())?.open()?;
    diagnostics::with_can(&device, trace, 0, |adapter| {
        for (module, row) in until_interrupt(modules.iter().zip(rows.iter_mut()), stop) {
            let result = timed_probe(row, |row| match module.route {
                Route::Tp20(dest) => {
                    probe_tp20_details(&mut *adapter, dest, module.address, row, details)
                }
                route => probe_uds(
                    &mut *adapter,
                    route.uds_ids().expect("UDS route"),
                    module.address,
                    row,
                    details,
                ),
            });
            let saved = (|| -> Result<()> {
                serde_json::to_writer(&mut *checkpoint, row)?;
                writeln!(checkpoint)?;
                checkpoint.sync_data()?;
                Ok(())
            })();
            match (result, saved) {
                (Err(exchange), Err(save)) => {
                    return Err(exchange.context(format!("checkpoint also failed: {save:#}")));
                }
                (exchange, saved) => exchange.and(saved)?,
            }
        }
        Ok(())
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn hardware(
    _: &[&Module],
    _: &mut [Value],
    _: Option<&UsbSelector>,
    _: &mut std::fs::File,
    _: &AtomicBool,
    _: bool,
    _: bool,
) -> Result<()> {
    anyhow::bail!("live auto-scan requires macOS or Linux")
}

pub(crate) fn matches_parking_aid(fields: &[Value]) -> bool {
    [
        ("22F187", "7P6919475B"),
        ("22F189", "0021"),
        ("22F19E", "EV_VW526ParkiAssis2"),
        ("22F1A2", "001011"),
    ]
    .iter()
    .all(|(request, text)| {
        fields
            .iter()
            .any(|f| f["request"] == *request && f["text"] == *text)
    })
}

pub(crate) fn matches_climate(fields: &[Value]) -> bool {
    [
        ("22F187", "7P6907040BN"),
        ("22F189", "1305"),
        ("22F19E", "EV_AirCondiFront"),
        ("22F1A2", "004001"),
    ]
    .iter()
    .all(|(request, text)| {
        fields
            .iter()
            .any(|f| f["request"] == *request && f["text"] == *text)
    })
}

pub(crate) fn matches_transmission(fields: &[Value]) -> bool {
    [
        ("22F187", "0C8927750AG"),
        ("22F189", "1933"),
        ("22F19E", "EV_TCMAL991031"),
        ("22F1A2", "002112"),
    ]
    .iter()
    .all(|(request, text)| {
        fields
            .iter()
            .any(|f| f["request"] == *request && f["text"] == *text)
    })
}

pub(crate) fn matches_tpms(fields: &[Value]) -> bool {
    [
        ("22F187", "7P6907273F"),
        ("22F189", "0008"),
        ("22F19E", "EV_RDKBERU25"),
        ("22F1A2", "003006"),
    ]
    .iter()
    .all(|(request, text)| {
        fields
            .iter()
            .any(|f| f["request"] == *request && f["text"] == *text)
    })
}

pub(crate) fn matches_afs(fields: &[Value]) -> bool {
    [
        ("22F187", "7P6907357"),
        ("22F189", "0110"),
        ("22F19E", "EV_HeadlRegulVWAFS"),
        ("22F1A2", "005006"),
    ]
    .iter()
    .all(|(request, text)| {
        fields
            .iter()
            .any(|f| f["request"] == *request && f["text"] == *text)
    })
}

pub(crate) fn matches_cluster(fields: &[Value]) -> bool {
    [
        ("22F187", "7P6920880P"),
        ("22F189", "0239"),
        ("22F19E", "EV_KombiUDSRBVW526"),
        ("22F1A2", "001013"),
    ]
    .iter()
    .all(|(request, text)| {
        fields
            .iter()
            .any(|f| f["request"] == *request && f["text"] == *text)
    })
}

pub(crate) const AIRBAG_COUNTERS: &[(u16, &str)] = &[
    (0x03DE, "Ошибки защиты компонентов"),
    (0x2353, "Фронтальные срабатывания"),
    (0x2354, "Боковые срабатывания со стороны водителя"),
    (0x2355, "Боковые срабатывания со стороны пассажира"),
    (0x2356, "Срабатывания при ударе сзади"),
    (0x2357, "Срабатывания при опрокидывании"),
];

pub(crate) fn matches_airbag(fields: &[Value]) -> bool {
    [
        ("22F187", "7P0959655C"),
        ("22F189", "0025"),
        ("22F19E", "EV_AirbaVW10BPAVW526"),
        ("22F1A2", "001001"),
    ]
    .iter()
    .all(|(request, text)| {
        fields
            .iter()
            .any(|f| f["request"] == *request && f["text"] == *text)
    })
}

fn probe_uds(
    link: impl CanLink,
    (tx_id, rx_id): (u32, u32),
    address: &str,
    row: &mut Value,
    details: bool,
) -> Result<()> {
    use std::time::Duration;
    use vcds_cli::{
        gateway::{IDENTITY_DIDS, TABLE_DIDS, VW526_SLOT_DIDS, identification_text},
        isotp::{Config, InitialResponseTimeout, IsoTp},
        uds::{NegativeResponse, Timing, UdsClient},
    };

    let config = Config {
        tx_id,
        rx_id,
        extended_id: false,
        padding: 0x55,
        receive_block_size: 8,
        receive_stmin: 0,
        max_wait_frames: 3,
        frame_timeout: Duration::from_secs(1),
    };
    let mut client = UdsClient::new(IsoTp::new(link, config)?, Timing::default())?;
    let mut fields = Vec::new();
    let mut failures = Vec::new();
    let mut replied = false;
    let result = (|| -> Result<()> {
        let tables = if address == "19" { TABLE_DIDS } else { &[] };
        let vin: &[(u16, &str)] = if address == "01" {
            &[(0xf190, "VIN")]
        } else {
            &[]
        };
        for (index, &(did, label)) in IDENTITY_DIDS.iter().chain(tables).chain(vin).enumerate() {
            if index == 1 {
                read_dtcs(&mut client, row, &mut failures)?;
                if details && matches!(address, "01" | "02") && row["dtc"]["records"].is_array() {
                    match client.read_dtc_count(0xff) {
                        Ok(count) => {
                            row["dtc"]["count_check"] = json!({
                                "request": "1901FF", "count": count.count,
                                "status_availability": count.status_availability, "format": count.format
                            })
                        }
                        Err(error) => {
                            failures.push(json!({"request":"1901FF","error":format!("{error:#}")}));
                            if error.downcast_ref::<NegativeResponse>().is_none() {
                                return Err(error.context("1901FF"));
                            }
                        }
                    }
                }
                replied = true;
            }
            let request = format!("22{did:04X}");
            match client.read_did(did) {
                Ok(bytes) => {
                    replied = true;
                    fields.push(json!({"request": request, "label": label,
                        "data_hex": hex(&bytes),
                        "text": if did == 0xf190 {std::str::from_utf8(&bytes).ok()} else if tables.iter().any(|entry| entry.0 == did) {None} else {identification_text(&bytes)}}));
                }
                Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => {
                    replied = true;
                    failures.push(json!({"request": request, "error": error.to_string()}));
                }
                Err(error) => {
                    failures.push(json!({"request": request, "error": format!("{error:#}")}));
                    return Err(error.context(request));
                }
            }
        }
        if address == "19"
            && fields
                .iter()
                .any(|field| field["request"] == "22F19E" && field["text"] == "EV_GatewVW526UDS")
        {
            for &(did, label) in VW526_SLOT_DIDS {
                let request = format!("22{did:04X}");
                match client.read_did(did) {
                    Ok(bytes) => fields.push(
                        json!({"request":request,"label":label,"data_hex":hex(&bytes),"text":null}),
                    ),
                    Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => {
                        failures.push(json!({"request":request,"error":error.to_string()}))
                    }
                    Err(error) => return Err(error.context(request)),
                }
            }
        }
        if details {
            let extra: &[(u16, &str)] = match address {
                "01" => &[
                    (0xF40C, "Engine speed"),
                    (0xF405, "Coolant temperature"),
                    (0xF442, "Control module voltage"),
                    (0xF423, "Rail pressure"),
                ],
                "34" if [
                    ("22F187", "7P0907553K"),
                    ("22F19E", "EV_PASMConti"),
                    ("22F1A2", "001004"),
                ]
                .iter()
                .all(|(request, text)| {
                    fields
                        .iter()
                        .any(|f| f["request"] == *request && f["text"] == *text)
                }) =>
                {
                    &[
                        (0x0000, "PASM: relative height and sensor supply"),
                        (0x0001, "PASM: requested and actual level"),
                        (0x0004, "PASM: relay and valve status"),
                        (0x0005, "PASM: pressure and temperature"),
                        (0x0009, "PASM: pressure record"),
                    ]
                }
                "15" if matches_airbag(&fields) => AIRBAG_COUNTERS,
                "17" if matches_cluster(&fields) => &[(0x2203, "IDE00301: Mileage")],
                "55" if matches_afs(&fields) => &[
                    (0x0307, "IDE00326: Steering wheel angle"),
                    (0x030D, "Left headlight levelling motor position"),
                    (0x030E, "Right headlight levelling motor position"),
                ],
                "65" if matches_tpms(&fields) => &[
                    (0x0307, "Wheel sensor data 0307"),
                    (0x0308, "Wheel sensor data 0308"),
                    (0x0309, "Wheel sensor data 0309"),
                    (0x030A, "Wheel sensor data 030A"),
                ],
                "10" if matches_parking_aid(&fields) => &[
                    (0x254E, "IDE01632: parking aid system status"),
                    (0x254F, "IDE01633: parking aid deactivation cause"),
                ],
                "08" if matches_climate(&fields) => &[
                    (0x2754, "IDE02371: seat heating 3 to 2"),
                    (0x2755, "IDE02372: seat heating 2 to 1"),
                ],
                "02" if matches_transmission(&fields) => &[
                    (0x2104, "IDE00024: ATF temperature"),
                    (0x7073, "Turbine speed"),
                ],
                "53" if [
                    ("22F187", "7P0907801F"),
                    ("22F189", "1201"),
                    ("22F19E", "EV_ParkbA7"),
                    ("22F1A2", "000006"),
                ]
                .iter()
                .all(|(request, text)| {
                    fields
                        .iter()
                        .any(|f| f["request"] == *request && f["text"] == *text)
                }) =>
                {
                    &[
                        (0x0005, "EPB air gap"),
                        (0x0EEF, "EPB air gap before calibration"),
                        (0x0001, "EPB status (raw)"),
                        (0x0608, "EPB bedding-in data (raw)"),
                        (0xF104, "EPB voltage channel (raw)"),
                        (0xF105, "EPB temperature channel (raw)"),
                    ]
                }
                "53" => &[
                    (0x0005, "EPB air gap"),
                    (0x0EEF, "EPB air gap before calibration"),
                ],
                _ => &[],
            };
            for &(did, label) in std::iter::once(&(0x0600, "Coding")).chain(extra.iter()) {
                let request = format!("22{did:04X}");
                match client.read_did(did) {
                    Ok(bytes) => {
                        fields.push(json!({"request":request,"label":label,"data_hex":hex(&bytes)}))
                    }
                    Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => {
                        failures.push(json!({"request":request,"error":error.to_string()}))
                    }
                    Err(error) => return Err(error.context(request)),
                }
            }
        }
        if details {
            let mut records = Vec::new();
            let result = read_environment_records(&mut client, row, &fields, &mut records);
            row["environment"] = json!(records);
            result?;
        }
        Ok(())
    })();
    row["fields"] = json!(fields);
    row["failures"] = json!(failures);
    match result {
        Ok(()) => {
            row["status"] = json!(if row["dtc"].is_null() {
                "partial"
            } else {
                "dtc_read"
            })
        }
        Err(error) if error.downcast_ref::<InitialResponseTimeout>().is_some() => {
            row["status"] = json!(if replied { "partial" } else { "no_reply" });
            row["exchange_error"] = json!(format!("{error:#}"));
        }
        Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => {
            row["status"] = json!("partial");
        }
        Err(error) => {
            row["status"] = json!("exchange_error");
            row["exchange_error"] = json!(format!("{error:#}"));
            return Err(error.context(format!("scan stopped at module {address}")));
        }
    }
    Ok(())
}

fn read_environment_records<L: vcds_cli::uds::MessageLink>(
    client: &mut vcds_cli::uds::UdsClient<L>,
    row: &Value,
    identity: &[Value],
    records: &mut Vec<Value>,
) -> Result<()> {
    use vcds_cli::uds::{DtcDetailKind, NegativeResponse};
    let text = |request| {
        identity
            .iter()
            .find(|f| f["request"] == request)
            .and_then(|f| f["text"].as_str())
            .unwrap_or_default()
    };
    if let Some(dtcs) = row["dtc"]["records"].as_array() {
        for dtc in dtcs {
            let code = dtc["code"].as_str().expect("hex DTC");
            let status = u8::from_str_radix(dtc["status"].as_str().expect("hex status"), 16)?;
            if status & 0xaf == 0 {
                continue;
            }
            match client.read_dtc_detail(DtcDetailKind::Extended, u32::from_str_radix(code,16)?, 0xff) {
                Ok(detail) => records.push(json!({"code":code,"raw_response_hex":hex(&detail.raw_response),
                    "decoded":vcds_cli::freeze_frame::decode(text("22F19E"),text("22F1A2"),&detail.raw_records)})),
                Err(error) if error.downcast_ref::<NegativeResponse>().is_some() =>
                    records.push(json!({"code":code,"error":error.to_string()})),
                Err(error) => return Err(error.context(format!("extended DTC {code}"))),
            }
        }
    }
    Ok(())
}

fn read_dtcs(
    client: &mut vcds_cli::uds::UdsClient<impl vcds_cli::uds::MessageLink>,
    row: &mut Value,
    failures: &mut Vec<Value>,
) -> Result<()> {
    use vcds_cli::uds::NegativeResponse;
    let request = "1902FF";
    match client.read_dtcs(0xff) {
        Ok(report) => {
            let records: Vec<_> = report.records.iter().map(|dtc| json!({
                    "code": format!("{:06X}", dtc.code), "status": format!("{:02X}", dtc.status),
                    "flags": dtc.status_names(),
                })).collect();
            row["dtc"] = json!({"request": request, "raw_response_hex": hex(&report.raw_response), "status_availability": report.status_availability,
                                     "records": records});
        }
        Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => {
            failures.push(json!({"request": request, "error": error.to_string()}));
        }
        Err(error) => {
            failures.push(json!({"request": request, "error": format!("{error:#}")}));
            return Err(error);
        }
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(result, "{byte:02X}");
    }
    result
}

fn kwp_dtc_report(request: &str, response: &[u8]) -> Value {
    // read_dtcs_by_status has already checked the response length against the ECU count.
    let records: Vec<_> = response[2..]
        .chunks_exact(3)
        .map(|record| json!({"code":hex(&record[..2]), "status":format!("{:02X}",record[2])}))
        .collect();
    json!({"request":request, "raw_response_hex":hex(response), "reported_count":response[1], "records":records})
}

#[cfg(test)]
fn probe_tp20(link: impl CanLink, dest: u8, address: &str, row: &mut Value) -> Result<()> {
    probe_tp20_details(link, dest, address, row, false)
}

fn probe_tp20_details(
    link: impl CanLink,
    dest: u8,
    address: &str,
    row: &mut Value,
    details: bool,
) -> Result<()> {
    use std::time::Duration;
    use vcds_cli::{kwp, tp20};

    let timeout = Duration::from_secs(1);
    let channel = match tp20::Channel::open(link, dest, timeout) {
        Ok(channel) => channel,
        Err(error) if error.downcast_ref::<tp20::NoChannelResponse>().is_some() => {
            row["status"] = json!("no_reply");
            return Ok(());
        }
        Err(error) => {
            row["status"] = json!("exchange_error");
            row["exchange_error"] = json!(format!("{error:#}"));
            return Err(error.context(format!("open TP2.0 at module {address}")));
        }
    };
    let (tx, rx) = channel.ids();
    row["negotiated_can"] = json!({"tx": format!("{tx:03X}"), "rx": format!("{rx:03X}")});
    let mut client = kwp::Client::new(channel, timeout)?;
    let mut fields = Vec::new();
    let mut failures = Vec::new();
    let result = (|| -> Result<()> {
        let started = match client.start_session(0x89) {
            Ok(_) => true,
            Err(error)
                if matches!(address, "09" | "46")
                    && error
                        .downcast_ref::<kwp::NegativeResponse>()
                        .is_some_and(|e| e.code == 0x22) =>
            {
                failures.push(json!({"request":"1089","error":error.to_string()}));
                false
            }
            Err(error) => return Err(error.context("1089")),
        };
        match client.identification(0x9b) {
            Ok(bytes) => fields.push(json!({"request":"1A9B", "label":"ECU identification",
                                           "data_hex":hex(&bytes[2..])})),
            Err(error) if error.downcast_ref::<kwp::NegativeResponse>().is_some() => {
                failures.push(json!({"request":"1A9B", "error":error.to_string()}))
            }
            Err(error) => return Err(error.context("1A9B")),
        }
        match client.read_dtcs() {
            Ok(bytes) => {
                row["dtc"] = kwp_dtc_report("1802FFFF", &bytes);
            }
            Err(error) if error.downcast_ref::<kwp::NegativeResponse>().is_some() => {
                failures.push(json!({"request":"1802FFFF", "error":error.to_string()}))
            }
            Err(error) => return Err(error.context("1802FFFF")),
        }
        if (matches!(address, "09" | "46") || (details && address != "52")) && fields.is_empty() {
            for &(did, label) in vcds_cli::gateway::IDENTITY_DIDS.iter().take(3) {
                let request = format!("22{did:04X}");
                match client.read_identifier(did) {
                    Ok(bytes) => fields.push(json!({"request":request,"label":label,
                        "data_hex":hex(&bytes[3..]),
                        "text":vcds_cli::gateway::identification_text(&bytes[3..])})),
                    Err(error) if error.downcast_ref::<kwp::NegativeResponse>().is_some() => {
                        failures.push(json!({"request":request,"error":error.to_string()}))
                    }
                    Err(error) => return Err(error.context(request)),
                }
            }
        }
        if details {
            let reads: &[(u16, &str)] = if address == "52" {
                &[
                    (0xf187, "Part number"),
                    (0xf189, "Software version"),
                    (0x0600, "Coding"),
                ]
            } else {
                &[(0x0600, "Coding")]
            };
            for &(did, label) in reads {
                let request = format!("22{did:04X}");
                match client.read_identifier(did) {
                    Ok(bytes) => fields.push(json!({"request":request,"label":label,
                        "data_hex":hex(&bytes[3..]),
                        "text":vcds_cli::gateway::identification_text(&bytes[3..])})),
                    Err(error) if error.downcast_ref::<kwp::NegativeResponse>().is_some() => {
                        failures.push(json!({"request":request,"error":error.to_string()}))
                    }
                    Err(error) => return Err(error.context(request)),
                }
            }
        }
        if matches!(address, "09" | "46") && row["dtc"].is_null() {
            match client.read_dtcs_by_status(0x02, 0xff00) {
                Ok(bytes) => {
                    row["dtc"] = kwp_dtc_report("1802FF00", &bytes);
                }
                Err(error) if error.downcast_ref::<kwp::NegativeResponse>().is_some() => {
                    failures.push(json!({"request":"1802FF00","error":error.to_string()}))
                }
                Err(error) => return Err(error.context("1802FF00")),
            }
        }
        if details && matches!(address, "16" | "18") {
            let groups = if address == "16" { 32..=33 } else { 1..=8 };
            for id in groups {
                let request = format!("21{id:02X}");
                match client.local_data(id) {
                    Ok(bytes) => fields
                        .push(json!({"request":request,"label":"KWP measuring block",
                        "data_hex":hex(&bytes[2..])})),
                    Err(error) if error.downcast_ref::<kwp::NegativeResponse>().is_some() => {
                        failures.push(json!({"request":request,"error":error.to_string()}))
                    }
                    Err(error) => return Err(error.context(request)),
                }
            }
        }
        if started {
            client
                .stop_session()
                .context("KWP StopDiagnosticSession (20)")?;
        }
        Ok(())
    })();
    let closed = client
        .into_inner()
        .close(timeout)
        .context("TP2.0 disconnect (A8)");
    let result = match (result, closed) {
        (Err(exchange), Err(close)) => {
            Err(exchange.context(format!("TP2.0 close also failed: {close:#}")))
        }
        (Err(error), Ok(())) if error.downcast_ref::<kwp::NegativeResponse>().is_some() => {
            failures.push(json!({"error":error.to_string()}));
            Ok(())
        }
        (exchange, close) => exchange.and(close),
    };
    row["fields"] = json!(fields);
    row["failures"] = json!(failures);
    if let Err(error) = result {
        row["status"] = json!("exchange_error");
        row["exchange_error"] = json!(format!("{error:#}"));
        return Err(error.context(format!("scan stopped at module {address}")));
    }
    row["status"] = json!(if row["dtc"].is_null() {
        "partial"
    } else {
        "dtc_read"
    });
    Ok(())
}

struct DemoTp20 {
    destination: u8,
    sequence: u8,
    queue: std::collections::VecDeque<vcds_cli::can::CanFrame>,
}

impl DemoTp20 {
    fn new(destination: u8) -> Self {
        Self {
            destination,
            sequence: 0,
            queue: Default::default(),
        }
    }

    fn reply(&mut self, id: u32, data: Vec<u8>) {
        self.queue.push_back(vcds_cli::can::CanFrame {
            id,
            extended: false,
            data,
        });
    }
}

impl CanLink for DemoTp20 {
    fn send(&mut self, frame: &vcds_cli::can::CanFrame) -> Result<()> {
        match (frame.id, frame.data.as_slice()) {
            (0x200, [destination, 0xc0, 0, 0x10, 0, 3, 1]) if *destination == self.destination => {
                self.reply(
                    0x200 + u32::from(*destination),
                    vec![0, 0xd0, 0, 3, 0xa0, 6, 1],
                );
            }
            (0x6a0, [0xa0, ..]) => self.reply(0x300, vec![0xa1, 15, 0x8a, 0xff, 0, 0xff]),
            (0x6a0, [0xa8]) => self.reply(0x300, vec![0xa8]),
            (0x6a0, [ack]) if *ack >> 4 == 0xb => {}
            (0x6a0, [op, 0, len, request @ ..]) if *op >> 4 == 1 => {
                anyhow::ensure!(
                    usize::from(*len) == request.len(),
                    "invalid demo request length"
                );
                let response: &[u8] = match request {
                    [0x10, 0x89] => &[0x50, 0x89],
                    [0x1a, 0x9b] => &[0x5a, 0x9b, b'V', b'W'],
                    [0x18, 0x02, 0xff, 0xff] => &[0x58, 1, 0x12, 0x34, 0x20],
                    [0x22, 0xf1, 0x87] => &[0x62, 0xf1, 0x87, b'D', b'E', b'M', b'O'],
                    [0x22, 0xf1, 0x89] => &[0x62, 0xf1, 0x89, b'0', b'0', b'0', b'1'],
                    [0x22, 0x06, 0x00] => &[0x62, 0x06, 0x00, 0x00],
                    [0x21, group] => &[
                        0x61, *group, 0x1a, 0, 80, 0x1a, 0, 81, 0x1a, 0, 82, 0x1a, 0, 83,
                    ],
                    [0x20] => &[0x60],
                    _ => anyhow::bail!("unexpected KWP demo request: {request:02X?}"),
                };
                self.reply(0x300, vec![0xb0 | ((*op + 1) & 15)]);
                let mut payload = vec![0, u8::try_from(response.len())?];
                payload.extend_from_slice(response);
                let mut chunks = payload.chunks(7).peekable();
                while let Some(chunk) = chunks.next() {
                    let opcode = if chunks.peek().is_some() { 0x20 } else { 0x10 };
                    let mut packet = vec![opcode | self.sequence];
                    packet.extend_from_slice(chunk);
                    self.sequence = (self.sequence + 1) & 15;
                    self.reply(0x300, packet);
                }
            }
            _ => anyhow::bail!("unexpected TP2.0 demo frame: {frame:?}"),
        }
        Ok(())
    }

    fn receive(&mut self, _: std::time::Duration) -> Result<Option<vcds_cli::can::CanFrame>> {
        Ok(self.queue.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_profile_requires_identification_from_engine() {
        let mut row = json!({"address":"01","fields":[
            {"request":"22F187","text":"7P0907401G"},
            {"request":"22F189","text":"0002"},
            {"request":"22F19E","text":"EV_ECM30TDI0117P0907401G"},
            {"request":"22F1A2","text":"001004"}
        ]});
        assert!(is_verified_crca(&row));
        assert!(!is_verified_crca(&json!({"address":"19"})));
        let sw = row["fields"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|f| f["request"] == "22F189")
            .unwrap();
        sw["text"] = json!("0003");
        assert!(!is_verified_crca(&row));
    }

    #[test]
    fn interrupt_stops_at_next_module_boundary() {
        let stop = AtomicBool::new(false);
        let mut checkpoint = Vec::new();
        for address in until_interrupt(["19", "01", "02"].into_iter(), &stop) {
            stop.store(true, Ordering::Relaxed);
            checkpoint.push(address);
        }
        assert_eq!(checkpoint, ["19"]);
        assert_eq!(until_interrupt(0..3, &stop).count(), 0);
    }

    #[test]
    fn component_protection_requires_matching_catalog_and_keeps_dtc_status() {
        for (version, raw, status, available, expected, pending) in [
            (
                "004001",
                "EA6100",
                "09",
                Some(0x19),
                Some(true),
                Some(false),
            ),
            (
                "004001",
                "D10000",
                "10",
                Some(0x19),
                Some(false),
                Some(true),
            ),
            ("004001", "D10000", "10", Some(0x10), None, Some(true)),
            ("004001", "D10000", "10", Some(0x01), Some(false), None),
            ("004001", "D10000", "10", None, None, None),
            ("004001", "000000", "09", Some(0xff), None, None),
            ("004002", "EA6100", "09", Some(0xff), None, None),
        ] {
            let mut row = json!({
                "route":{"protocol":"uds-isotp"},
                "fields":[{"request":"22F19E","text":"EV_AirCondiFront"},
                          {"request":"22F1A2","text":version}],
                "dtc":{"status_availability":available,"records":[{"code":raw,"status":status}]}
            });
            annotate_uds_faults(&mut row);
            assert_eq!(
                row["dtc"]["records"][0]["component_protection"]["test_failed_at_read"].as_bool(),
                expected
            );
            assert_eq!(
                row["dtc"]["records"][0]["component_protection"]["test_not_completed_since_clear"]
                    .as_bool(),
                pending
            );
        }
    }

    #[test]
    fn annotation_does_not_create_fault_memory_for_unanswered_blocks() {
        for protocol in ["uds-isotp", "kwp2000-tp20"] {
            let mut row = json!({"status":"no_reply","route":{"protocol":protocol}});
            let original = row.clone();
            annotate_uds_faults(&mut row);
            assert_eq!(row, original);
        }
    }

    #[test]
    fn extended_records_survive_a_later_link_failure() {
        use std::time::Duration;
        use vcds_cli::uds::{MessageLink, Timing, UdsClient};
        struct Replay(bool);
        impl MessageLink for Replay {
            fn send_message(&mut self, _: &[u8], _: Duration) -> Result<()> {
                Ok(())
            }
            fn receive_message(&mut self, _: Duration, _: Duration) -> Result<Vec<u8>> {
                anyhow::ensure!(!self.0, "link interrupted");
                self.0 = true;
                Ok(vec![0x59, 0x06, 0, 0x12, 0x34, 9, 1, 0x42])
            }
        }
        let mut client = UdsClient::new(Replay(false), Timing::default()).unwrap();
        let row = json!({"dtc":{"records":[{"code":"001234","status":"09"},{"code":"005678","status":"09"}]}});
        let mut records = Vec::new();
        let err = read_environment_records(&mut client, &row, &[], &mut records).unwrap_err();
        assert!(format!("{err:#}").contains("extended DTC 005678"));
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["raw_response_hex"], "5906001234090142");
    }

    #[test]
    fn tp20_disconnect_error_preserves_read_data_and_stage() {
        struct FailClose(DemoTp20);
        impl CanLink for FailClose {
            fn send(&mut self, frame: &vcds_cli::can::CanFrame) -> Result<()> {
                if frame.data == [0xa8] {
                    anyhow::bail!("simulated disconnect failure");
                }
                self.0.send(frame)
            }
            fn receive(
                &mut self,
                timeout: std::time::Duration,
            ) -> Result<Option<vcds_cli::can::CanFrame>> {
                self.0.receive(timeout)
            }
        }
        let mut row = json!({});
        probe_tp20(FailClose(DemoTp20::new(0x25)), 0x25, "72", &mut row).unwrap_err();
        assert_eq!(row["status"], "exchange_error");
        assert_eq!(row["dtc"]["request"], "1802FFFF");
        assert!(
            row["exchange_error"]
                .as_str()
                .unwrap()
                .contains("TP2.0 disconnect (A8)")
        );
    }

    #[test]
    fn tp20_missing_station_is_reported_as_no_reply() {
        struct SilentBus;

        impl CanLink for SilentBus {
            fn send(&mut self, frame: &vcds_cli::can::CanFrame) -> Result<()> {
                assert_eq!(frame.id, 0x200);
                assert_eq!(frame.data, [0x52, 0xc0, 0, 0x10, 0, 3, 1]);
                Ok(())
            }

            fn receive(
                &mut self,
                _: std::time::Duration,
            ) -> Result<Option<vcds_cli::can::CanFrame>> {
                Ok(None)
            }
        }

        let mut row = json!({});
        probe_tp20(SilentBus, 0x52, "56", &mut row).unwrap();
        assert_eq!(row["status"], "no_reply");
        assert!(row["dtc"].is_null());
        assert!(row["negotiated_can"].is_null());
    }
}
