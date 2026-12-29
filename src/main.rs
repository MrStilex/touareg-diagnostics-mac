mod autoscan;
mod clear_dtc;
mod cli;
mod database;
mod diagnostics;
mod ftdi;
mod monitor;
mod obd_cli;
#[cfg(target_os = "macos")]
mod reference_menu;
mod test_adapter;
#[cfg(target_os = "macos")]
mod touareg_menu;
mod transport;
mod usb;
mod vcds_lookup;
#[cfg(target_os = "macos")]
mod vcds_lookup_menu;

use crate::cli::{Cli, Command, QueryKind, QueryOptions};
use anyhow::{Result, ensure};
use clap::Parser;
use vcds_cli::{
    can::CanFrame,
    client,
    commands::{CATALOG, Reply, Request},
    hc, uart,
};

fn main() -> Result<()> {
    let mut cli = Cli::parse();
    set_default_targets(&mut cli);
    explicit_database_for_synthetic(&mut cli);
    validate_mode(&cli)?;
    ensure!(
        cli.test_adapter.is_none()
            && !matches!(cli.command, Some(Command::AutoScan { live: true, .. })),
        "Публичная сборка работает офлайн. Для Auto-Scan используйте --demo."
    );
    #[cfg(target_os = "macos")]
    if matches!(cli.command, Some(Command::TouaregMenu)) {
        ensure!(
            cli.test_adapter.is_none() && cli.device.is_none(),
            "меню открывает только локальные данные"
        );
        return touareg_menu::run();
    }
    if let Some(Command::AutoScan {
        report,
        demo,
        live,
        module,
        details,
        trace,
    }) = &cli.command
    {
        ensure!(
            cli.test_adapter.is_none(),
            "use auto-scan --demo for simulation"
        );
        ensure!(
            *live || cli.device.is_none(),
            "--device requires auto-scan --live"
        );
        return autoscan::run(
            report,
            *demo,
            *live,
            cli.device.as_ref(),
            module,
            *details,
            *trace,
        );
    }
    if let Some(command) = &cli.command
        && is_offline(command)
    {
        ensure!(
            cli.device.is_none() && cli.test_adapter.is_none(),
            "device selection is not used by offline commands"
        );
        return offline(command);
    }
    if run_demo_or_validate(&cli)? {
        return Ok(());
    }
    ensure!(
        cli.list_devices || matches!(cli.command, Some(Command::List)),
        "Публичная сборка работает офлайн. Подключение к машине отключено."
    );
    ensure!(cli.device.is_none(), "device selection is not used by list");
    usb::print_devices(&usb::list_devices()?);
    Ok(())
}

// The original dispatch is kept for reference, outside the public entry point.
#[allow(dead_code)]
fn original_adapter_dispatch(cli: Cli) -> Result<()> {
    if let Some(address) = cli.test_adapter {
        return test_adapter::run(address, cli.command.as_ref());
    }
    let devices = usb::list_devices()?;
    let device = usb::select_device(&devices, cli.device)?;
    eprintln!("Selected USB adapter: {device}");
    let handle = device.open()?;
    match cli.command {
        #[cfg(target_os = "macos")]
        Some(Command::TouaregMenu) => unreachable!("menu handled before USB selection"),
        Some(Command::Monitor(options)) => {
            monitor::hardware(&handle, &options.sensors, Some(&options))?;
        }
        Some(Command::Sensors(options)) => monitor::hardware(&handle, &options, None)?,
        Some(Command::Diagnose(options)) => obd_cli::hardware(&handle, &options, true)?,
        Some(Command::VehicleInfo(options)) => obd_cli::hardware(&handle, &options, false)?,
        Some(Command::AdapterVersion { timeout_ms, trace }) => query(
            &handle,
            &[Request::Version],
            &QueryOptions {
                baud: 115_200,
                timeout_ms,
                trace,
            },
        )?,
        Some(Command::EcuInfo { options, did }) => {
            diagnostics::hardware(&handle, &options, diagnostics::Operation::Info(&did))?;
        }
        Some(Command::ReadDtc {
            options,
            status_mask,
            count_only,
        }) => diagnostics::hardware(
            &handle,
            &options,
            diagnostics::Operation::Dtcs(status_mask, count_only),
        )?,
        Some(Command::ClearDtc { options, report }) => diagnostics::hardware(
            &handle,
            &options,
            diagnostics::Operation::Clear(report.as_deref()),
        )?,
        Some(Command::DtcDetail {
            options,
            dtc,
            kind,
            record,
        }) => {
            diagnostics::hardware(
                &handle,
                &options,
                diagnostics::Operation::Detail(kind.into(), dtc, record),
            )?;
        }
        Some(Command::GatewayList(options)) => {
            diagnostics::hardware(&handle, &options, diagnostics::Operation::Gateway)?;
        }
        Some(Command::LabelConnect { options, file }) => {
            let labels = vcds_cli::labels::TextLabels::load(&file)?;
            diagnostics::hardware(&handle, &options, diagnostics::Operation::Labels(&labels))?;
        }
        Some(Command::AdapterInfo(options)) => {
            query(&handle, &[Request::Version, Request::Identity], &options)?;
        }
        Some(Command::Query { kind, options }) => {
            let request = match kind {
                QueryKind::Version => Request::Version,
                QueryKind::Identity => Request::Identity,
                QueryKind::KlineTest => Request::KLineTest,
                QueryKind::KMode => Request::KMode,
                QueryKind::BootState => Request::ReadBoot,
                QueryKind::Counter => Request::Counter,
                QueryKind::AlternateCounter => Request::AlternateCounter,
            };
            query(&handle, &[request], &options)?;
        }
        _ => {
            inspect_adapter(&handle, cli.probe_ftdi, cli.probe_ftdi_bulk)?;
        }
    }
    Ok(())
}

fn inspect_adapter(handle: &nusb::Device, probe: bool, bulk: bool) -> Result<()> {
    transport::print_descriptors(handle)?;
    if probe {
        ftdi::probe(handle)?;
    }
    if bulk {
        ftdi::probe_bulk(handle)?;
    }
    Ok(())
}

fn validate_mode(cli: &Cli) -> Result<()> {
    match &cli.command {
        Some(Command::Monitor(options)) => {
            monitor::Plan::build(&options.sensors, Some(options))?;
        }
        Some(Command::Sensors(options)) => {
            monitor::Plan::build(options, None)?;
        }
        _ => {}
    }
    ensure!(
        cli.test_adapter.is_none() || !(cli.list_devices || cli.probe_ftdi || cli.probe_ftdi_bulk),
        "test adapter cannot be combined with USB probe/list flags"
    );
    ensure!(
        cli.command.is_none() || !(cli.list_devices || cli.probe_ftdi || cli.probe_ftdi_bulk),
        "use either a subcommand or legacy probe/list flags, not both"
    );
    Ok(())
}

fn set_default_targets(cli: &mut Cli) {
    if let Some(Command::GatewayList(options)) = &mut cli.command
        && options.ecu.is_none()
        && options.tx_id.is_none()
        && options.rx_id.is_none()
    {
        options.ecu = Some(crate::cli::EcuTarget::Gateway);
    }
}

fn is_offline(command: &Command) -> bool {
    matches!(
        command,
        Command::Commands
            | Command::Encode { .. }
            | Command::Decode { .. }
            | Command::DecodeVersion { .. }
            | Command::EncodeCan { .. }
    )
}

fn hex(value: &str) -> Result<Vec<u8>> {
    cli::parse_hex(value).map_err(anyhow::Error::msg)
}

fn offline(command: &Command) -> Result<()> {
    match command {
        Command::Commands => {
            for (opcode, name, detail) in CATALOG {
                println!("{opcode:02X}  {name:<24} {detail}");
            }
        }
        Command::Encode { hex: value } => {
            println!("HC request: {:02x?}", hc::encode_request(&hex(value)?)?);
        }
        Command::Decode { hex: value } => {
            println!("HC payload: {:02x?}", hc::decode_frame(&hex(value)?)?);
        }
        Command::DecodeVersion { hex: value } => {
            print_reply(&Reply::Version(hc::decode_version_frame(&hex(value)?)?));
        }
        Command::EncodeCan {
            id,
            extended,
            data,
            counter,
            state,
        } => {
            let state: [u8; 16] = hex(state)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("CAN state must be 16 bytes"))?;
            let frame = CanFrame {
                id: *id,
                extended: *extended,
                data: if data.is_empty() { vec![] } else { hex(data)? },
            };
            println!(
                "HC CAN request: {:02x?}",
                frame.request(*counter, &state)?.frame()?
            );
        }
        _ => anyhow::bail!("not an offline command"),
    }
    Ok(())
}

fn print_reply(reply: &Reply) {
    match reply {
        Reply::Version(version) => {
            println!("Adapter version (raw): 0x{:04X}", version.raw);
            if version.type_code.is_ascii_graphic() {
                println!(
                    "Adapter type byte: 0x{:02X} ('{}')",
                    version.type_code,
                    char::from(version.type_code)
                );
            } else {
                println!("Adapter type byte: 0x{:02X}", version.type_code);
            }
            if !version.extra.is_empty() {
                println!("Additional payload: {:02x?}", version.extra);
            }
        }
        Reply::Identity(bytes) => println!("Adapter identity (raw): {bytes:02x?}"),
        Reply::KLines { k1, k2 } => println!("K1: {k1:?}\nK2: {k2:?}"),
        Reply::Boot(value) => println!("Boot state (raw): 0x{value:02X}"),
        Reply::Counter(value) => println!("Counter (raw): {value} (0x{value:08X})"),
        _ => println!("{reply:?}"),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn query(device: &nusb::Device, requests: &[Request], options: &QueryOptions) -> Result<()> {
    println!(
        "HC query: {} baud, 8N1; response deadline {} ms.",
        options.baud, options.timeout_ms
    );
    let mut uart = uart::FtdiUart::open_at_baud(device, options.trace, options.baud)?;
    let result: Result<()> = (|| {
        let mut client = client::AdapterClient::new(&mut uart);
        use anyhow::Context as _;
        for request in requests {
            let reply = client
                .command(
                    request,
                    std::time::Duration::from_millis(options.timeout_ms),
                )
                .with_context(|| {
                    format!("HC request {request:?} after USB interface and FTDI setup")
                })?;
            print_reply(&reply);
        }
        Ok(())
    })();
    let release = uart.close();
    match (result, release) {
        (Err(original), Err(release_error)) => {
            Err(original.context(format!("USB release also failed: {release_error:#}")))
        }
        (operation, release) => operation.and(release),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn query(_: &nusb::Device, _: &[Request], _: &QueryOptions) -> Result<()> {
    anyhow::bail!("hardware queries currently support Linux only")
}

fn run_demo_or_validate(cli: &Cli) -> Result<bool> {
    match &cli.command {
        Some(Command::VehicleInfo(options) | Command::Diagnose(options)) if options.demo => {
            ensure!(
                cli.device.is_none() && cli.test_adapter.is_none(),
                "adapter selection cannot be used with --demo"
            );
            obd_cli::demo(options, matches!(cli.command, Some(Command::Diagnose(_))))?;
            return Ok(true);
        }
        Some(Command::EcuInfo { options, did }) => {
            diagnostics::validate(options)?;
            if options.demo {
                ensure!(
                    cli.device.is_none() && cli.test_adapter.is_none(),
                    "adapter selection cannot be used with --demo"
                );
                diagnostics::demo(options, diagnostics::Operation::Info(did))?;
                return Ok(true);
            }
        }
        Some(Command::ReadDtc {
            options,
            status_mask,
            count_only,
        }) => {
            ensure!(*status_mask != 0, "DTC status mask must be nonzero");
            diagnostics::validate(options)?;
            if options.demo {
                ensure!(
                    cli.device.is_none() && cli.test_adapter.is_none(),
                    "adapter selection cannot be used with --demo"
                );
                diagnostics::demo(
                    options,
                    diagnostics::Operation::Dtcs(*status_mask, *count_only),
                )?;
                return Ok(true);
            }
        }
        Some(Command::ClearDtc { options, report }) => {
            ensure!(
                options.ecu.is_some() || options.tx_id.is_some(),
                "clear-dtc requires an explicit --ecu or --tx-id/--rx-id pair"
            );
            diagnostics::validate(options)?;
            if options.demo {
                ensure!(
                    cli.device.is_none() && cli.test_adapter.is_none(),
                    "adapter selection cannot be used with --demo"
                );
                diagnostics::demo(options, diagnostics::Operation::Clear(report.as_deref()))?;
                return Ok(true);
            }
        }
        Some(Command::DtcDetail {
            options,
            dtc,
            kind,
            record,
        }) => {
            diagnostics::validate(options)?;
            vcds_cli::uds::dtc_detail_request((*kind).into(), *dtc, *record)?;
            if options.demo {
                ensure!(
                    cli.device.is_none() && cli.test_adapter.is_none(),
                    "adapter selection cannot be used with --demo"
                );
                diagnostics::demo(
                    options,
                    diagnostics::Operation::Detail((*kind).into(), *dtc, *record),
                )?;
                return Ok(true);
            }
        }
        Some(Command::GatewayList(options)) => {
            diagnostics::validate(options)?;
            if options.demo {
                ensure!(
                    cli.device.is_none() && cli.test_adapter.is_none(),
                    "adapter selection cannot be used with --demo"
                );
                diagnostics::demo(options, diagnostics::Operation::Gateway)?;
                return Ok(true);
            }
        }
        Some(Command::LabelConnect { options, file }) => {
            diagnostics::validate(options)?;
            let labels = vcds_cli::labels::TextLabels::load(file)?;
            if options.demo {
                ensure!(
                    cli.device.is_none() && cli.test_adapter.is_none(),
                    "adapter selection cannot be used with --demo"
                );
                diagnostics::demo(options, diagnostics::Operation::Labels(&labels))?;
                return Ok(true);
            }
        }
        _ => {}
    }
    Ok(false)
}

// Keep demo/mock output independent of whichever private catalog happens to be installed.
fn explicit_database_for_synthetic(cli: &mut Cli) {
    let mock = cli.test_adapter.is_some();
    let selected = match cli.command.as_mut() {
        Some(Command::Monitor(options)) => Some((&mut options.sensors.ecu.database, mock)),
        Some(Command::Sensors(options)) => Some((&mut options.ecu.database, mock)),
        Some(
            Command::ReadDtc { options, .. }
            | Command::DtcDetail { options, .. }
            | Command::ClearDtc { options, .. }
            | Command::EcuInfo { options, .. }
            | Command::LabelConnect { options, .. }
            | Command::GatewayList(options),
        ) => Some((&mut options.database, mock || options.demo)),
        _ => None,
    };
    if let Some((options, synthetic)) = selected
        && synthetic
        && options.database.is_none()
    {
        options.no_database = true;
    }
}
