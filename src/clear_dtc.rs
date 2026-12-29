//! Explicit whole-ECU clearing with durable pre-clear evidence and post-read verification.
use crate::cli::EcuOptions;
use anyhow::{Context, Result};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use vcds_cli::uds::{DtcDetailKind, DtcReport, MessageLink, NegativeResponse, UdsClient};

fn save(file: &mut File, message: &str) -> Result<()> {
    writeln!(file, "{message}")?;
    file.sync_all().context("persist clear-dtc report")
}

fn report_dtcs(file: &mut File, phase: &str, report: &DtcReport) -> Result<()> {
    let mut raw = vec![0x59, 2, report.status_availability];
    for dtc in &report.records {
        raw.extend_from_slice(&dtc.code.to_be_bytes()[1..]);
        raw.push(dtc.status);
    }
    save(
        file,
        &format!("{phase} request=19 02 ff response={raw:02x?}"),
    )
}

pub fn run<L: MessageLink>(
    client: &mut UdsClient<L>,
    options: &EcuOptions,
    path: Option<&Path>,
) -> Result<()> {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let default = std::path::PathBuf::from(format!("target/reports/clear-dtc-{timestamp}.txt"));
    let path = path.unwrap_or(&default);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("create new report {}; no clear sent", path.display()))?;
    println!("Отчёт очистки: {}", path.display());
    save(
        &mut file,
        &format!(
            "unix_ns={timestamp} options={options:?}\nScope: all DTCs of selected ECU; no coding/adaptation reset"
        ),
    )?;
    // F187 must succeed, confirming identity through a read before any clear.
    let identity = client
        .read_did(0xf187)
        .context("identify ECU before clear; no clear sent")?;
    save(&mut file, &format!("F187={identity:02x?}"))?;
    let before = client
        .read_dtcs(0xff)
        .context("read before clear; no clear sent")?;
    report_dtcs(&mut file, "before", &before)?;
    for dtc in &before.records {
        if dtc.status & before.status_availability & 0xaf == 0 {
            continue;
        }
        for kind in [DtcDetailKind::Snapshot, DtcDetailKind::Extended] {
            match client.read_dtc_detail(kind, dtc.code, 0xff) {
                Ok(detail) => save(
                    &mut file,
                    &format!(
                        "before {kind:?} {:06X}: {:02x?}",
                        dtc.code, detail.raw_response
                    ),
                )?,
                Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => save(
                    &mut file,
                    &format!("before {kind:?} {:06X}: {error:#}", dtc.code),
                )?,
                Err(error) => return Err(error.context("archive details failed; no clear sent")),
            }
        }
    }
    save(
        &mut file,
        "clear-intent request=14 ff ff ff; result unknown until ECU response",
    )?;
    if let Err(error) = client.clear_dtcs() {
        let state = if error.downcast_ref::<NegativeResponse>().is_some() {
            "rejected"
        } else {
            "unknown; do not retry blindly"
        };
        let message = format!("clear {state}: {error:#}");
        if let Err(log_error) = save(&mut file, &message) {
            return Err(error.context(format!("{message}; report update failed: {log_error:#}")));
        }
        return Err(error.context(message));
    }
    save(
        &mut file,
        "clear confirmed: response=54; verification pending",
    )
    .context("ECU confirmed clear, but report update failed")?;
    println!("Блок подтвердил очистку. Проверяем состояние…");
    let after = match client.read_dtcs(0xff) {
        Ok(report) => report,
        Err(error) => {
            let message = format!("clear confirmed; verification failed: {error:#}");
            let log = save(&mut file, &message);
            return Err(error.context(format!("{message}; report update: {log:?}")));
        }
    };
    report_dtcs(&mut file, "after", &after)
        .context("clear confirmed; failed to save verification")?;
    let failures = after
        .records
        .iter()
        .filter(|d| d.status & after.status_availability & 0xaf != 0)
        .count();
    println!(
        "После очистки: {} записей, {failures} с признаками сбоя/истории. Незавершённые тесты не считаются неисправностями.",
        after.records.len()
    );
    for dtc in &after.records {
        println!(
            "{:06X} status={:02X}: {}",
            dtc.code,
            dtc.status,
            dtc.status_names().join(", ")
        );
    }
    let codes: Vec<_> = after.records.iter().map(|r| r.code).collect();
    crate::diagnostics::print_descriptions(client, &options.database, &codes)
        .context("clear confirmed and verified; catalog identification failed")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::{cell::RefCell, collections::VecDeque, rc::Rc, time::Duration};

    struct Peer {
        replies: VecDeque<Vec<u8>>,
        sent: Rc<RefCell<Vec<Vec<u8>>>>,
    }
    impl MessageLink for Peer {
        fn send_message(&mut self, payload: &[u8], _: Duration) -> Result<()> {
            self.sent.borrow_mut().push(payload.to_vec());
            Ok(())
        }
        fn receive_message(&mut self, _: Duration, _: Duration) -> Result<Vec<u8>> {
            self.replies
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("lost connection"))
        }
    }

    #[test]
    fn archive_failure_unknown_clear_and_failed_verification_are_distinct() {
        let cli = crate::cli::Cli::parse_from(["vcds-cli", "clear-dtc", "--ecu", "gateway"]);
        let Some(crate::cli::Command::ClearDtc { options, .. }) = cli.command else {
            panic!()
        };
        let cases = [
            (
                vec![
                    vec![0x62, 0xf1, 0x87, b'A'],
                    vec![0x59, 2, 0xff, 0, 1, 2, 9],
                ],
                false,
                "archive details failed",
            ),
            (
                vec![vec![0x62, 0xf1, 0x87, b'A'], vec![0x59, 2, 0xff]],
                true,
                "clear unknown",
            ),
            (
                vec![
                    vec![0x62, 0xf1, 0x87, b'A'],
                    vec![0x59, 2, 0xff],
                    vec![0x54],
                ],
                true,
                "clear confirmed; verification failed",
            ),
            (
                vec![
                    vec![0x62, 0xf1, 0x87, b'A'],
                    vec![0x59, 2, 0xff],
                    vec![0x7f, 0x14, 0x22],
                ],
                true,
                "clear rejected",
            ),
        ];
        for (replies, clear_sent, expected) in cases {
            let sent = Rc::new(RefCell::new(vec![]));
            let mut client = UdsClient::new(
                Peer {
                    replies: replies.into(),
                    sent: sent.clone(),
                },
                vcds_cli::uds::Timing::default(),
            )
            .unwrap();
            let path = std::env::temp_dir().join(format!(
                "vcds-clear-unit-{}-{}.txt",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let error = run(&mut client, &options, Some(&path)).unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            assert_eq!(
                sent.borrow().iter().filter(|p| p[0] == 0x14).count(),
                usize::from(clear_sent)
            );
            let report = std::fs::read_to_string(&path).unwrap();
            if clear_sent {
                assert!(report.contains(expected));
            }
            std::fs::remove_file(path).unwrap();
        }
    }
}
