//! VW TP2.0 physical channel for KWP2000. No retransmission after ambiguous failures.
use crate::{
    can::CanFrame,
    isotp::{CanLink, Clock, SystemClock},
    uds::MessageLink,
};
use anyhow::{Context, Result, bail, ensure};
use std::time::Duration;

const LOCAL_PARAMS: [u8; 6] = [0xa0, 15, 0x8a, 0xff, 0x32, 0xff];
const HEARTBEAT: Duration = Duration::from_millis(500);

pub fn duration(value: u8) -> Duration {
    let unit_us = [100, 1000, 10_000, 100_000][usize::from(value >> 6)];
    Duration::from_micros(unit_us * u64::from(value & 63))
}

#[derive(Debug, Clone, Copy)]
pub struct Parameters {
    pub block_size: u8,
    pub ack_timeout: Duration,
    pub packet_interval: Duration,
}
impl Parameters {
    fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == 6
                && bytes[0] == 0xa1
                && bytes[1] != 0
                && bytes[3] == 0xff
                && bytes[5] == 0xff,
            "invalid TP2.0 parameters"
        );
        let result = Self {
            block_size: bytes[1],
            ack_timeout: duration(bytes[2]),
            packet_interval: duration(bytes[4]),
        };
        ensure!(
            result.ack_timeout > result.packet_interval * 4,
            "invalid TP2.0 T1/T3 relation"
        );
        Ok(result)
    }
}

#[derive(Debug)]
pub struct NoChannelResponse;
impl std::fmt::Display for NoChannelResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no TP2.0 channel response")
    }
}
impl std::error::Error for NoChannelResponse {}

pub struct Channel<L, C = SystemClock> {
    link: L,
    clock: C,
    tx_id: u32,
    rx_id: u32,
    tx_seq: u8,
    rx_seq: u8,
    parameters: Parameters,
    peer_parameters: Vec<u8>,
    healthy: bool,
    last_tx: Option<Duration>,
}
impl<L: CanLink> Channel<L> {
    pub fn open(link: L, address: u8, timeout: Duration) -> Result<Self> {
        Self::with_clock(link, SystemClock::default(), address, timeout)
    }
}
impl<L: CanLink, C: Clock> Channel<L, C> {
    pub fn with_clock(link: L, clock: C, address: u8, timeout: Duration) -> Result<Self> {
        ensure!(
            address != 0 && address < 0x80,
            "TP2.0 logical address must be 01..7F"
        );
        let mut channel = Self {
            link,
            clock,
            tx_id: 0x200,
            rx_id: 0x200 + u32::from(address),
            tx_seq: 0,
            rx_seq: 0,
            parameters: Parameters {
                block_size: 15,
                ack_timeout: Duration::from_millis(100),
                packet_interval: Duration::ZERO,
            },
            peer_parameters: vec![],
            healthy: true,
            last_tx: None,
        };
        let deadline = channel.deadline(timeout)?;
        channel.write(&[address, 0xc0, 0, 0x10, 0, 3, 1], deadline)?;
        let reply = channel.read_frame(deadline)?.ok_or(NoChannelResponse)?;
        ensure!(
            reply.len() == 7 && reply[0] == 0 && reply[1] == 0xd0 && reply[6] == 1,
            "TP2.0 channel setup rejected or malformed: {reply:02x?}"
        );
        let rx_id = u32::from(u16::from_le_bytes([reply[2], reply[3]]));
        let tx_id = u32::from(u16::from_le_bytes([reply[4], reply[5]]));
        ensure!(
            rx_id == 0x300 && (0x300..=0x7ff).contains(&tx_id) && tx_id != rx_id,
            "invalid TP2.0 negotiated CAN IDs"
        );
        channel.tx_id = tx_id;
        channel.rx_id = rx_id;
        channel.write(&LOCAL_PARAMS, deadline)?;
        let reply = channel
            .read_frame(deadline)?
            .context("TP2.0 parameter timeout")?;
        channel.parameters = Parameters::parse(&reply)?;
        channel.peer_parameters = reply;
        Ok(channel)
    }
    pub fn ids(&self) -> (u32, u32) {
        (self.tx_id, self.rx_id)
    }
    pub fn parameters(&self) -> Parameters {
        self.parameters
    }
    pub fn into_inner(self) -> L {
        self.link
    }
    fn deadline(&self, timeout: Duration) -> Result<Duration> {
        ensure!(
            self.healthy && !timeout.is_zero(),
            "TP2.0 channel closed/failed or zero timeout"
        );
        self.clock
            .now()
            .checked_add(timeout)
            .context("TP2.0 deadline overflow")
    }
    fn remaining(&self, deadline: Duration) -> Result<Duration> {
        let left = deadline.saturating_sub(self.clock.now());
        ensure!(!left.is_zero(), "TP2.0 deadline expired");
        Ok(left)
    }
    fn write(&mut self, bytes: &[u8], deadline: Duration) -> Result<()> {
        self.remaining(deadline)?;
        if let Some(last) = self.last_tx {
            let delay = (last + self.parameters.packet_interval).saturating_sub(self.clock.now());
            ensure!(
                delay < self.remaining(deadline)?,
                "TP2.0 packet interval exceeds deadline"
            );
            self.clock.sleep(delay);
        }
        self.link.send(&CanFrame {
            id: self.tx_id,
            extended: false,
            data: bytes.to_vec(),
        })?;
        self.last_tx = Some(self.clock.now());
        self.remaining(deadline)?;
        Ok(())
    }
    fn read_frame(&mut self, deadline: Duration) -> Result<Option<Vec<u8>>> {
        loop {
            let Some(frame) = self.link.receive(self.remaining(deadline)?)? else {
                return Ok(None);
            };
            self.remaining(deadline)?;
            frame.validate()?;
            if frame.id == self.rx_id && !frame.extended {
                ensure!(!frame.data.is_empty(), "empty TP2.0 frame");
                return Ok(Some(frame.data));
            }
        }
    }
    fn read_data(&mut self, deadline: Duration) -> Result<Vec<u8>> {
        loop {
            let poll_end = deadline.min(self.clock.now() + HEARTBEAT);
            let Some(bytes) = self.read_frame(poll_end)? else {
                self.remaining(deadline)?;
                self.write(&[0xa3], deadline)?;
                continue;
            };
            match bytes[0] {
                0xa3 => {
                    ensure!(bytes.len() == 1, "malformed TP2.0 channel test");
                    let mut response = LOCAL_PARAMS;
                    response[0] = 0xa1;
                    self.write(&response, deadline)?;
                }
                0xa1 => ensure!(
                    bytes == self.peer_parameters,
                    "unsolicited TP2.0 parameter change"
                ),
                0xa8 => {
                    ensure!(bytes.len() == 1, "malformed TP2.0 disconnect");
                    self.write(&[0xa8], deadline)?;
                    bail!("ECU closed TP2.0 channel");
                }
                0xa4 => bail!("ECU broke TP2.0 transfer; no retransmission"),
                _ => return Ok(bytes),
            }
        }
    }
    fn acknowledge(&mut self, deadline: Duration) -> Result<()> {
        self.write(&[0xb0 | self.rx_seq], deadline)
    }
    fn wait_ack(&mut self, deadline: Duration) -> Result<()> {
        let deadline = deadline.min(self.clock.now() + self.parameters.ack_timeout);
        for _ in 0..64 {
            let bytes = self.read_data(deadline)?;
            ensure!(
                bytes.len() == 1 && bytes[0] & 15 == self.tx_seq,
                "TP2.0 ACK sequence mismatch"
            );
            match bytes[0] >> 4 {
                0xb => return Ok(()),
                9 => {} // Not ready: wait within the same deadline, never resend data.
                _ => bail!("expected TP2.0 ACK"),
            }
        }
        bail!("TP2.0 not-ready limit exceeded")
    }
    pub fn send(&mut self, payload: &[u8], timeout: Duration) -> Result<()> {
        ensure!(
            (1..=0x7fff).contains(&payload.len()),
            "TP2.0 message must contain 1..32767 bytes"
        );
        let deadline = self.deadline(timeout)?;
        let result = self.send_inner(payload, deadline);
        if result.is_err() {
            self.healthy = false;
        }
        result
    }
    fn send_inner(&mut self, payload: &[u8], deadline: Duration) -> Result<()> {
        let mut stream = u16::try_from(payload.len())?.to_be_bytes().to_vec();
        stream.extend_from_slice(payload);
        let total = stream.len().div_ceil(7);
        for (index, chunk) in stream.chunks(7).enumerate() {
            let last = index + 1 == total;
            let ack = last || (index + 1).is_multiple_of(usize::from(self.parameters.block_size));
            let opcode = if last {
                0x10
            } else if ack {
                0
            } else {
                0x20
            };
            let mut data = vec![opcode | self.tx_seq];
            data.extend_from_slice(chunk);
            self.write(&data, deadline)?;
            self.tx_seq = (self.tx_seq + 1) & 15;
            if ack {
                self.wait_ack(deadline)?;
            }
        }
        Ok(())
    }
    pub fn receive(&mut self, initial_timeout: Duration, timeout: Duration) -> Result<Vec<u8>> {
        let deadline = self.deadline(timeout)?;
        ensure!(!initial_timeout.is_zero(), "TP2.0 initial timeout is zero");
        let result = self.receive_inner(deadline.min(self.clock.now() + initial_timeout), deadline);
        if result.is_err() {
            self.healthy = false;
        }
        result
    }
    fn receive_inner(&mut self, initial: Duration, deadline: Duration) -> Result<Vec<u8>> {
        let mut bytes = self.read_data(initial)?;
        let mut result = Vec::new();
        let mut length = None;
        let mut block_count = 0;
        loop {
            let opcode = bytes[0] >> 4;
            ensure!(
                opcode <= 3 && bytes[0] & 15 == self.rx_seq,
                "TP2.0 data sequence/opcode mismatch"
            );
            let offset = if length.is_none() {
                ensure!(bytes.len() >= 4, "truncated TP2.0 first packet");
                let size = usize::from(u16::from_be_bytes([bytes[1], bytes[2]]));
                ensure!((1..=0x7fff).contains(&size), "invalid TP2.0 message length");
                length = Some(size);
                3
            } else {
                1
            };
            ensure!(bytes.len() > offset, "empty TP2.0 data packet");
            result.extend_from_slice(&bytes[offset..]);
            let expected = length.context("missing TP2.0 length")?;
            let last = opcode & 1 != 0;
            ensure!(
                result.len() <= expected && last == (result.len() == expected),
                "TP2.0 payload length/last-packet mismatch"
            );
            self.rx_seq = (self.rx_seq + 1) & 15;
            block_count += 1;
            ensure!(
                block_count <= LOCAL_PARAMS[1],
                "TP2.0 peer exceeded receive block size"
            );
            if opcode < 2 {
                self.acknowledge(deadline)?;
                block_count = 0;
            }
            if last {
                return Ok(result);
            }
            bytes = self.read_data(deadline.min(self.clock.now() + Duration::from_millis(100)))?;
        }
    }
    pub fn close(&mut self, timeout: Duration) -> Result<()> {
        let deadline = self.deadline(timeout)?;
        let result = (|| {
            self.write(&[0xa8], deadline)?;
            let reply = self
                .read_frame(deadline)?
                .context("TP2.0 disconnect timeout")?;
            ensure!(reply == [0xa8], "expected TP2.0 disconnect acknowledgment");
            Ok(())
        })();
        self.healthy = false;
        result
    }
}
impl<L: CanLink, C: Clock> MessageLink for Channel<L, C> {
    fn send_message(&mut self, payload: &[u8], timeout: Duration) -> Result<()> {
        self.send(payload, timeout)
    }
    fn receive_message(&mut self, initial_timeout: Duration, timeout: Duration) -> Result<Vec<u8>> {
        self.receive(initial_timeout, timeout)
    }
}
