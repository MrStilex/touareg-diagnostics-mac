//! Sequential HC transactions. CAN notifications have a separate bounded queue.

use crate::{
    can::{CanConfiguration, CanFrame},
    commands::{Reply, Request},
    hc::{AdapterVersion, ResponseDecoder},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct ResponseTimeout {
    pub partial_bytes: usize,
}
impl std::fmt::Display for ResponseTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "HC response timed out ({} partial frame bytes)",
            self.partial_bytes
        )
    }
}
impl std::error::Error for ResponseTimeout {}

pub trait ByteTransport {
    fn write(&mut self, bytes: &[u8]) -> Result<()>;
    /// Returns UART bytes; status-only packets may produce an empty chunk.
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>>;
}

pub struct RawLine<T> {
    transport: T,
    pending: VecDeque<u8>,
}
impl<T: ByteTransport> ByteTransport for RawLine<T> {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.transport.write(bytes)
    }
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        if self.pending.is_empty() {
            self.transport.read(timeout)
        } else {
            Ok(self.pending.drain(..).collect())
        }
    }
}

pub struct AdapterClient<T> {
    transport: T,
    pending: VecDeque<u8>,
    can_queue: VecDeque<CanFrame>,
    can_state: Option<[u8; 16]>,
    counter: u16,
    healthy: bool,
    raw_line_ready: bool,
}

impl<T: ByteTransport> AdapterClient<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            pending: VecDeque::new(),
            can_queue: VecDeque::new(),
            can_state: None,
            counter: 0,
            healthy: true,
            raw_line_ready: false,
        }
    }

    /// Transfer ownership after successful HC line initialization, preserving raw
    /// bytes coalesced with its final framed reply. No unverified host baud change.
    pub fn into_raw_line(self) -> Result<RawLine<T>> {
        ensure!(
            self.healthy && self.raw_line_ready && self.can_state.is_none(),
            "raw K-line requires successful line initialization and no CAN session"
        );
        Ok(RawLine {
            transport: self.transport,
            pending: self.pending,
        })
    }

    pub fn version(&mut self, timeout: Duration) -> Result<AdapterVersion> {
        match self.command(&Request::Version, timeout)? {
            Reply::Version(version) => Ok(version),
            _ => bail!("unexpected version response"),
        }
    }

    /// Ordinary typed request. Special multi-step/raw operations use dedicated APIs.
    /// After any transport/protocol failure this client must be reopened.
    pub fn command(&mut self, request: &Request, timeout: Duration) -> Result<Reply> {
        ensure!(
            !matches!(
                request,
                Request::CanState { .. }
                    | Request::CanTransmit(_)
                    | Request::HostAck
                    | Request::ChangeHostBaud115200
                    | Request::ReadText
                    | Request::EnterBootloader
                    | Request::Eligibility { .. }
            ),
            "command needs a dedicated sequence or has an unknown response format; only offline encoding is available"
        );
        let result = self.exchange(request, timeout);
        if result.is_err() {
            self.healthy = false;
        }
        if result.is_ok() && matches!(request, Request::KMode | Request::CanReset | Request::Reset)
        {
            self.raw_line_ready = false;
            self.can_state = None;
            self.can_queue.clear();
            self.counter = 0;
        }
        if result.is_ok()
            && matches!(
                request,
                Request::SlowInit { .. } | Request::FastInit { .. } | Request::Echo10400
            )
        {
            self.raw_line_ready = true;
        }
        if result.is_ok() && matches!(request, Request::CanBegin) {
            self.raw_line_ready = false;
        }
        Ok(result?.0)
    }

    fn exchange(&mut self, request: &Request, timeout: Duration) -> Result<(Reply, Vec<u8>)> {
        ensure!(
            self.healthy,
            "previous transaction failed; reopen the adapter before another command"
        );
        // Only asynchronous B7 notifications may remain after a completed reply.
        // Never consume a stale FE/version reply as the answer to a new request.
        while !self.pending.is_empty() {
            let payload = self.receive_payload(Instant::now() + Duration::from_millis(10))?;
            self.queue_can(&payload)?;
        }
        self.transport
            .write(&request.frame()?)
            .context("sending HC request")?;
        let deadline = Instant::now() + timeout;
        loop {
            let payload = self.receive_payload(deadline)?;
            match payload.first() {
                Some(0xb7) => self.queue_can(&payload)?,
                Some(0xb9) => {
                    ensure!(payload.len() >= 2, "truncated CAN error response B9");
                    bail!(
                        "adapter CAN error B9: 0x{:02x} (firmware bitmap unknown)",
                        payload[1]
                    );
                }
                _ => {
                    return Ok((
                        request.parse_response(&payload).with_context(|| {
                            format!(
                                "HC request opcode {:02X}",
                                request.payload().map_or(0, |p| p[0])
                            )
                        })?,
                        payload,
                    ));
                }
            }
        }
    }

    fn receive_payload(&mut self, deadline: Instant) -> Result<Vec<u8>> {
        let mut decoder = ResponseDecoder::default();
        let mut byte_deadline = deadline;
        loop {
            while let Some(byte) = self.pending.pop_front() {
                if let Some(payload) = decoder.push(byte)? {
                    return Ok(payload);
                }
                byte_deadline = deadline.min(Instant::now() + Duration::from_millis(10));
            }
            let remaining = byte_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ResponseTimeout {
                    partial_bytes: decoder.received_len(),
                }
                .into());
            }
            let bytes = self
                .transport
                .read(remaining)
                .context("reading HC response")?;
            ensure!(
                bytes.len() <= 4096,
                "UART chunk exceeds client buffer limit"
            );
            self.pending.extend(bytes);
        }
    }

    fn queue_can(&mut self, payload: &[u8]) -> Result<()> {
        let state = self
            .can_state
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("B7 arrived before a confirmed CAN state exchange"))?;
        let (frame, counter) = CanFrame::from_response(payload, state)?;
        ensure!(
            counter == self.counter,
            "CAN counter mismatch: expected {}, received {counter}",
            self.counter
        );
        ensure!(self.can_queue.len() < 30, "CAN receive queue is full");
        self.counter = counter.wrapping_add(1);
        self.can_queue.push_back(frame);
        Ok(())
    }

    /// No adapter setup or bus traffic in the source archive.
    pub fn configure_can(
        &mut self,
        _config: &CanConfiguration,
        _entropy: &[u8; 24],
        _timeout: Duration,
    ) -> Result<()> {
        bail!("adapter session unavailable in this offline build")
    }

    pub fn refresh_can_state(&mut self, _entropy: &[u8; 24]) -> Result<()> {
        bail!("adapter session unavailable in this offline build")
    }

    pub fn send_can(&mut self, frame: &CanFrame) -> Result<()> {
        frame.validate()?;
        ensure!(
            self.healthy && self.can_state.is_some(),
            "CAN session is not ready"
        );
        // Consume receive notifications before choosing the shared packet counter.
        // Bound the drain even if the bus keeps delivering traffic.
        for count in 0..=30 {
            if !self.poll_notification(Duration::from_millis(2))? {
                break;
            }
            ensure!(count < 30, "CAN input did not quiesce before transmit");
        }
        let state = self
            .can_state
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("CAN state is not initialized"))?;
        let request = frame.request(self.counter, state)?;
        let result = self.exchange(&request, Duration::from_millis(50));
        if result.is_err() {
            self.healthy = false;
        }
        result?;
        self.counter = self.counter.wrapping_add(1);
        Ok(())
    }

    fn poll_notification(&mut self, timeout: Duration) -> Result<bool> {
        let result = match self.receive_payload(Instant::now() + timeout) {
            Ok(payload) => self.queue_can(&payload).map(|()| true),
            Err(error)
                if error
                    .downcast_ref::<ResponseTimeout>()
                    .is_some_and(|e| e.partial_bytes == 0) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.healthy = false;
        }
        result
    }

    /// Return already queued CAN traffic without increasing the counter again.
    pub fn take_can(&mut self) -> Option<CanFrame> {
        self.can_queue.pop_front()
    }

    pub fn receive_can(&mut self, timeout: Duration) -> Result<CanFrame> {
        ensure!(
            self.healthy && self.can_state.is_some(),
            "CAN session is not ready"
        );
        if let Some(frame) = self.take_can() {
            return Ok(frame);
        }
        let result = (|| {
            let payload = self.receive_payload(Instant::now() + timeout)?;
            if payload.first() == Some(&0xb9) {
                bail!("adapter CAN error: {payload:02x?}");
            }
            self.queue_can(&payload)?;
            self.take_can()
                .ok_or_else(|| anyhow::anyhow!("empty CAN queue"))
        })();
        if result.as_ref().is_err_and(|error| {
            error
                .downcast_ref::<ResponseTimeout>()
                .is_none_or(|e| e.partial_bytes != 0)
        }) {
            self.healthy = false;
        }
        result
    }
}

impl<T: ByteTransport + ?Sized> ByteTransport for &mut T {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        (**self).write(bytes)
    }
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        (**self).read(timeout)
    }
}
/// Host UART operations, distinct from adapter-side K-line baud commands.
pub trait ConfigurableTransport: ByteTransport {
    fn set_baud(&mut self, baud: u32) -> Result<()>;
    fn purge_rx(&mut self) -> Result<()>;
    fn set_break(&mut self, enabled: bool) -> Result<()>;
}

impl<T: ConfigurableTransport> AdapterClient<T> {
    /// 03/FE -> host baud115200 -> FD -> host FE. No automatic retries.
    pub fn change_host_baud(&mut self, timeout: Duration) -> Result<()> {
        let result = (|| {
            self.exchange(&Request::ChangeHostBaud115200, timeout)?;
            self.transport.set_baud(115_200)?;
            let response = self.receive_payload(Instant::now() + timeout)?;
            ensure!(
                response == [0xfd],
                "expected FD after host baud change, got {response:02x?}"
            );
            self.transport.write(&Request::HostAck.frame()?)
        })();
        if result.is_err() {
            self.healthy = false;
        }
        result
    }

    pub fn slow_init(&mut self, address: u8, timing: u8) -> Result<Reply> {
        ensure!(
            self.healthy,
            "previous transaction failed; reopen the adapter"
        );
        let request = Request::SlowInit { address, timing };
        request.payload()?;
        let result = self
            .transport
            .set_baud(115_200)
            .and_then(|()| self.command(&request, Duration::from_millis(3300)));
        if result.is_err() {
            self.healthy = false;
        }
        result
    }

    pub fn fast_init(&mut self, first: u8, second: u8) -> Result<Reply> {
        ensure!(
            self.healthy,
            "previous transaction failed; reopen the adapter"
        );
        let result = (|| {
            self.transport.set_baud(115_200)?;
            std::thread::sleep(Duration::from_millis(500));
            self.command(
                &Request::FastInit { first, second },
                Duration::from_millis(750),
            )
        })();
        if result.is_err() {
            self.healthy = false;
        }
        result
    }

    pub fn set_line_baud(&mut self, baud: u32) -> Result<Reply> {
        ensure!(
            self.healthy,
            "previous transaction failed; reopen the adapter"
        );
        let request = Request::LineBaud(baud);
        request.payload()?;
        let result = (|| {
            self.transport.set_break(true)?;
            std::thread::sleep(Duration::from_millis(1));
            self.transport.set_break(false)?;
            std::thread::sleep(Duration::from_millis(1));
            self.transport.purge_rx()?;
            self.command(&request, Duration::from_millis(100))
        })();
        if result.is_err() {
            self.healthy = false;
        }
        result
    }
}

impl<T: ConfigurableTransport + ?Sized> ConfigurableTransport for &mut T {
    fn set_baud(&mut self, baud: u32) -> Result<()> {
        (**self).set_baud(baud)
    }
    fn purge_rx(&mut self) -> Result<()> {
        (**self).purge_rx()
    }
    fn set_break(&mut self, enabled: bool) -> Result<()> {
        (**self).set_break(enabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Fake {
        writes: Vec<Vec<u8>>,
        chunks: VecDeque<Vec<u8>>,
    }
    impl ByteTransport for Fake {
        fn write(&mut self, bytes: &[u8]) -> Result<()> {
            self.writes.push(bytes.to_vec());
            Ok(())
        }
        fn read(&mut self, _: Duration) -> Result<Vec<u8>> {
            self.chunks
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("disconnected"))
        }
    }

    #[test]
    fn accepts_every_reply_split_with_status_only_gaps() {
        let reply = [0x4d, 7, 2, 0x12, 0x34, 0x43, 0x2d];
        for split in 0..=reply.len() {
            let mut fake = Fake {
                writes: vec![],
                chunks: [reply[..split].to_vec(), vec![], reply[split..].to_vec()].into(),
            };
            assert_eq!(
                AdapterClient::new(&mut fake)
                    .version(Duration::from_millis(750))
                    .unwrap()
                    .raw,
                0x1234
            );
            assert_eq!(fake.writes, [vec![0x53, 4, 2, 0x55]]);
        }
    }

    #[test]
    fn disconnect_and_deadline_do_not_resend_command() {
        let mut fake = Fake {
            writes: vec![],
            chunks: [vec![0x4d, 7]].into(),
        };
        assert!(
            AdapterClient::new(&mut fake)
                .version(Duration::from_millis(750))
                .is_err()
        );
        assert_eq!(fake.writes.len(), 1);
        let mut fake = Fake {
            writes: vec![],
            chunks: [].into(),
        };
        assert!(
            AdapterClient::new(&mut fake)
                .version(Duration::ZERO)
                .unwrap_err()
                .to_string()
                .contains("timed out")
        );
        assert_eq!(fake.writes.len(), 1);
    }
}
