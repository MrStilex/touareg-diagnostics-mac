//! Read-only generic OBD-II bootstrap over classical CAN, independent of vehicle model.
//! Functional 01/00 discovers responders; subsequent reads use physical ISO-TP.
use crate::{
    can::CanFrame,
    isotp::{CanLink, Clock, Config, SystemClock},
    uds::MessageLink,
};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, fmt, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addressing {
    Standard,
    Extended,
}
impl Addressing {
    pub const fn functional_id(self) -> u32 {
        match self {
            Self::Standard => 0x7df,
            Self::Extended => 0x18db_33f1,
        }
    }
    pub const fn extended(self) -> bool {
        matches!(self, Self::Extended)
    }
    /// Only ISO 15765-4 OBD response IDs; never apply this mapping to VAG UDS IDs.
    pub fn route(self, frame: &CanFrame) -> Option<Route> {
        if frame.extended != self.extended() {
            return None;
        }
        let tx_id = match self {
            Self::Standard if (0x7e8..=0x7ef).contains(&frame.id) => frame.id - 8,
            Self::Extended if frame.id & 0xffff_ff00 == 0x18da_f100 => {
                0x18da_00f1 | ((frame.id & 0xff) << 8)
            }
            _ => return None,
        };
        Some(Route {
            tx_id,
            rx_id: frame.id,
            extended: frame.extended,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub tx_id: u32,
    pub rx_id: u32,
    pub extended: bool,
}
impl Route {
    pub fn config(self) -> Config {
        Config {
            tx_id: self.tx_id,
            rx_id: self.rx_id,
            extended_id: self.extended,
            padding: 0x55,
            receive_block_size: 8,
            receive_stmin: 0,
            max_wait_frames: 3,
            frame_timeout: Duration::from_secs(1),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Responder {
    pub route: Route,
    /// Complete 41/00 response including the supported-PID bitmap.
    pub response: Vec<u8>,
    pub supported_pids: Vec<u8>,
}

/// One functional request, bounded collection window, all matching responders.
/// Empty means no positive OBD reply observed, not an absent vehicle/module.
/// Transport errors and conflicting responses remain errors, never a retry trigger.
pub fn discover<L: CanLink, C: Clock>(
    link: &mut L,
    clock: &C,
    addressing: Addressing,
    timeout: Duration,
) -> Result<Vec<Responder>> {
    ensure!(!timeout.is_zero(), "OBD discovery timeout must be nonzero");
    let deadline = clock
        .now()
        .checked_add(timeout)
        .context("OBD deadline overflow")?;
    link.send(&CanFrame {
        id: addressing.functional_id(),
        extended: addressing.extended(),
        data: vec![2, 1, 0, 0x55, 0x55, 0x55, 0x55, 0x55],
    })?;
    let mut found = BTreeMap::new();
    let mut count = 0;
    loop {
        let remaining = deadline.saturating_sub(clock.now());
        if remaining.is_zero() {
            break;
        }
        let Some(frame) = link.receive(remaining)? else {
            break;
        };
        if clock.now() >= deadline {
            break;
        }
        count += 1;
        ensure!(count <= 16_384, "OBD discovery frame limit exceeded");
        frame.validate()?;
        let Some(route) = addressing.route(&frame) else {
            continue;
        };
        // 01/00 is a six-byte payload, always SF. Other traffic is not discovery evidence.
        if frame.data.get(1..3) != Some(&[0x41, 0x00]) {
            continue;
        }
        ensure!(
            frame.data.first() == Some(&6) && frame.data.len() >= 7,
            "malformed OBD supported-PID reply on {:X}",
            frame.id
        );
        let response = frame.data[1..7].to_vec();
        let responder = Responder {
            route,
            supported_pids: supported_pids(1, 0, &response)?,
            response,
        };
        if let Some(previous) = found.insert(frame.id, responder.clone()) {
            ensure!(
                previous == responder,
                "conflicting OBD discovery replies on {:X}",
                frame.id
            );
        }
    }
    Ok(found.into_values().collect())
}

pub fn supported_pids(mode: u8, base: u8, response: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        matches!(mode, 1 | 9) && base <= 0xe0 && base.is_multiple_of(32),
        "invalid OBD supported-PID query"
    );
    ensure!(
        response.len() == 6 && response[..2] == [mode + 0x40, base],
        "malformed OBD supported-PID response"
    );
    let bitmap = u32::from_be_bytes(response[2..].try_into()?);
    Ok((1_u8..=32)
        .filter_map(|offset| {
            (bitmap & (1 << (32 - offset)) != 0)
                .then(|| base.checked_add(offset))
                .flatten()
        })
        .collect())
}

pub fn vin(response: &[u8]) -> Result<String> {
    ensure!(
        response.len() == 20 && response[..3] == [0x49, 2, 1],
        "malformed CAN OBD VIN response (expected one 17-character VIN)"
    );
    ensure!(
        response[3..]
            .iter()
            .all(|b| (b.is_ascii_uppercase() || b.is_ascii_digit())
                && !matches!(b, b'I' | b'O' | b'Q')),
        "invalid VIN characters"
    );
    Ok(std::str::from_utf8(&response[3..])?.to_owned())
}

#[derive(Debug)]
pub struct NegativeResponse {
    pub mode: u8,
    pub code: u8,
}
impl fmt::Display for NegativeResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OBD mode {:02X}: NRC {:02X}", self.mode, self.code)
    }
}
impl std::error::Error for NegativeResponse {}

pub struct Client<L, C = SystemClock> {
    link: L,
    clock: C,
    timeout: Duration,
    healthy: bool,
    response_seen: bool,
}
impl<L: MessageLink> Client<L> {
    pub fn new(link: L, timeout: Duration) -> Result<Self> {
        Self::with_clock(link, SystemClock::default(), timeout)
    }
}
impl<L: MessageLink, C: Clock> Client<L, C> {
    pub fn with_clock(link: L, clock: C, timeout: Duration) -> Result<Self> {
        ensure!(!timeout.is_zero(), "OBD request timeout must be nonzero");
        Ok(Self {
            link,
            clock,
            timeout,
            healthy: true,
            response_seen: false,
        })
    }
    /// Any complete message (including response-pending) received in the last request.
    pub fn response_seen(&self) -> bool {
        self.response_seen
    }
    pub fn into_inner(self) -> L {
        self.link
    }
    /// Only read-only modes 01 and 09; response remains available for future decoding.
    pub fn read_pid(&mut self, mode: u8, pid: u8) -> Result<Vec<u8>> {
        ensure!(
            matches!(mode, 1 | 9),
            "only OBD read modes 01/09 are supported"
        );
        ensure!(
            self.healthy,
            "OBD exchange failed; reopen before another request"
        );
        self.response_seen = false;
        let result = self.exchange(mode, pid);
        if result
            .as_ref()
            .is_err_and(|e| e.downcast_ref::<NegativeResponse>().is_none())
        {
            self.healthy = false;
        }
        result
    }
    fn exchange(&mut self, mode: u8, pid: u8) -> Result<Vec<u8>> {
        let deadline = self
            .clock
            .now()
            .checked_add(self.timeout)
            .context("OBD deadline overflow")?;
        self.link.send_message(&[mode, pid], self.timeout)?;
        for _ in 0..=64 {
            let remaining = deadline.saturating_sub(self.clock.now());
            ensure!(!remaining.is_zero(), "OBD overall deadline expired");
            let response = self.link.receive_message(remaining, remaining)?;
            self.response_seen = true;
            ensure!(self.clock.now() < deadline, "OBD overall deadline expired");
            if response.first() == Some(&0x7f) {
                ensure!(
                    response.len() == 3 && response[1] == mode,
                    "malformed OBD negative response"
                );
                if response[2] == 0x78 {
                    continue;
                }
                return Err(NegativeResponse {
                    mode,
                    code: response[2],
                }
                .into());
            }
            ensure!(
                response.len() >= 2 && response[..2] == [mode + 0x40, pid],
                "mismatched OBD mode/PID response"
            );
            return Ok(response);
        }
        anyhow::bail!("OBD response-pending limit exceeded")
    }
}
