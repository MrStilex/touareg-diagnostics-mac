//! Read-only KWP2000 services, independent of TP2.0 or K-line framing.
use crate::{
    isotp::{Clock, SystemClock},
    uds::MessageLink,
};
use anyhow::{Context, Result, ensure};
use std::{fmt, time::Duration};

#[derive(Debug)]
pub struct NegativeResponse {
    pub service: u8,
    pub code: u8,
}
impl fmt::Display for NegativeResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KWP2000 {:02X}: NRC {:02X}", self.service, self.code)
    }
}
impl std::error::Error for NegativeResponse {}
pub struct Client<L, C = SystemClock> {
    link: L,
    clock: C,
    healthy: bool,
    timeout: Duration,
}
impl<L: MessageLink> Client<L> {
    pub fn new(link: L, timeout: Duration) -> Result<Self> {
        Self::with_clock(link, SystemClock::default(), timeout)
    }
}
impl<L: MessageLink, C: Clock> Client<L, C> {
    pub fn with_clock(link: L, clock: C, timeout: Duration) -> Result<Self> {
        ensure!(!timeout.is_zero(), "KWP timeout must be nonzero");
        Ok(Self {
            link,
            clock,
            healthy: true,
            timeout,
        })
    }
    pub fn into_inner(self) -> L {
        self.link
    }
    pub fn identification(&mut self, id: u8) -> Result<Vec<u8>> {
        self.request(&[0x1a, id], 2)
    }
    pub fn local_data(&mut self, id: u8) -> Result<Vec<u8>> {
        self.request(&[0x21, id], 2)
    }
    pub fn read_identifier(&mut self, did: u16) -> Result<Vec<u8>> {
        let [hi, lo] = did.to_be_bytes();
        self.request(&[0x22, hi, lo], 3)
    }

    /// VW KWP2000 fault memory: count followed by two-byte DTC and status triples.
    pub fn read_dtcs(&mut self) -> Result<Vec<u8>> {
        self.read_dtcs_by_status(0x02, 0xffff)
    }

    pub fn read_dtcs_by_status(&mut self, mask: u8, group: u16) -> Result<Vec<u8>> {
        let [hi, lo] = group.to_be_bytes();
        let response = self.request(&[0x18, mask, hi, lo], 1)?;
        let count = usize::from(*response.get(1).context("missing KWP DTC count")?);
        ensure!(
            response.len() == 2 + 3 * count,
            "KWP DTC count does not match response"
        );
        Ok(response)
    }
    /// Explicit session selection, not implicitly sent by identification reads.
    pub fn start_session(&mut self, session: u8) -> Result<Vec<u8>> {
        self.request(&[0x10, session], 2)
    }
    pub fn stop_session(&mut self) -> Result<Vec<u8>> {
        self.request(&[0x20], 1)
    }
    fn request(&mut self, request: &[u8], echo: usize) -> Result<Vec<u8>> {
        ensure!(
            self.healthy,
            "KWP session failed; reopen before another request"
        );
        let result = self.exchange(request, echo);
        if result
            .as_ref()
            .is_err_and(|e| e.downcast_ref::<NegativeResponse>().is_none())
        {
            self.healthy = false;
        }
        result
    }
    fn exchange(&mut self, request: &[u8], echo: usize) -> Result<Vec<u8>> {
        let deadline = self
            .clock
            .now()
            .checked_add(self.timeout)
            .context("KWP deadline overflow")?;
        self.link.send_message(request, self.timeout)?;
        for _ in 0..=64 {
            let remaining = deadline.saturating_sub(self.clock.now());
            ensure!(!remaining.is_zero(), "KWP deadline expired");
            let response = self.link.receive_message(remaining, remaining)?;
            ensure!(self.clock.now() < deadline, "KWP deadline expired");
            if response.first() == Some(&0x7f) {
                ensure!(
                    response.len() == 3 && response[1] == request[0],
                    "malformed KWP NRC"
                );
                if response[2] == 0x78 {
                    continue;
                }
                return Err(NegativeResponse {
                    service: request[0],
                    code: response[2],
                }
                .into());
            }
            ensure!(
                response.len() >= echo
                    && response[0] == request[0] + 0x40
                    && response[1..echo] == request[1..echo],
                "mismatched KWP service/identifier"
            );
            return Ok(response);
        }
        anyhow::bail!("KWP pending-response limit exceeded")
    }
}
