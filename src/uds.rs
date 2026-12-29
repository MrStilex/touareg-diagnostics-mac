//! Read-only UDS services: `ReadDataByIdentifier` (22) and `ReadDTCInformation` (19/02).
//! Explicit diagnostic sessions (10) and whole-ECU DTC clearing (14). No coding/flashing.

use crate::isotp::{CanLink, Clock, IsoTp, SystemClock};
use anyhow::{Context, Result, bail, ensure};
use std::{fmt, time::Duration};

pub trait MessageLink {
    fn send_message(&mut self, payload: &[u8], timeout: Duration) -> Result<()>;
    fn receive_message(&mut self, initial_timeout: Duration, timeout: Duration) -> Result<Vec<u8>>;
}
impl<L: CanLink, C: Clock> MessageLink for IsoTp<L, C> {
    fn send_message(&mut self, payload: &[u8], timeout: Duration) -> Result<()> {
        self.send(payload, timeout)
    }
    fn receive_message(&mut self, initial_timeout: Duration, timeout: Duration) -> Result<Vec<u8>> {
        self.receive_timed(initial_timeout, timeout)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegativeResponse {
    pub service: u8,
    pub code: u8,
}
impl fmt::Display for NegativeResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.code {
            0x11 => "service not supported",
            0x12 => "subfunction not supported",
            0x13 => "incorrect length/format",
            0x21 => "busy",
            0x22 => "conditions not correct",
            0x31 => "request out of range",
            0x33 => "security access denied",
            0x7e | 0x7f => "not supported in active session",
            _ => "ECU negative response",
        };
        write!(
            f,
            "UDS {:02X}: NRC {:02X} ({name})",
            self.service, self.code
        )
    }
}
impl std::error::Error for NegativeResponse {}

#[derive(Debug, Clone)]
pub struct Timing {
    pub total: Duration,
    pub p2: Duration,
    pub p2_star: Duration,
    pub max_pending: u16,
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            total: Duration::from_secs(10),
            p2: Duration::from_secs(1),
            p2_star: Duration::from_secs(5),
            max_pending: 64,
        }
    }
}

pub struct UdsClient<L, C = SystemClock> {
    link: L,
    clock: C,
    timing: Timing,
    healthy: bool,
}
impl<L: MessageLink> UdsClient<L> {
    pub fn new(link: L, timing: Timing) -> Result<Self> {
        Self::with_clock(link, timing, SystemClock::default())
    }
}
impl<L: MessageLink, C: Clock> UdsClient<L, C> {
    pub fn with_clock(link: L, timing: Timing, clock: C) -> Result<Self> {
        ensure!(
            !timing.total.is_zero() && !timing.p2.is_zero() && !timing.p2_star.is_zero(),
            "UDS timeouts must be nonzero"
        );
        Ok(Self {
            link,
            clock,
            timing,
            healthy: true,
        })
    }
    pub fn into_inner(self) -> L {
        self.link
    }
    /// Whether this client can start another exchange without reopening.
    pub fn can_exchange(&self) -> bool {
        self.healthy
    }

    fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>> {
        ensure!(
            self.healthy,
            "UDS transaction failed; reopen before another request"
        );
        let result = self.exchange_inner(request);
        if result
            .as_ref()
            .is_err_and(|e| e.downcast_ref::<NegativeResponse>().is_none())
        {
            self.healthy = false;
        }
        result
    }
    fn exchange_inner(&mut self, request: &[u8]) -> Result<Vec<u8>> {
        let deadline = self
            .clock
            .now()
            .checked_add(self.timing.total)
            .context("UDS deadline overflow")?;
        self.link.send_message(request, self.timing.total)?;
        let mut wait = self.timing.p2;
        let mut pending = 0;
        loop {
            let remaining = deadline.saturating_sub(self.clock.now());
            ensure!(!remaining.is_zero(), "UDS overall deadline expired");
            let response = match self.link.receive_message(wait.min(remaining), remaining) {
                Err(error)
                    if pending > 0
                        && error
                            .downcast_ref::<crate::isotp::InitialResponseTimeout>()
                            .is_some() =>
                {
                    bail!("UDS final response timed out after response-pending");
                }
                other => other?,
            };
            ensure!(self.clock.now() < deadline, "UDS overall deadline expired");
            ensure!(!response.is_empty(), "empty UDS response");
            if response[0] == 0x7f {
                ensure!(
                    response.len() == 3 && response[1] == request[0],
                    "malformed or mismatched UDS negative response"
                );
                if response[2] == 0x78 {
                    pending += 1;
                    ensure!(
                        pending <= u32::from(self.timing.max_pending),
                        "UDS response-pending limit exceeded"
                    );
                    wait = self.timing.p2_star;
                    continue;
                }
                return Err(NegativeResponse {
                    service: request[0],
                    code: response[2],
                }
                .into());
            }
            ensure!(
                response[0] == request[0] + 0x40,
                "unexpected UDS response SID {:02X}",
                response[0]
            );
            return Ok(response);
        }
    }

    /// Clear all DTCs in this ECU. Never retries a possibly completed write.
    pub fn clear_dtcs(&mut self) -> Result<()> {
        let response = self.exchange(&[0x14, 0xff, 0xff, 0xff])?;
        if response != [0x54] {
            self.healthy = false;
            bail!("invalid ClearDiagnosticInformation response: {response:02x?}");
        }
        Ok(())
    }

    pub fn read_did(&mut self, did: u16) -> Result<Vec<u8>> {
        let bytes = did.to_be_bytes();
        let response = self.exchange(&[0x22, bytes[0], bytes[1]])?;
        let result = parse_did(did, &response);
        if result.is_err() {
            self.healthy = false;
        }
        result
    }
    /// Read count and format without guessing an OEM DTC mapping.
    pub fn read_dtc_count(&mut self, status_mask: u8) -> Result<DtcCount> {
        ensure!(status_mask != 0, "DTC status mask must be nonzero");
        let response = self.exchange(&[0x19, 1, status_mask])?;
        let result = parse_dtc_count(&response);
        if result.is_err() {
            self.healthy = false;
        }
        result
    }
    pub fn read_dtcs(&mut self, status_mask: u8) -> Result<DtcReport> {
        ensure!(status_mask != 0, "DTC status mask must be nonzero");
        let response = self.exchange(&[0x19, 2, status_mask])?;
        let result = parse_dtcs(&response);
        if result.is_err() {
            self.healthy = false;
        }
        result
    }
    /// Read one DTC's snapshot or extended records. OEM payload stays lossless.
    pub fn read_dtc_detail(
        &mut self,
        kind: DtcDetailKind,
        code: u32,
        record: u8,
    ) -> Result<DtcDetail> {
        let request = dtc_detail_request(kind, code, record)?;
        let response = self.exchange(&request)?;
        let result = parse_dtc_detail(kind, code, record, &response);
        if result.is_err() {
            self.healthy = false;
        }
        result
    }

    /// Only default (01) and extended diagnostic (03) sessions are exposed.
    pub fn select_session(&mut self, session: u8) -> Result<()> {
        ensure!(
            matches!(session, 1 | 3),
            "only default/extended diagnostic sessions are supported"
        );
        let response = self.exchange(&[0x10, session])?;
        if response.len() < 6 || response[1] != session {
            self.healthy = false;
            bail!("invalid diagnostic-session response");
        }
        let p2 = u16::from_be_bytes([response[2], response[3]]);
        let p2_star = u16::from_be_bytes([response[4], response[5]]);
        if p2 == 0 || p2_star == 0 {
            self.healthy = false;
            bail!("ECU supplied zero session timeout");
        }
        // Small host margin for USB scheduling; overall deadline still caps all waits.
        self.timing.p2 = Duration::from_millis(u64::from(p2) + 50);
        self.timing.p2_star = Duration::from_millis(u64::from(p2_star) * 10 + 50);
        Ok(())
    }
}

pub fn parse_did(did: u16, response: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        response.len() >= 4 && response[0] == 0x62,
        "truncated or invalid ReadDataByIdentifier response"
    );
    ensure!(
        u16::from_be_bytes([response[1], response[2]]) == did,
        "UDS response DID does not match request"
    );
    let bytes = &response[3..];
    if did == 0xf190 {
        ensure!(
            bytes.len() == 17 && bytes.iter().all(u8::is_ascii_alphanumeric),
            "invalid 17-character VIN response"
        );
    }
    Ok(bytes.to_vec())
}

pub const IDENTIFICATION_DIDS: &[(u16, &str)] = &[
    (0xf190, "VIN"),
    (0xf187, "Manufacturer spare part number"),
    (0xf189, "Manufacturer ECU software version"),
    (0xf191, "Manufacturer ECU hardware number"),
];

#[derive(Debug, PartialEq, Eq)]
pub struct DtcReport {
    pub raw_response: Vec<u8>,
    pub status_availability: u8,
    pub records: Vec<Dtc>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Dtc {
    pub code: u32,
    pub status: u8,
}
impl Dtc {
    pub fn status_names(&self) -> Vec<&'static str> {
        const NAMES: [&str; 8] = [
            "testFailed",
            "testFailedThisOperationCycle",
            "pendingDTC",
            "confirmedDTC",
            "testNotCompletedSinceLastClear",
            "testFailedSinceLastClear",
            "testNotCompletedThisOperationCycle",
            "warningIndicatorRequested",
        ];
        NAMES
            .into_iter()
            .enumerate()
            .filter_map(|(bit, name)| (self.status & (1 << bit) != 0).then_some(name))
            .collect()
    }
}
pub fn parse_dtcs(response: &[u8]) -> Result<DtcReport> {
    ensure!(
        response.len() >= 3 && response[..2] == [0x59, 2],
        "invalid ReadDTCInformation response"
    );
    ensure!(
        (response.len() - 3).is_multiple_of(4),
        "truncated DTC/status record"
    );
    let records = response[3..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| Dtc {
            code: u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]),
            status: bytes[3],
        })
        .collect();
    Ok(DtcReport {
        raw_response: response.to_vec(),
        status_availability: response[2],
        records,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub struct DtcCount {
    pub status_availability: u8,
    pub format: u8,
    pub count: u16,
}

pub fn parse_dtc_count(response: &[u8]) -> Result<DtcCount> {
    ensure!(
        response.len() == 6 && response[..2] == [0x59, 1],
        "invalid DTC count/format response"
    );
    Ok(DtcCount {
        status_availability: response[2],
        format: response[3],
        count: u16::from_be_bytes([response[4], response[5]]),
    })
}

/// Snapshot (19/04) and extended data (19/06) use different OEM record layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DtcDetailKind {
    Snapshot,
    Extended,
}
impl DtcDetailKind {
    pub const fn subfunction(self) -> u8 {
        match self {
            Self::Snapshot => 4,
            Self::Extended => 6,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct DtcDetail {
    pub kind: DtcDetailKind,
    pub dtc: Dtc,
    pub requested_record: u8,
    /// Record stream after DTC/status. OEM lengths are needed to split all-record replies.
    pub raw_records: Vec<u8>,
    /// Complete reassembled UDS reply, excluding ISO-TP padding.
    pub raw_response: Vec<u8>,
}

pub fn dtc_detail_request(kind: DtcDetailKind, code: u32, record: u8) -> Result<[u8; 6]> {
    ensure!(code <= 0xff_ffff, "DTC must fit in 24 bits");
    if kind == DtcDetailKind::Extended {
        ensure!(record != 0, "extended record 00 is reserved");
    }
    let bytes = code.to_be_bytes();
    Ok([
        0x19,
        kind.subfunction(),
        bytes[1],
        bytes[2],
        bytes[3],
        record,
    ])
}

pub fn parse_dtc_detail(
    kind: DtcDetailKind,
    code: u32,
    record: u8,
    response: &[u8],
) -> Result<DtcDetail> {
    let request = dtc_detail_request(kind, code, record)?;
    ensure!(
        response.len() >= 6 && response[..2] == [0x59, kind.subfunction()],
        "invalid DTC detail response header"
    );
    ensure!(
        response[2..5] == request[2..5],
        "DTC detail response code mismatch"
    );
    let records = &response[6..];
    // An empty record stream is preserved as no records, never invented data.
    if let Some(&first) = records.first() {
        let all_records = record == 0xff || (kind == DtcDetailKind::Extended && record == 0xfe);
        ensure!(
            all_records || first == record,
            "DTC detail record number mismatch"
        );
        if kind == DtcDetailKind::Snapshot {
            ensure!(records.len() >= 2, "truncated snapshot record header");
        } else {
            ensure!(first != 0, "reserved extended record number in reply");
        }
    }
    Ok(DtcDetail {
        kind,
        dtc: Dtc {
            code,
            status: response[5],
        },
        requested_record: record,
        raw_records: records.to_vec(),
        raw_response: response.to_vec(),
    })
}
