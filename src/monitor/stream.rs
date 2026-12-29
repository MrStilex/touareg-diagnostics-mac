use super::{Context, Plan, timing};
use crate::cli::MonitorOptions;
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    io::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use vcds_cli::{
    isotp::{CanLink, InitialResponseTimeout, IsoTp},
    obd,
    sensors::{Query, Sensor},
    uds::{MessageLink, UdsClient},
};

struct Capture<'a, L> {
    link: L,
    response: &'a RefCell<Option<Vec<u8>>>,
}
impl<L: MessageLink> MessageLink for Capture<'_, L> {
    fn send_message(&mut self, payload: &[u8], timeout: Duration) -> Result<()> {
        self.link.send_message(payload, timeout)
    }
    fn receive_message(&mut self, initial: Duration, timeout: Duration) -> Result<Vec<u8>> {
        let response = self.link.receive_message(initial, timeout)?;
        // Pending is intermediate, not the final response in the JSONL contract.
        if !(response.len() == 3 && response[0] == 0x7f && response[2] == 0x78) {
            *self.response.borrow_mut() = Some(response.clone());
        }
        Ok(response)
    }
}
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02X}").expect("string write");
        text
    })
}
struct Reading {
    status: &'static str,
    value: Value,
    raw: Option<Vec<u8>>,
    error: Option<Value>,
    fatal: Option<anyhow::Error>,
}
impl Reading {
    fn error(
        kind: &str,
        message: &str,
        raw: Option<Vec<u8>>,
        fatal: Option<anyhow::Error>,
    ) -> Self {
        Self {
            status: "error",
            value: Value::Null,
            raw,
            error: Some(json!({"kind":kind,"message":message})),
            fatal,
        }
    }
}
fn read<L: CanLink>(
    link: &mut L,
    context: &Context,
    sensor: &Sensor,
    options: &MonitorOptions,
) -> Reading {
    if let Query::Obd { pid } = sensor.query
        && !context.supported.contains(&pid)
    {
        return Reading::error(
            "unsupported",
            "PID не объявлен блоком; запрос не отправлен",
            None,
            None,
        );
    }
    let response = RefCell::new(None);
    let result = (|| {
        let capture = Capture {
            link: IsoTp::new(link, context.config.clone())?,
            response: &response,
        };
        match sensor.query {
            Query::Obd { pid } => Ok(obd::Client::new(
                capture,
                Duration::from_millis(options.sensors.ecu.timeout_ms),
            )?
            .read_pid(1, pid)?[2..]
                .to_vec()),
            Query::Uds { did } => UdsClient::new(capture, timing(&options.sensors))?.read_did(did),
        }
    })();
    let raw = response.into_inner();
    match result {
        Ok(data) => match &sensor.decoder {
            Some(decoder) => match decoder.decode(&data) {
                Ok(value) => Reading {
                    status: "ok",
                    value: json!(value),
                    raw,
                    error: None,
                    fatal: None,
                },
                Err(error) => Reading::error("decode-error", &error.to_string(), raw, None),
            },
            None => Reading {
                status: "raw",
                value: Value::Null,
                raw,
                error: None,
                fatal: None,
            },
        },
        Err(error) => {
            let nrc = error
                .downcast_ref::<vcds_cli::uds::NegativeResponse>()
                .map(|n| n.code)
                .or_else(|| {
                    error
                        .downcast_ref::<obd::NegativeResponse>()
                        .map(|n| n.code)
                });
            if let Some(nrc) = nrc {
                let mut reading =
                    Reading::error("negative-response", &error.to_string(), raw, None);
                reading.error.as_mut().unwrap()["nrc"] = json!(format!("{nrc:02X}"));
                reading
            } else {
                let kind = if error.downcast_ref::<InitialResponseTimeout>().is_some() {
                    "timeout"
                } else {
                    "transport-error"
                };
                Reading::error(kind, &format!("{error:#}"), raw, Some(error))
            }
        }
    }
}
struct Stream<'a> {
    context: &'a Context,
    plan: &'a Plan,
    started: Instant,
    session: String,
    sequence: u64,
}
impl Stream<'_> {
    fn emit(
        &mut self,
        out: &mut impl Write,
        sensor: &Sensor,
        reading: &Reading,
        start: Duration,
        duration: Duration,
    ) -> Result<()> {
        let mut row = json!({
            "schema_version":1,"type":"measurement","session_id":self.session,"sequence":self.sequence,
            "timestamp":time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339)?,
            "request_monotonic_ms":start.as_secs_f64()*1000.,"duration_ms":duration.as_secs_f64()*1000.,
            "ecu":self.context.ecu,"route":self.context.route,"request":sensor.query.metadata(),
            "parameter":sensor.parameter,"label":sensor.label,
            "catalog":self.plan.metadata(sensor),
            "origin":self.context.origin,"status":reading.status,"value":reading.value,
            "unit":sensor.decoder.as_ref().map(|d|&d.unit),
            "raw":{"request_hex":hex(&sensor.query.bytes()),"response_hex":reading.raw.as_deref().map(hex)}
        });
        if let Some(error) = &reading.error {
            row["error"] = error.clone();
        }
        writeln!(out, "{row}")?;
        out.flush()?;
        self.sequence += 1;
        Ok(())
    }
}
pub(super) fn run<L: CanLink>(
    link: &mut L,
    context: &Context,
    plan: &Plan,
    options: &MonitorOptions,
    stopped: &AtomicBool,
) -> Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut stream = Stream {
        context,
        plan,
        started: Instant::now(),
        session: format!(
            "{}-{}",
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ),
        sequence: 0,
    };
    let interval = Duration::from_millis(options.interval_ms);
    let mut cycles = 0;
    while !stopped.load(Ordering::Relaxed) {
        for sensor in &plan.entries {
            if stopped.load(Ordering::Relaxed) {
                return Ok(());
            }
            let start = stream.started.elapsed();
            let reading = read(link, context, sensor, options);
            let duration = stream.started.elapsed().saturating_sub(start);
            if let Err(error) = stream.emit(&mut out, sensor, &reading, start, duration) {
                // Preserve a transport failure even when the consumer closes simultaneously.
                if let Some(fatal) = reading.fatal {
                    return Err(fatal);
                }
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
                {
                    return Ok(());
                }
                return Err(error);
            }
            if let Some(error) = reading.fatal {
                return Err(error);
            }
        }
        cycles += 1;
        if options.count.is_some_and(|limit| cycles >= limit) {
            break;
        }
        // Stay on the original cadence and skip missed ticks instead of catching up.
        let remainder = u64::try_from(stream.started.elapsed().as_nanos() % interval.as_nanos())?;
        let deadline = Instant::now() + interval.saturating_sub(Duration::from_nanos(remainder));
        while !stopped.load(Ordering::Relaxed) && Instant::now() < deadline {
            std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50)),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use vcds_cli::can::CanFrame;
    struct Reply {
        payload: Option<Vec<u8>>,
        sends: usize,
    }
    impl CanLink for Reply {
        fn send(&mut self, _: &CanFrame) -> Result<()> {
            self.sends += 1;
            Ok(())
        }
        fn receive(&mut self, _: Duration) -> Result<Option<CanFrame>> {
            Ok(self.payload.take().map(|p| {
                let mut data = vec![u8::try_from(p.len()).unwrap()];
                data.extend(p);
                CanFrame {
                    id: 0x7e8,
                    extended: false,
                    data,
                }
            }))
        }
    }
    #[test]
    fn unsupported_is_not_sent_and_replies_keep_error_semantics() {
        let cli = crate::cli::Cli::parse_from(["vcds-cli", "monitor", "--values", "rpm"]);
        let Some(crate::cli::Command::Monitor(options)) = cli.command else {
            panic!()
        };
        let sensor = vcds_cli::sensors::obd_catalog().remove(0);
        let mut context = Context {
            config: obd::Route {
                tx_id: 0x7e0,
                rx_id: 0x7e8,
                extended: false,
            }
            .config(),
            supported: std::collections::BTreeSet::default(),
            ecu: Value::Null,
            route: Value::Null,
            origin: "synthetic",
        };
        let mut link = Reply {
            payload: None,
            sends: 0,
        };
        let result = read(&mut link, &context, &sensor, &options);
        assert_eq!(result.error.unwrap()["kind"], "unsupported");
        assert_eq!(link.sends, 0);
        context.supported.insert(0x0c);
        for (payload, kind, fatal) in [
            (vec![0x7f, 1, 0x31], "negative-response", false),
            (vec![0x41, 0x0c, 1], "decode-error", false),
            (vec![0x41, 0x05, 1], "transport-error", true),
        ] {
            let mut link = Reply {
                payload: Some(payload.clone()),
                sends: 0,
            };
            let result = read(&mut link, &context, &sensor, &options);
            assert_eq!(result.error.unwrap()["kind"], kind);
            assert_eq!(result.fatal.is_some(), fatal);
            assert!(result.value.is_null());
            assert_eq!(result.raw, Some(payload));
            assert_eq!(link.sends, 1);
        }
    }
}
