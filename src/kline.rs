//! Raw ECU K-line encoders. These bytes are not wrapped in HC 53 frames.
//! Echo/complement exchanges need a powered ECU and are separate from encoding.

use anyhow::{Result, ensure};

fn append_sum(mut bytes: Vec<u8>) -> Vec<u8> {
    let sum = bytes.iter().fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
    bytes.push(sum);
    bytes
}

pub fn kwp_request(target: u8, source: u8, payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        (1..=63).contains(&payload.len()),
        "short KWP payload must contain 1..63 bytes"
    );
    let mut bytes = vec![0x80 | u8::try_from(payload.len())?, target, source];
    bytes.extend_from_slice(payload);
    Ok(append_sum(bytes))
}

pub fn iso9141_request(source: u8, payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        (1..=63).contains(&payload.len()),
        "ISO9141 payload must contain 1..63 bytes"
    );
    let mut bytes = vec![0x68, 0x6a, source];
    bytes.extend_from_slice(payload);
    Ok(append_sum(bytes))
}

pub fn kw71_block(counter: u8, payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        (1..=253).contains(&payload.len()),
        "KW71 payload must contain 1..253 bytes"
    );
    let mut bytes = vec![u8::try_from(payload.len() + 2)?, counter];
    bytes.extend_from_slice(payload);
    bytes.push(3);
    Ok(bytes)
}

/// Check a complete additive-checksum message without guessing ECU addressing.
pub fn verify_sum(bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() >= 4, "K-line frame too short");
    let (checksum, body) = bytes
        .split_last()
        .ok_or_else(|| anyhow::anyhow!("empty frame"))?;
    ensure!(
        body.iter().fold(0_u8, |sum, byte| sum.wrapping_add(*byte)) == *checksum,
        "K-line checksum mismatch"
    );
    Ok(())
}

/// Raw K-line stream after adapter initialization. Echo is consumed exactly once.
/// Transport initialization (5-baud / fast init) belongs to the adapter backend.
pub struct Link<T, C = crate::isotp::SystemClock> {
    transport: T,
    clock: C,
    pending: std::collections::VecDeque<u8>,
    target: u8,
    source: u8,
    echo: bool,
    healthy: bool,
    next_send: std::time::Duration,
}
impl<T: crate::client::ByteTransport> Link<T> {
    pub fn new(transport: T, target: u8, source: u8, echo: bool) -> Self {
        Self::with_clock(
            transport,
            crate::isotp::SystemClock::default(),
            target,
            source,
            echo,
        )
    }
}
impl<T: crate::client::ByteTransport, C: crate::isotp::Clock> Link<T, C> {
    pub fn with_clock(transport: T, clock: C, target: u8, source: u8, echo: bool) -> Self {
        Self {
            transport,
            clock,
            pending: std::collections::VecDeque::new(),
            target,
            source,
            echo,
            healthy: true,
            next_send: std::time::Duration::ZERO,
        }
    }
    pub fn into_inner(self) -> T {
        self.transport
    }
    fn deadline(&self, timeout: std::time::Duration) -> Result<std::time::Duration> {
        use anyhow::Context;
        ensure!(
            self.healthy && !timeout.is_zero(),
            "K-line link failed or timeout is zero"
        );
        self.clock
            .now()
            .checked_add(timeout)
            .context("K-line deadline overflow")
    }
    fn byte(&mut self, deadline: std::time::Duration) -> Result<u8> {
        loop {
            let left = deadline.saturating_sub(self.clock.now());
            ensure!(!left.is_zero(), "K-line receive deadline expired");
            if let Some(byte) = self.pending.pop_front() {
                return Ok(byte);
            }
            let chunk = self.transport.read(left)?;
            ensure!(chunk.len() <= 4096, "K-line receive buffer limit exceeded");
            self.pending.extend(chunk);
        }
    }
    fn send_inner(&mut self, payload: &[u8], deadline: std::time::Duration) -> Result<()> {
        ensure!(
            self.pending.is_empty(),
            "unconsumed K-line data before request"
        );
        let delay = self.next_send.saturating_sub(self.clock.now());
        ensure!(
            delay < deadline.saturating_sub(self.clock.now()),
            "K-line P3 delay exceeds deadline"
        );
        self.clock.sleep(delay);
        let bytes = kwp_request(self.target, self.source, payload)?;
        for byte in bytes {
            ensure!(self.clock.now() < deadline, "K-line send deadline expired");
            self.transport.write(&[byte])?;
            if self.echo {
                ensure!(self.byte(deadline)? == byte, "K-line echo mismatch");
            }
            self.clock.sleep(std::time::Duration::from_millis(5));
        }
        ensure!(self.clock.now() < deadline, "K-line send deadline expired");
        Ok(())
    }
    fn receive_inner(
        &mut self,
        initial: std::time::Duration,
        deadline: std::time::Duration,
    ) -> Result<Vec<u8>> {
        let first = self.byte(initial)?;
        // Physical three-byte ISO14230 header; other header modes are not guessed.
        ensure!(first & 0xc0 == 0x80, "unsupported KWP K-line header mode");
        let mut packet = vec![first];
        for _ in 0..2 {
            packet.push(
                self.byte(deadline.min(self.clock.now() + std::time::Duration::from_millis(20)))?,
            );
        }
        ensure!(
            packet[1] == self.source && packet[2] == self.target,
            "KWP K-line address mismatch"
        );
        let mut length = usize::from(first & 0x3f);
        if length == 0 {
            let byte =
                self.byte(deadline.min(self.clock.now() + std::time::Duration::from_millis(20)))?;
            packet.push(byte);
            length = usize::from(byte);
        }
        ensure!(length > 0, "empty KWP K-line payload");
        let offset = packet.len();
        for _ in 0..=length {
            let byte_deadline =
                deadline.min(self.clock.now() + std::time::Duration::from_millis(20));
            packet.push(self.byte(byte_deadline)?);
        }
        verify_sum(&packet)?;
        self.next_send = self.clock.now() + std::time::Duration::from_millis(55);
        Ok(packet[offset..offset + length].to_vec())
    }
}
impl<T: crate::client::ByteTransport, C: crate::isotp::Clock> crate::uds::MessageLink
    for Link<T, C>
{
    fn send_message(&mut self, payload: &[u8], timeout: std::time::Duration) -> Result<()> {
        // Validate before touching the line.
        kwp_request(self.target, self.source, payload)?;
        let deadline = self.deadline(timeout)?;
        let result = self.send_inner(payload, deadline);
        if result.is_err() {
            self.healthy = false;
        }
        result
    }
    fn receive_message(
        &mut self,
        initial_timeout: std::time::Duration,
        timeout: std::time::Duration,
    ) -> Result<Vec<u8>> {
        let deadline = self.deadline(timeout)?;
        let initial = self.deadline(initial_timeout)?.min(deadline);
        let result = self.receive_inner(initial, deadline);
        if result.is_err() {
            self.healthy = false;
        }
        result
    }
}
