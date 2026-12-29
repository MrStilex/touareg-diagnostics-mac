//! Streaming measurements over the same HC transport as ordinary diagnostics.
mod stream;
use crate::{
    cli::{EcuTarget, MonitorOptions, SensorOptions, SensorSource},
    diagnostics,
};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use vcds_cli::{
    client::ByteTransport,
    isotp::{CanLink, Config, IsoTp, SystemClock},
    obd,
    sensors::{Catalog, Query, Sensor},
    uds::{Timing, UdsClient},
};

pub struct Plan {
    entries: Vec<Sensor>,
    catalog: Option<Catalog>,
    needs_obd: bool,
    needs_uds: bool,
    listing: bool,
}
impl Plan {
    pub fn build(options: &SensorOptions, monitor: Option<&MonitorOptions>) -> Result<Self> {
        diagnostics::validate(&options.ecu.diagnostics())?;
        let catalog = options.catalog.as_deref().map(Catalog::load).transpose()?;
        let mut entries = if options.source == SensorSource::Uds {
            vec![]
        } else {
            vcds_cli::sensors::obd_catalog()
        };
        if options.source != SensorSource::Obd
            && let Some(catalog) = &catalog
        {
            entries.extend(catalog.sensors.clone());
        }
        if let Some(monitor) = monitor {
            let mut selected = vec![];
            let mut seen = BTreeSet::new();
            for name in &monitor.values {
                let raw_did = name
                    .strip_prefix("uds:")
                    .filter(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .and_then(|s| u16::from_str_radix(s, 16).ok());
                let matches: Vec<_> = entries
                    .iter()
                    .filter(|s| {
                        *name == s.parameter
                            || *name == format!("{}:{}", s.query.source(), s.parameter)
                            || matches!(s.query, Query::Uds { did } if Some(did) == raw_did)
                    })
                    .collect();
                if matches.is_empty()
                    && options.source != SensorSource::Obd
                    && let Some(did) = raw_did
                {
                    let sensor = raw_sensor(did);
                    ensure!(
                        seen.insert(sensor.entry_id.clone()),
                        "duplicate selected parameter {name}"
                    );
                    selected.push(sensor);
                    continue;
                }
                ensure!(
                    matches.len() == 1,
                    "parameter {name:?} has {} matches; use sensors and an obd:/uds: prefix",
                    matches.len()
                );
                let entry = matches[0];
                ensure!(
                    seen.insert(entry.entry_id.clone()),
                    "duplicate selected parameter {name}"
                );
                selected.push(entry.clone());
            }
            entries = selected;
        }
        ensure!(
            monitor.is_none() || !entries.is_empty(),
            "no parameters selected/in catalog"
        );
        let needs_obd = entries.iter().any(|s| matches!(s.query, Query::Obd { .. }));
        let needs_uds = entries.iter().any(|s| matches!(s.query, Query::Uds { .. }))
            || (monitor.is_none() && options.source != SensorSource::Obd);
        Ok(Self {
            entries,
            catalog,
            needs_obd,
            needs_uds,
            listing: monitor.is_none(),
        })
    }
    fn revision<'a>(&'a self, sensor: &'a Sensor) -> &'a str {
        match sensor.query {
            Query::Obd { .. } => vcds_cli::sensors::OBD_REVISION,
            Query::Uds { .. } => self.catalog.as_ref().map_or_else(
                || {
                    sensor.provenance["revision"]
                        .as_str()
                        .unwrap_or("uds-raw-v1")
                },
                |catalog| catalog.revision.as_str(),
            ),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn hardware(
    device: &nusb::Device,
    options: &SensorOptions,
    monitor: Option<&MonitorOptions>,
) -> Result<()> {
    let mut uart = vcds_cli::uart::FtdiUart::open(device, options.ecu.trace)?;
    let result = transport(&mut uart, options, monitor, false);
    let release = uart.close();
    result.and(release)
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn hardware(_: &nusb::Device, _: &SensorOptions, _: Option<&MonitorOptions>) -> Result<()> {
    bail!("live monitoring currently supports Linux and macOS only")
}

pub fn transport<T: ByteTransport>(
    transport: &mut T,
    options: &SensorOptions,
    monitor: Option<&MonitorOptions>,
    synthetic: bool,
) -> Result<()> {
    let mut plan = Plan::build(options, monitor)?;
    let stopped = Arc::new(AtomicBool::new(false));
    let signal = stopped.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Relaxed))?;
    let profiles = options.ecu.can_timing_selector.map_or_else(
        || if plan.needs_obd { vec![0, 1] } else { vec![0] },
        |v| vec![v],
    );
    for selector in profiles {
        if stopped.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut found = false;
        diagnostics::with_can_transport(transport, selector, |adapter| {
            let mut link = diagnostics::TraceLink {
                link: adapter,
                enabled: options.ecu.trace,
            };
            let Some(context) = prepare(&mut link, options, &mut plan, selector, synthetic)? else {
                return Ok(());
            };
            found = true;
            if let Some(monitor) = monitor {
                stream::run(&mut link, &context, &plan, monitor, &stopped)
            } else {
                list(&context, &plan)
            }
        })?;
        if found {
            return Ok(());
        }
    }
    bail!("selected ECU did not answer OBD discovery in the tested CAN profiles")
}

struct Context {
    config: Config,
    supported: BTreeSet<u8>,
    ecu: Value,
    route: Value,
    origin: &'static str,
}
fn prepare<L: CanLink>(
    link: &mut L,
    options: &SensorOptions,
    plan: &mut Plan,
    selector: u8,
    synthetic: bool,
) -> Result<Option<Context>> {
    let mut config = diagnostics::validate(&options.ecu.diagnostics())?;
    let mut supported = BTreeSet::new();
    if plan.needs_obd {
        let Some(responder) = discover(link, options, &config)? else {
            return Ok(None);
        };
        config = responder.route.config();
        supported.extend(responder.supported_pids);
        let mut client = obd::Client::new(
            IsoTp::new(&mut *link, config.clone())?,
            Duration::from_millis(options.ecu.timeout_ms),
        )?;
        for base in (0x20..=0xe0).step_by(32) {
            if !supported.contains(&base) {
                break;
            }
            supported.extend(obd::supported_pids(1, base, &client.read_pid(1, base)?)?);
        }
    }
    let ecu_id = options.ecu.ecu.map_or_else(
        || {
            if options.ecu.tx_id.is_some() {
                format!("can-{:X}-{:X}", config.tx_id, config.rx_id)
            } else {
                "engine".into()
            }
        },
        |ecu| {
            use clap::ValueEnum;
            ecu.to_possible_value()
                .expect("ECU name")
                .get_name()
                .to_owned()
        },
    );
    let mut ecu = json!({"id":ecu_id,"part_number":null,"software_version":null,"asam_id":null,"asam_version":null});
    let mut database = if plan.needs_uds && plan.catalog.is_none() {
        crate::database::Database::open(&options.ecu.database)
    } else {
        None
    };
    if plan.needs_uds && (options.read_identity || plan.catalog.is_some() || database.is_some()) {
        let mut client = UdsClient::new(IsoTp::new(&mut *link, config.clone())?, timing(options))?;
        // ASAM/version are mandatory for an external catalog. Optional identity NRCs are not fatal.
        for (did, key) in [
            (0xf19e, "asam_id"),
            (0xf1a2, "asam_version"),
            (0xf187, "part_number"),
            (0xf189, "software_version"),
        ] {
            match client.read_did(did) {
                Ok(bytes) => {
                    ecu[key] = vcds_cli::gateway::identification_text(&bytes)
                        .map_or(Value::Null, |s| json!(s));
                }
                Err(error)
                    if error
                        .downcast_ref::<vcds_cli::uds::NegativeResponse>()
                        .is_some() => {}
                Err(error) => return Err(error),
            }
        }
        if let Some(catalog) = &plan.catalog {
            ensure!(
                ecu["asam_id"].as_str() == Some(&catalog.asam_id)
                    && ecu["asam_version"].as_str() == Some(&catalog.asam_version),
                "ECU ASAM/version does not match the supplied catalog: {ecu}"
            );
        } else if let (Some(db), Some(asam), Some(version)) = (
            database.as_mut(),
            ecu["asam_id"].as_str(),
            ecu["asam_version"].as_str(),
        ) {
            enrich(plan, db, asam, version);
        }
    }
    let route = json!({"transport":"can-isotp","can_id_bits":if config.extended_id {29} else {11},"tx_id":config.tx_id,"rx_id":config.rx_id,"adapter_selector":selector,"bitrate_bps":null});
    Ok(Some(Context {
        config,
        supported,
        ecu,
        route,
        origin: if synthetic { "synthetic" } else { "vehicle" },
    }))
}
fn timing(options: &SensorOptions) -> Timing {
    Timing {
        total: Duration::from_millis(options.ecu.timeout_ms),
        ..Timing::default()
    }
}

fn discover<L: CanLink>(
    link: &mut L,
    options: &SensorOptions,
    expected: &Config,
) -> Result<Option<obd::Responder>> {
    for format in [obd::Addressing::Standard, obd::Addressing::Extended] {
        let responders = obd::discover(
            link,
            &SystemClock::default(),
            format,
            Duration::from_millis(options.discovery_ms),
        )?;
        // Only the standard engine source address has an explicit 29-bit alias here.
        let engine = options.ecu.tx_id.is_none()
            && matches!(options.ecu.ecu, None | Some(EcuTarget::Engine));
        if let Some(responder) = responders.into_iter().find(|r| {
            (r.route.tx_id == expected.tx_id
                && r.route.rx_id == expected.rx_id
                && r.route.extended == expected.extended_id)
                || (engine && r.route.tx_id == 0x18da_10f1 && r.route.rx_id == 0x18da_f110)
        }) {
            return Ok(Some(responder));
        }
    }
    Ok(None)
}
fn list(context: &Context, plan: &Plan) -> Result<()> {
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if plan.entries.is_empty() {
        eprintln!(
            "Нет каталога UDS для этого блока; для чтения по коду используйте monitor --source uds --values uds:XXXX."
        );
    }
    for sensor in &plan.entries {
        let availability = match sensor.query {
            Query::Obd { pid } => {
                if context.supported.contains(&pid) {
                    "advertised"
                } else {
                    "unsupported"
                }
            }
            Query::Uds { .. } if sensor.entry_id.starts_with("uds.did.") => "unverified",
            Query::Uds { .. } => "catalog-candidate",
        };
        let row = json!({"schema_version":1,"type":"sensor","ecu":context.ecu,"route":context.route,"parameter":sensor.parameter,"selection":format!("{}:{}",sensor.query.source(),sensor.parameter),"label":sensor.label,"request":sensor.query.metadata(),"availability":availability,"unit":sensor.decoder.as_ref().map(|d|&d.unit),"catalog":plan.metadata(sensor)});
        writeln!(out, "{row}")?;
        out.flush()?;
    }
    Ok(())
}

fn raw_sensor(did: u16) -> Sensor {
    Sensor {
        parameter: format!("{did:04X}"),
        label: format!("{did:04X}"),
        entry_id: format!("uds.did.{did:04X}"),
        query: Query::Uds { did },
        decoder: None,
        decoder_verified: false,
        provenance: Value::Null,
    }
}
impl Plan {
    fn metadata(&self, sensor: &Sensor) -> Value {
        let mut metadata = json!({"entry_id":sensor.entry_id,"revision":self.revision(sensor),"decoder_verified":sensor.decoder_verified});
        if let Some(description) = sensor.provenance.get("description") {
            metadata["description"] = description.clone();
        }
        metadata
    }
}
fn enrich(plan: &mut Plan, db: &mut crate::database::Database, asam: &str, version: &str) {
    let request = db.request(asam, version);
    let report = match db.catalog.measurements(&request) {
        Ok(report) => report,
        Err(error) => {
            crate::database::unavailable(&error);
            return;
        }
    };
    let mut entries = std::collections::BTreeMap::<u16, Vec<_>>::new();
    for entry in report.entries {
        entries.entry(entry.did).or_default().push(entry);
    }
    for (did, candidates) in entries {
        let mut sensor = raw_sensor(did);
        let labels: BTreeSet<_> = candidates
            .iter()
            .filter_map(|e| e.label.as_deref())
            .collect();
        if labels.len() == 1 && candidates.iter().all(|e| e.label.is_some()) {
            let entry = &candidates[0];
            (*labels.first().unwrap()).clone_into(&mut sensor.label);
            sensor.entry_id.clone_from(&entry.entry_id);
            sensor.provenance = json!({"revision":format!("{}:{}:{}", entry.local_file.sha256, entry.rm_sha256, entry.dictionary_sha256.as_deref().unwrap_or("")),
                "description":{"status":"candidate","source":request.source,"exact_version_verified":false}});
        }
        if plan.listing {
            plan.entries.push(sensor);
        } else {
            for selected in &mut plan.entries {
                if matches!(selected.query, Query::Uds { did: selected_did } if selected_did == did)
                {
                    let parameter = selected.parameter.clone();
                    *selected = sensor.clone();
                    selected.parameter = parameter;
                }
            }
        }
    }
}
