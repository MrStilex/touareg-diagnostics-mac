//! Model-independent OBD bootstrap and automatic VAG protocol selection.
use crate::{
    cli::{ObdCanFormat, ObdOptions},
    diagnostics::TraceLink,
};
use anyhow::Result;
use std::{collections::BTreeSet, time::Duration};
use vcds_cli::{
    auto_diag::{self, Identification},
    isotp::{CanLink, IsoTp, SystemClock},
    obd::{self, Addressing, NegativeResponse, Responder},
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn hardware(device: &nusb::Device, options: &ObdOptions, diagnose: bool) -> Result<()> {
    let mut uart = vcds_cli::uart::FtdiUart::open(device, options.trace)?;
    let result = transport(&mut uart, options, diagnose);
    let release = uart.close();
    result.and(release)
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn hardware(_: &nusb::Device, _: &ObdOptions, _: bool) -> Result<()> {
    anyhow::bail!("live OBD diagnostics require macOS or Linux")
}
/// Both USB and the HC/TCP mock use this profile selection path.
pub(crate) fn transport<T: vcds_cli::client::ByteTransport>(
    transport: &mut T,
    options: &ObdOptions,
    diagnose: bool,
) -> Result<()> {
    select_profile(options.can_timing_selector, options.trace, |selector| {
        let mut found = false;
        crate::diagnostics::with_can_transport(transport, selector, |adapter| {
            found = run(adapter, options, diagnose, selector)?;
            Ok(())
        })?;
        Ok(found)
    })
}

fn select_profile(
    explicit: Option<u8>,
    trace: bool,
    mut probe: impl FnMut(u8) -> Result<bool>,
) -> Result<()> {
    let profiles = explicit.map_or_else(|| vec![0, 1], |selector| vec![selector]);
    for selector in profiles {
        if trace {
            eprintln!("CAN profile probe: selector {selector}");
        }
        // Only a completed discovery with no positive responders permits fallback.
        // Setup, malformed responses and subsequent diagnostic errors propagate.
        if probe(selector)? {
            return Ok(());
        }
    }
    println!(
        "Автомобиль не ответил на CAN-опрос в проверенных профилях. Проверьте подключение и зажигание; K-line/DoIP автоматически пока не определяются."
    );
    Ok(())
}

pub fn demo(options: &ObdOptions, diagnose: bool) -> Result<()> {
    println!("SIMULATED OBD vehicle — fictional VIN/data; no USB or vehicle access.");
    run(
        vcds_cli::simulator::DemoObd::new(matches!(options.can_format, ObdCanFormat::Extended)),
        options,
        diagnose,
        options.can_timing_selector.unwrap_or(0),
    )
    .map(|_| ())
}

fn discover<L: CanLink>(
    link: &mut L,
    options: &ObdOptions,
    detailed: bool,
) -> Result<Vec<Responder>> {
    let formats: &[Addressing] = match options.can_format {
        ObdCanFormat::Auto => &[Addressing::Standard, Addressing::Extended],
        ObdCanFormat::Standard => &[Addressing::Standard],
        ObdCanFormat::Extended => &[Addressing::Extended],
    };
    for &format in formats {
        if detailed {
            println!(
                "OBD discovery: {format:?} CAN, functional TX={:X}",
                format.functional_id()
            );
        }
        let responders = obd::discover(
            link,
            &SystemClock::default(),
            format,
            Duration::from_millis(options.discovery_ms),
        )?;
        if !responders.is_empty() {
            return Ok(responders);
        }
    }
    Ok(vec![])
}

fn read_vin<L: CanLink>(
    link: &mut L,
    responder: &Responder,
    options: &ObdOptions,
    detailed: bool,
) -> Result<Option<String>> {
    let mut client = obd::Client::new(
        IsoTp::new(link, responder.route.config())?,
        Duration::from_millis(options.timeout_ms),
    )?;
    let response = match client.read_pid(9, 0) {
        Ok(response) => response,
        Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => {
            if detailed {
                println!("  Vehicle-info support unavailable: {error}");
            }
            return Ok(None);
        }
        Err(error)
            if !client.response_seen()
                && error
                    .downcast_ref::<vcds_cli::isotp::InitialResponseTimeout>()
                    .is_some() =>
        {
            if detailed {
                println!("  No mode09 support reply; support remains unknown.");
            }
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if detailed {
        println!("  09/00 raw response: {response:02x?}");
    }
    let pids = obd::supported_pids(9, 0, &response)?;
    if detailed {
        println!("  Mode09 supported PIDs01..20: {pids:02x?}");
    }
    if !pids.contains(&2) {
        if detailed {
            println!("  VIN not advertised by this responder.");
        }
        return Ok(None);
    }
    match client.read_pid(9, 2) {
        Ok(response) => {
            if detailed {
                println!("  09/02 raw response: {response:02x?}");
            }
            match obd::vin(&response) {
                Ok(vin) => Ok(Some(vin)),
                Err(error) => {
                    if detailed {
                        println!("  VIN could not be decoded: {error}");
                    }
                    Ok(None)
                }
            }
        }
        Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => {
            if detailed {
                println!("  VIN unavailable: {error}");
            }
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn print_identification(index: usize, identification: &Identification, trace: bool) {
    if trace {
        eprintln!("Selected diagnostic backend: {identification:?}");
    }
    let value = match identification {
        Identification::IsoTpReadDid { value } => Some(value.as_slice()),
        Identification::KwpTp20 { response, .. } => Some(&response[2..]),
        Identification::IsoTpUnavailable { .. } | Identification::KwpUnavailable { .. } => {
            println!("Блок {index}: связь установлена, идентификация недоступна.");
            None
        }
        Identification::Unconfirmed => {
            println!("Блок {index}: способ диагностики пока не подтверждён.");
            None
        }
    };
    if let Some(value) = value {
        if let Some(text) = vcds_cli::gateway::identification_text(value) {
            println!("Блок {index}: {text}");
        } else {
            println!("Блок {index}: идентификация получена, расшифровка пока недоступна.");
        }
    }
}

fn run<L: CanLink>(link: L, options: &ObdOptions, diagnose: bool, selector: u8) -> Result<bool> {
    let mut link = TraceLink {
        link,
        enabled: options.trace,
    };
    if diagnose {
        println!("Определяем подключение к автомобилю…");
    }
    let responders = discover(&mut link, options, !diagnose)?;
    if responders.is_empty() {
        return Ok(false);
    }
    if options.trace || !diagnose {
        println!(
            "CAN profile confirmed by OBD reply: selector {selector}; physical bitrate not calibrated"
        );
    }
    if diagnose {
        println!(
            "Связь установлена. Отвечающих блоков OBD: {}.",
            responders.len()
        );
    } else {
        println!(
            "{} OBD responder(s); these are not all installed VAG modules.",
            responders.len()
        );
        for r in &responders {
            println!(
                "OBD route: TX={:X} RX={:X} extended={}; response={:02x?}; mode01 PIDs01..20={:02x?}",
                r.route.tx_id, r.route.rx_id, r.route.extended, r.response, r.supported_pids
            );
        }
    }
    let mut vins = BTreeSet::new();
    for (index, responder) in responders.iter().enumerate() {
        if !diagnose {
            println!("Vehicle information from RX={:X}:", responder.route.rx_id);
        }
        if let Some(vin) = read_vin(&mut link, responder, options, !diagnose)? {
            let fresh = vins.insert(vin.clone());
            if !diagnose || fresh {
                println!("  VIN: {vin}");
            }
        }
        if diagnose {
            let identification = auto_diag::identify(
                &mut link,
                responder.route,
                Duration::from_millis(options.timeout_ms),
            )?;
            println!(
                "CAN: запрос {:X}, ответ {:X}",
                responder.route.tx_id, responder.route.rx_id
            );
            print_identification(index + 1, &identification, options.trace);
        }
    }
    if vins.len() > 1 {
        println!("Conflicting VINs across responders; no vehicle identity selected.");
    }
    if !diagnose {
        println!(
            "OBD response does not establish UDS support or identify ABS/body modules. Model/equipment decoding requires a matching database."
        );
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vcds_cli::can::CanFrame;
    #[test]
    fn profile_selection_stops_on_success_error_or_explicit_override() {
        for (explicit, succeeds, expected) in [
            (None, Some(0), vec![0]),
            (None, Some(1), vec![0, 1]),
            (None, None, vec![0, 1]),
            (Some(0), Some(1), vec![0]),
            (Some(1), Some(1), vec![1]),
        ] {
            let mut visited = vec![];
            select_profile(explicit, false, |selector| {
                visited.push(selector);
                Ok(Some(selector) == succeeds)
            })
            .unwrap();
            assert_eq!(visited, expected);
        }
        let mut visited = vec![];
        let error = select_profile(None, false, |selector| {
            visited.push(selector);
            anyhow::bail!("malformed HC response")
        })
        .unwrap_err();
        assert_eq!(visited, [0]);
        assert!(error.to_string().contains("malformed HC"));
    }

    struct Silent {
        pending: bool,
        sent_pending: bool,
    }
    impl CanLink for Silent {
        fn send(&mut self, _: &CanFrame) -> Result<()> {
            Ok(())
        }
        fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>> {
            if self.pending && !self.sent_pending {
                self.sent_pending = true;
                return Ok(Some(CanFrame {
                    id: 0x7e8,
                    extended: false,
                    data: vec![3, 0x7f, 9, 0x78],
                }));
            }
            std::thread::sleep(timeout);
            Ok(None)
        }
    }
    #[test]
    fn optional_mode09_silence_allows_diagnosis_but_pending_timeout_does_not() {
        let options = ObdOptions {
            demo: true,
            can_format: ObdCanFormat::Auto,
            can_timing_selector: None,
            discovery_ms: 5,
            timeout_ms: 5,
            trace: false,
        };
        let responder = Responder {
            route: obd::Route {
                tx_id: 0x7e0,
                rx_id: 0x7e8,
                extended: false,
            },
            response: vec![],
            supported_pids: vec![],
        };
        for pending in [false, true] {
            let mut link = Silent {
                pending,
                sent_pending: false,
            };
            let result = read_vin(&mut link, &responder, &options, false);
            if pending {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), None);
            }
        }
    }
}
