//! CLI integration for named UDS reads and the explicitly synthetic demonstration.
use crate::cli::{EcuOptions, EcuTarget};
use anyhow::{Context, Result, ensure};
use std::time::Duration;
use vcds_cli::{
    can::CanFrame,
    isotp::{CanLink, Config, IsoTp},
    simulator::DemoEcu,
    uds::{IDENTIFICATION_DIDS, MessageLink, NegativeResponse, Timing, UdsClient},
};

#[derive(Clone, Copy)]
pub enum Operation<'a> {
    Clear(Option<&'a std::path::Path>),
    Info(&'a [u16]),
    Gateway,
    Labels(&'a vcds_cli::labels::TextLabels),
    Dtcs(u8, bool),
    Detail(vcds_cli::uds::DtcDetailKind, u32, u8),
}

pub fn validate(options: &EcuOptions) -> Result<Config> {
    if options.demo {
        ensure!(
            options.can_timing_selector.is_none(),
            "--can-timing-selector is only used with hardware"
        );
    }
    ensure!(
        options.tx_id.is_some() == options.rx_id.is_some(),
        "supply both --tx-id and --rx-id"
    );
    ensure!(
        !(options.ecu.is_some() && options.tx_id.is_some()),
        "choose --ecu or a manual TX/RX pair"
    );
    ensure!(
        !options.extended_id || options.tx_id.is_some(),
        "--extended-id needs a manual TX/RX pair"
    );
    let (tx, rx) = options.ecu.unwrap_or(EcuTarget::Engine).route();
    let config = Config {
        tx_id: options.tx_id.unwrap_or(tx),
        rx_id: options.rx_id.unwrap_or(rx),
        extended_id: options.extended_id,
        padding: 0x55,
        receive_block_size: 8,
        receive_stmin: 0,
        max_wait_frames: 3,
        frame_timeout: Duration::from_secs(1),
    };
    config.validate()?;
    Ok(config)
}

pub fn demo(options: &EcuOptions, operation: Operation<'_>) -> Result<()> {
    let config = validate(options)?;
    println!("SIMULATED ECU — fictional data; no USB or vehicle access.");
    let link = DemoEcu::new(config.tx_id, config.rx_id, config.extended_id);
    run(link, config, options, operation)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn hardware(
    device: &nusb::Device,
    options: &EcuOptions,
    operation: Operation<'_>,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    ensure!(
        !matches!(operation, Operation::Clear(_)),
        "macOS работает только на чтение. Очистка ошибок отключена."
    );
    let config = validate(options)?;
    with_can(
        device,
        options.trace,
        options.can_timing_selector.unwrap_or(0),
        |adapter| run(adapter, config, options, operation),
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn with_can(
    device: &nusb::Device,
    trace: bool,
    timing_selector: u8,
    operation: impl FnOnce(
        &mut vcds_cli::client::AdapterClient<&mut vcds_cli::uart::FtdiUart>,
    ) -> Result<()>,
) -> Result<()> {
    let mut uart = vcds_cli::uart::FtdiUart::open(device, trace)?;
    let result = with_can_transport(&mut uart, timing_selector, operation);
    let release = uart.close();
    match (result, release) {
        (Err(original), Err(release_error)) if cfg!(target_os = "macos") => {
            Err(original.context(format!("USB release also failed: {release_error:#}")))
        }
        (operation, release) => operation.and(release),
    }
}

pub(crate) fn with_can_transport<T: vcds_cli::client::ByteTransport>(
    transport: &mut T,
    timing_selector: u8,
    operation: impl FnOnce(&mut vcds_cli::client::AdapterClient<&mut T>) -> Result<()>,
) -> Result<()> {
    use std::io::Read;
    use vcds_cli::{can::CanConfiguration, client::AdapterClient};
    let mut entropy = [0; 24];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut entropy)?;
    let mut adapter = AdapterClient::new(transport);
    let version = adapter
        .version(Duration::from_millis(750))
        .context("adapter identification before CAN setup")?;
    eprintln!(
        "Adapter version: 0x{:04X}, type byte 0x{:02X}",
        version.raw, version.type_code
    );
    // Recovered filter-off register values, with software filtering by physical RX ID.
    let setup = CanConfiguration {
        timing_selector,
        masks: [[0; 3]; 2],
        filters: [[0; 3]; 6],
        buffers: [0x64, 0x60],
    };
    adapter
        .configure_can(&setup, &entropy, Duration::from_millis(750))
        .context("CAN setup failed, adapter mode could not be confirmed")?;
    let result = operation(&mut adapter);
    // A silent ECU can leave HC in CAN mode. AdapterClient rejects commands
    // locally if a partial or failed HC transaction invalidated the link.
    if cfg!(target_os = "macos")
        || result.is_ok()
        || result.as_ref().is_err_and(|error| {
            error.downcast_ref::<NegativeResponse>().is_some()
                || error
                    .downcast_ref::<vcds_cli::obd::NegativeResponse>()
                    .is_some()
        })
    {
        let cleanup = adapter
            .command(
                &vcds_cli::commands::Request::KMode,
                Duration::from_millis(750),
            )
            .context("return adapter to KMode after diagnostics");
        if let Err(error) = cleanup {
            return match result {
                Ok(()) => Err(error),
                Err(original) => {
                    Err(original.context(format!("adapter cleanup also failed: {error:#}")))
                }
            };
        }
    }
    result
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn hardware(_: &nusb::Device, _: &EcuOptions, _: Operation<'_>) -> Result<()> {
    anyhow::bail!("live ECU diagnostics currently support Linux and macOS only")
}

pub(crate) fn run<L: CanLink>(
    link: L,
    config: Config,
    options: &EcuOptions,
    operation: Operation<'_>,
) -> Result<()> {
    println!(
        "CAN route: TX={:03X} RX={:03X} ({})",
        config.tx_id,
        config.rx_id,
        if options.tx_id.is_some() {
            "manual"
        } else {
            "VAG UDS candidate; availability checked by requested read"
        }
    );
    let link = TraceLink {
        link,
        enabled: options.trace,
    };
    let mut client = UdsClient::new(
        IsoTp::new(link, config)?,
        Timing {
            total: Duration::from_millis(options.timeout_ms),
            ..Timing::default()
        },
    )?;
    if let Some(session) = options.session {
        eprintln!("UDS requesting session {session:02X}");
        if let Err(error) = client.select_session(session) {
            if error.downcast_ref::<NegativeResponse>().is_some() {
                return Err(error.context("ECU rejected session change"));
            }
            return Err(error.context("UDS session state unknown after entry failure"));
        }
        eprintln!("UDS session {session:02X} confirmed");
    }
    let result = execute(&mut client, options, operation);
    if options.session == Some(3) && (cfg!(target_os = "macos") || result.is_ok()) {
        if !client.can_exchange() {
            return result.context(
                "UDS link is no longer usable. Session 01 was not sent, ECU state unknown",
            );
        }
        eprintln!("UDS requesting return to default session 01");
        if let Err(error) = client.select_session(1) {
            let message = "UDS default session 01 not confirmed, ECU state unknown";
            return match result {
                Ok(()) => Err(error.context(message)),
                Err(original) => Err(original.context(format!("{message}: {error:#}"))),
            };
        }
        eprintln!("UDS default session 01 confirmed");
    }
    result
}

fn execute<L: MessageLink>(
    client: &mut UdsClient<L>,
    options: &EcuOptions,
    operation: Operation<'_>,
) -> Result<()> {
    match operation {
        Operation::Clear(report) => crate::clear_dtc::run(client, options, report)?,
        Operation::Info(dids) => info(client, dids)?,
        Operation::Gateway => gateway(client)?,
        Operation::Labels(labels) => label_connect(client, labels)?,
        Operation::Detail(kind, code, record) => {
            use vcds_cli::uds::DtcDetailKind;
            let detail = match client.read_dtc_detail(kind, code, record) {
                Err(error)
                    if kind == DtcDetailKind::Snapshot
                        && error
                            .downcast_ref::<NegativeResponse>()
                            .is_some_and(|e| e.code == 0x12) =>
                {
                    println!(
                        "ISO snapshot 19 04 unsupported; reading VW environmental records via 19 06."
                    );
                    let selector = if record == 0 { 0xff } else { record };
                    client.read_dtc_detail(DtcDetailKind::Extended, code, selector)?
                }
                result => result?,
            };
            println!(
                "DTC {:06X} status={:02X}: {}",
                detail.dtc.code,
                detail.dtc.status,
                detail.dtc.status_names().join(", ")
            );
            println!(
                "{:?} records, requested selector {:02X}",
                detail.kind, detail.requested_record
            );
            println!("UDS response: {:02x?}", detail.raw_response);
            println!("Raw record stream: {:02x?}", detail.raw_records);
            if detail.raw_records.is_empty() {
                println!("No records returned.");
            } else if detail.kind == DtcDetailKind::Extended {
                let frames = read_environment(client, &detail.raw_records)?;
                if frames.is_empty() {
                    println!("No matching fixed VW526 record layout; keeping the raw data.");
                } else {
                    println!("{}", serde_json::to_string_pretty(&frames)?);
                }
            }
            print_descriptions(client, &options.database, &[code])?;
        }
        Operation::Dtcs(mask, true) => {
            let report = client.read_dtc_count(mask)?;
            println!(
                "DTC status availability: 0x{:02X}",
                report.status_availability
            );
            println!("DTC format identifier (raw): 0x{:02X}", report.format);
            println!("{} DTC record(s) matching mask 0x{mask:02X}", report.count);
        }
        Operation::Dtcs(mask, false) => {
            let report = client.read_dtcs(mask)?;
            println!(
                "DTC status availability: 0x{:02X}",
                report.status_availability
            );
            println!(
                "{} DTC record(s) matching mask 0x{mask:02X}:",
                report.records.len()
            );
            let failure_records = report
                .records
                .iter()
                .filter(|r| r.status & 0xaf != 0)
                .count();
            println!(
                "{failure_records} record(s) with failure/history flags; {} without failure/history flags (including incomplete tests).",
                report.records.len() - failure_records
            );
            for record in &report.records {
                println!(
                    "  {:06X}  status={:02X}  {}",
                    record.code,
                    record.status,
                    record.status_names().join(", ")
                );
            }
            let codes: Vec<_> = report.records.iter().map(|r| r.code).collect();
            print_descriptions(client, &options.database, &codes)?;
        }
    }
    Ok(())
}

fn info<L: MessageLink>(client: &mut UdsClient<L>, dids: &[u16]) -> Result<()> {
    let defaults: Vec<_> = IDENTIFICATION_DIDS.iter().map(|entry| entry.0).collect();
    let dids = if dids.is_empty() { &defaults } else { dids };
    let mut successful = 0;
    for &did in dids {
        let label = IDENTIFICATION_DIDS
            .iter()
            .find(|entry| entry.0 == did)
            .map_or("Raw DID", |entry| entry.1);
        match client.read_did(did) {
            Ok(bytes) => {
                successful += 1;
                println!("{did:04X} {label}: {bytes:02x?}");
                if bytes
                    .iter()
                    .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
                {
                    println!("     {}", String::from_utf8_lossy(&bytes));
                }
            }
            Err(error)
                if error
                    .downcast_ref::<NegativeResponse>()
                    .is_some_and(|nrc| nrc.code == 0x31) =>
            {
                println!("{did:04X} {label}: not available (NRC31)");
            }
            Err(error) => return Err(error).with_context(|| format!("read DID {did:04X}")),
        }
    }
    ensure!(
        successful > 0,
        "ECU returned none of the requested identification fields"
    );
    Ok(())
}

pub(crate) struct TraceLink<L> {
    pub(crate) link: L,
    pub(crate) enabled: bool,
}
impl<L: CanLink> CanLink for TraceLink<L> {
    fn send(&mut self, frame: &CanFrame) -> Result<()> {
        if self.enabled {
            eprintln!("CAN TX {:08X}: {:02x?}", frame.id, frame.data);
        }
        self.link.send(frame)
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>> {
        let frame = self.link.receive(timeout)?;
        if self.enabled
            && let Some(frame) = &frame
        {
            eprintln!("CAN RX {:08X}: {:02x?}", frame.id, frame.data);
        }
        Ok(frame)
    }
}

pub(crate) fn read_environment<L: MessageLink>(
    client: &mut UdsClient<L>,
    raw: &[u8],
) -> Result<Vec<serde_json::Value>> {
    let read_identity = |client: &mut UdsClient<L>, did| match client.read_did(did) {
        Ok(value) => Ok(vcds_cli::gateway::identification_text(&value).map(str::to_owned)),
        Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => Ok(None),
        Err(error) => Err(error),
    };
    let Some(asam) = read_identity(client, 0xf19e)? else {
        return Ok(Vec::new());
    };
    let Some(version) = read_identity(client, 0xf1a2)? else {
        return Ok(Vec::new());
    };
    Ok(vcds_cli::freeze_frame::decode(&asam, &version, raw))
}

fn gateway<L: MessageLink>(client: &mut UdsClient<L>) -> Result<()> {
    use vcds_cli::gateway::{compare_tables, identification_text, read_inventory};
    let report = read_inventory(client)?;
    for field in report.identity.iter().chain(&report.tables) {
        if let Some(bytes) = &field.value {
            println!(
                "{:04X} {} ({} bytes): {bytes:02x?}",
                field.did,
                field.label,
                bytes.len()
            );
            if report.identity.iter().any(|id| id.did == field.did)
                && let Some(text) = identification_text(bytes)
            {
                println!("     {text}");
            }
        } else {
            println!("{:04X} {}: not available (NRC31)", field.did, field.label);
        }
    }
    if let (Some(present), Some(configured)) = (report.table(0x2a26), report.table(0x04a3)) {
        match compare_tables(present, configured) {
            Ok(differences) => {
                println!(
                    "{} differing byte position(s) between present/configured tables:",
                    differences.len()
                );
                for difference in differences {
                    println!(
                        "  byte[{}]: configured-only mask={:02X}, present-only mask={:02X}",
                        difference.byte_offset,
                        difference.configured_only_mask,
                        difference.present_only_mask
                    );
                }
            }
            Err(error) => println!("Raw table comparison unavailable: {error}"),
        }
    }
    if report.identity.iter().any(|field| {
        field.did == 0xf19e
            && field.value.as_deref().and_then(identification_text) == Some("EV_GatewVW526UDS")
    }) && let (Some(present), Some(configured), Some(addresses)) = (
        report.table(0x2a26),
        report.table(0x04a3),
        report.table(0x2a2a),
    ) {
        match vcds_cli::gateway::decode_vw526(present, configured, addresses, report.table(0x2a29))
        {
            Ok(modules) => {
                println!("VW526 installation list:");
                for module in modules {
                    println!(
                        "  {} present={} configured={} protocol={:?}",
                        module.address, module.present, module.configured, module.protocol_code
                    );
                }
            }
            Err(error) => println!("VW526 installation list unavailable: {error}"),
        }
    } else {
        println!(
            "Raw bitmap positions are not module addresses without the matching ECU slot table."
        );
    }
    Ok(())
}

fn label_connect<L: MessageLink>(
    client: &mut UdsClient<L>,
    labels: &vcds_cli::labels::TextLabels,
) -> Result<()> {
    let raw_part = client.read_did(0xf187)?;
    // A successful read with an unrecognised string is a local decoding limit,
    // not a transport failure; report it normally so adapter cleanup still runs.
    println!("F187 ECU part number (raw): {raw_part:02x?}");
    let Some(part) = vcds_cli::gateway::identification_text(&raw_part) else {
        println!("Label match unavailable: non-text ECU part number.");
        return Ok(());
    };
    println!("ECU part number: {part}");
    println!("Text label source: {}", labels.source.display());
    println!(
        "{} exact rules; {} unsupported lines",
        labels.redirects.len(),
        labels.unsupported_lines
    );
    let matches = match labels.matching(part) {
        Ok(matches) => matches,
        Err(error) => {
            println!("Label match unavailable: {error}");
            return Ok(());
        }
    };
    if matches.is_empty() {
        println!("No exact label match. No fallback to another ECU.");
        return Ok(());
    }
    let first = matches[0];
    if matches
        .iter()
        .any(|rule| !rule.target.eq_ignore_ascii_case(&first.target))
    {
        println!("Ambiguous exact label matches; no label selected:");
        for rule in matches {
            println!("  line {}: {}", rule.line, rule.target);
        }
        return Ok(());
    }
    println!(
        "Exact label match at line {}: {} -> {}",
        first.line, part, first.target
    );
    println!(
        "Routing matched only. Target file was not loaded; measurement/DTC decoding is not established by a REDIRECT rule."
    );
    Ok(())
}

pub(crate) fn print_descriptions<L: MessageLink>(
    client: &mut UdsClient<L>,
    options: &crate::cli::DatabaseOptions,
    codes: &[u32],
) -> Result<()> {
    for (code, label) in crate::database::describe(client, options, codes)? {
        println!("  {code:06X}: {label}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Command};
    use clap::Parser;

    #[test]
    fn hardware_defaults_resolve_without_usb_access() {
        for (args, expected) in [
            (vec!["read-dtc"], (0x7e0, 0x7e8)),
            (vec!["read-dtc", "--ecu", "abs"], (0x713, 0x77d)),
            (
                vec!["read-dtc", "--tx-id", "701", "--rx-id", "702"],
                (0x701, 0x702),
            ),
        ] {
            let cli = Cli::try_parse_from(std::iter::once("vcds-cli").chain(args)).unwrap();
            let Some(Command::ReadDtc { options, .. }) = cli.command else {
                panic!()
            };
            assert!(!options.demo);
            let config = validate(&options).unwrap();
            assert_eq!((config.tx_id, config.rx_id), expected);
            assert_eq!(options.can_timing_selector.unwrap_or(0), 0);
        }
    }
}
