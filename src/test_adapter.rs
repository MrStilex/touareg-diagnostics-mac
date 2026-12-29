//! Local fixture adapter transport; UART HC bytes are identical to the USB path.
use crate::{
    cli::Command,
    diagnostics::{self, Operation},
};
use anyhow::{Result, bail, ensure};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};
use vcds_cli::{
    client::{AdapterClient, ByteTransport},
    commands::Request,
};

struct TcpTransport(TcpStream);
impl ByteTransport for TcpTransport {
    fn write(&mut self, data: &[u8]) -> Result<()> {
        self.0.write_all(data)?;
        Ok(())
    }
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        self.0
            .set_read_timeout(Some(timeout.max(Duration::from_micros(1))))?;
        let mut buffer = vec![0; 4096];
        match self.0.read(&mut buffer) {
            Ok(0) => bail!("test adapter disconnected"),
            Ok(size) => {
                buffer.truncate(size);
                Ok(buffer)
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(vec![])
            }
            Err(error) => Err(error.into()),
        }
    }
}

pub fn run(address: SocketAddr, command: Option<&Command>) -> Result<()> {
    ensure!(
        address.ip().is_loopback(),
        "test adapter must use a loopback address"
    );
    let command = command
        .ok_or_else(|| anyhow::anyhow!("--test-adapter requires a diagnostic subcommand"))?;
    ensure!(
        matches!(
            command,
            Command::Monitor(_)
                | Command::Sensors(_)
                | Command::ClearDtc { .. }
                | Command::EcuInfo { .. }
                | Command::ReadDtc { .. }
                | Command::DtcDetail { .. }
                | Command::GatewayList(_)
                | Command::LabelConnect { .. }
                | Command::Diagnose(_)
                | Command::VehicleInfo(_)
                | Command::AdapterVersion { .. }
                | Command::AdapterInfo(_)
        ),
        "command is not supported by the fixture adapter"
    );
    eprintln!("TEST ADAPTER {address} — recorded CAN fixtures over HC/TCP.");
    let stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut transport = TcpTransport(stream);
    let (options, operation) = match command {
        Command::Monitor(options) => {
            return crate::monitor::transport(
                &mut transport,
                &options.sensors,
                Some(options),
                true,
            );
        }
        Command::Sensors(options) => {
            return crate::monitor::transport(&mut transport, options, None, true);
        }
        Command::ClearDtc { options, report } => (options, Operation::Clear(report.as_deref())),
        Command::EcuInfo { options, did } => (options, Operation::Info(did)),
        Command::ReadDtc {
            options,
            status_mask,
            count_only,
        } => (options, Operation::Dtcs(*status_mask, *count_only)),
        Command::DtcDetail {
            options,
            kind,
            dtc,
            record,
        } => (options, Operation::Detail((*kind).into(), *dtc, *record)),
        Command::GatewayList(options) => (options, Operation::Gateway),
        Command::LabelConnect { options, file } => {
            let labels = vcds_cli::labels::TextLabels::load(file)?;
            let config = diagnostics::validate(options)?;
            return diagnostics::with_can_transport(
                &mut transport,
                options.can_timing_selector.unwrap_or(0),
                |adapter| diagnostics::run(adapter, config, options, Operation::Labels(&labels)),
            );
        }
        Command::Diagnose(options) | Command::VehicleInfo(options) => {
            return crate::obd_cli::transport(
                &mut transport,
                options,
                matches!(command, Command::Diagnose(_)),
            );
        }
        Command::AdapterVersion { timeout_ms, .. } => {
            crate::print_reply(
                &AdapterClient::new(&mut transport)
                    .command(&Request::Version, Duration::from_millis(*timeout_ms))?,
            );
            return Ok(());
        }
        Command::AdapterInfo(options) => {
            let mut adapter = AdapterClient::new(&mut transport);
            for request in [Request::Version, Request::Identity] {
                crate::print_reply(
                    &adapter.command(&request, Duration::from_millis(options.timeout_ms))?,
                );
            }
            return Ok(());
        }
        _ => unreachable!("validated command"),
    };
    let config = diagnostics::validate(options)?;
    diagnostics::with_can_transport(
        &mut transport,
        options.can_timing_selector.unwrap_or(0),
        |adapter| diagnostics::run(adapter, config, options, operation),
    )
}
