//! ISO-TP over classical CAN with normal physical addressing (11- or 29-bit IDs).
//! Supports SF/FF/CF, CTS/WAIT/overflow, block size, `STmin` and bounded messages.
//! CAN FD, extended/mixed addressing and functional broadcast are not supported.

use crate::{
    can::CanFrame,
    client::{AdapterClient, ByteTransport, ResponseTimeout},
};
use anyhow::{Context, Result, bail, ensure};
use std::time::{Duration, Instant};

/// No matching initial ISO-TP frame arrived. Only this condition may permit
/// protocol fallback; timeouts after a first frame remain transport failures.
#[derive(Debug)]
pub struct InitialResponseTimeout;
impl std::fmt::Display for InitialResponseTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no initial ISO-TP response")
    }
}
impl std::error::Error for InitialResponseTimeout {}
#[derive(Debug)]
struct FrameTimeout;
impl std::fmt::Display for FrameTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ISO-TP receive timeout")
    }
}
impl std::error::Error for FrameTimeout {}

pub trait CanLink {
    /// Completes the bounded lower-layer transmission or returns an error.
    fn send(&mut self, frame: &CanFrame) -> Result<()>;
    /// None means no frame within timeout; transport faults remain errors.
    fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>>;
}

impl<T: ByteTransport> CanLink for AdapterClient<T> {
    fn send(&mut self, frame: &CanFrame) -> Result<()> {
        self.send_can(frame)
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>> {
        match self.receive_can(timeout) {
            Ok(frame) => Ok(Some(frame)),
            Err(error)
                if error
                    .downcast_ref::<ResponseTimeout>()
                    .is_some_and(|e| e.partial_bytes == 0) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

impl<L: CanLink + ?Sized> CanLink for &mut L {
    fn send(&mut self, frame: &CanFrame) -> Result<()> {
        (**self).send(frame)
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>> {
        (**self).receive(timeout)
    }
}

pub trait Clock {
    fn now(&self) -> Duration;
    fn sleep(&mut self, duration: Duration);
}

pub struct SystemClock(Instant);
impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}
impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub tx_id: u32,
    pub rx_id: u32,
    /// CAN identifier width, not ISO-TP extended addressing.
    pub extended_id: bool,
    pub padding: u8,
    pub receive_block_size: u8,
    pub receive_stmin: u8,
    pub max_wait_frames: u8,
    pub frame_timeout: Duration,
}
impl Config {
    pub fn validate(&self) -> Result<()> {
        for id in [self.tx_id, self.rx_id] {
            CanFrame {
                id,
                extended: self.extended_id,
                data: vec![],
            }
            .validate()?;
        }
        ensure!(
            self.tx_id != self.rx_id,
            "physical TX and RX IDs must differ"
        );
        ensure!(
            !self.frame_timeout.is_zero(),
            "ISO-TP frame timeout must be nonzero"
        );
        separation_time(self.receive_stmin)?;
        Ok(())
    }
}

pub fn separation_time(value: u8) -> Result<Duration> {
    match value {
        0..=0x7f => Ok(Duration::from_millis(u64::from(value))),
        0xf1..=0xf9 => Ok(Duration::from_micros(u64::from(value - 0xf0) * 100)),
        _ => bail!("reserved ISO-TP STmin 0x{value:02X}"),
    }
}

/// A failed ISO-TP transaction invalidates this link to avoid consuming stale CFs.
pub struct IsoTp<L, C = SystemClock> {
    link: L,
    clock: C,
    config: Config,
    healthy: bool,
}

impl<L: CanLink> IsoTp<L> {
    pub fn new(link: L, config: Config) -> Result<Self> {
        Self::with_clock(link, config, SystemClock::default())
    }
}
impl<L: CanLink, C: Clock> IsoTp<L, C> {
    pub fn with_clock(link: L, config: Config, clock: C) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            link,
            clock,
            config,
            healthy: true,
        })
    }
    pub fn into_inner(self) -> L {
        self.link
    }

    fn deadline(&self, timeout: Duration) -> Result<Duration> {
        ensure!(!timeout.is_zero(), "ISO-TP timeout must be nonzero");
        self.clock
            .now()
            .checked_add(timeout)
            .context("ISO-TP deadline overflow")
    }
    fn remaining(&self, deadline: Duration) -> Result<Duration> {
        let remaining = deadline.saturating_sub(self.clock.now());
        ensure!(!remaining.is_zero(), "ISO-TP deadline expired");
        Ok(remaining)
    }
    fn send_frame(&mut self, bytes: &[u8], deadline: Duration) -> Result<()> {
        self.remaining(deadline)?;
        ensure!(bytes.len() <= 8, "ISO-TP CAN payload exceeds 8 bytes");
        let mut data = bytes.to_vec();
        data.resize(8, self.config.padding);
        self.link.send(&CanFrame {
            id: self.config.tx_id,
            extended: self.config.extended_id,
            data,
        })?;
        self.remaining(deadline)?;
        Ok(())
    }
    fn receive_frame(&mut self, deadline: Duration) -> Result<Vec<u8>> {
        // An unrelated frame does not reset the per-frame timer.
        let frame_deadline = deadline.min(self.deadline(self.config.frame_timeout)?);
        self.receive_matching(frame_deadline)
    }
    fn receive_matching(&mut self, frame_deadline: Duration) -> Result<Vec<u8>> {
        loop {
            let remaining = frame_deadline.saturating_sub(self.clock.now());
            if remaining.is_zero() {
                return Err(FrameTimeout.into());
            }
            let frame = self.link.receive(remaining)?.ok_or(FrameTimeout)?;
            if self.clock.now() >= frame_deadline {
                return Err(FrameTimeout.into());
            }
            frame.validate()?;
            if frame.id == self.config.rx_id && frame.extended == self.config.extended_id {
                ensure!(!frame.data.is_empty(), "empty ISO-TP CAN frame");
                return Ok(frame.data);
            }
        }
    }
    fn flow_control(&mut self, deadline: Duration) -> Result<(u8, Duration)> {
        let mut waits = 0;
        loop {
            let bytes = self.receive_frame(deadline)?;
            ensure!(
                bytes.len() >= 3 && bytes[0] >> 4 == 3,
                "expected ISO-TP flow control"
            );
            match bytes[0] & 0xf {
                0 => return Ok((bytes[1], separation_time(bytes[2])?)),
                1 => {
                    waits += 1;
                    ensure!(
                        waits <= u16::from(self.config.max_wait_frames),
                        "ISO-TP WAIT limit exceeded"
                    );
                }
                2 => bail!("ECU reported ISO-TP receive overflow"),
                other => bail!("invalid ISO-TP flow status {other}"),
            }
        }
    }

    pub fn send(&mut self, payload: &[u8], timeout: Duration) -> Result<()> {
        ensure!(
            self.healthy,
            "ISO-TP link failed; reopen before another request"
        );
        ensure!(
            (1..=4095).contains(&payload.len()),
            "ISO-TP payload must contain 1..4095 bytes"
        );
        let deadline = self.deadline(timeout)?;
        let result = self.send_message(payload, deadline);
        if result.is_err() {
            self.healthy = false;
        }
        result
    }
    fn send_message(&mut self, payload: &[u8], deadline: Duration) -> Result<()> {
        if payload.len() <= 7 {
            let mut bytes = vec![u8::try_from(payload.len())?];
            bytes.extend_from_slice(payload);
            return self.send_frame(&bytes, deadline);
        }
        let length = u16::try_from(payload.len())?.to_be_bytes();
        let mut bytes = vec![0x10 | length[0], length[1]];
        bytes.extend_from_slice(&payload[..6]);
        self.send_frame(&bytes, deadline)?;
        let (mut block_size, mut delay) = self.flow_control(deadline)?;
        let mut block_count = 0_u8;
        let mut sequence = 1_u8;
        let mut offset = 6;
        while offset < payload.len() {
            ensure!(
                delay < self.remaining(deadline)?,
                "ISO-TP separation time exceeds deadline"
            );
            self.clock.sleep(delay);
            let end = (offset + 7).min(payload.len());
            let mut bytes = vec![0x20 | sequence];
            bytes.extend_from_slice(&payload[offset..end]);
            self.send_frame(&bytes, deadline)?;
            offset = end;
            sequence = (sequence + 1) & 0xf;
            // Unlimited BS=0 can span more than 255 CFs.
            if block_size != 0 {
                block_count += 1;
                if block_count == block_size && offset < payload.len() {
                    (block_size, delay) = self.flow_control(deadline)?;
                    block_count = 0;
                }
            }
        }
        Ok(())
    }

    pub fn receive(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        self.receive_timed(timeout, timeout)
    }

    /// First-response deadline is independent of the complete-message deadline.
    pub fn receive_timed(
        &mut self,
        initial_timeout: Duration,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        ensure!(
            self.healthy,
            "ISO-TP link failed; reopen before another request"
        );
        let deadline = self.deadline(timeout)?;
        let initial_deadline = deadline.min(self.deadline(initial_timeout)?);
        let result = self.receive_message(deadline, initial_deadline);
        if result.is_err() {
            self.healthy = false;
        }
        result
    }
    fn receive_message(
        &mut self,
        deadline: Duration,
        initial_deadline: Duration,
    ) -> Result<Vec<u8>> {
        let first = self.receive_matching(initial_deadline).map_err(|error| {
            if error.downcast_ref::<FrameTimeout>().is_some() {
                InitialResponseTimeout.into()
            } else {
                error
            }
        })?;
        match first[0] >> 4 {
            0 => {
                let length = usize::from(first[0] & 0xf);
                ensure!(
                    (1..=7).contains(&length) && first.len() > length,
                    "invalid ISO-TP single-frame length"
                );
                Ok(first[1..=length].to_vec())
            }
            1 => self.receive_multi(&first, deadline),
            _ => bail!("expected ISO-TP SF or FF"),
        }
    }
    fn receive_multi(&mut self, first: &[u8], deadline: Duration) -> Result<Vec<u8>> {
        ensure!(
            first.len() == 8,
            "classical CAN first frame must contain 8 bytes"
        );
        let length = (usize::from(first[0] & 0xf) << 8) | usize::from(first[1]);
        ensure!(
            (8..=4095).contains(&length),
            "invalid or unsupported ISO-TP length"
        );
        let mut payload = first[2..].to_vec();
        let mut sequence = 1;
        let mut block_count = 0_u8;
        self.send_receive_flow_control(deadline)?;
        while payload.len() < length {
            let bytes = self.receive_frame(deadline)?;
            ensure!(
                bytes[0] == 0x20 | sequence,
                "ISO-TP consecutive-frame sequence mismatch"
            );
            let take = (length - payload.len()).min(7);
            ensure!(bytes.len() > take, "truncated ISO-TP consecutive frame");
            payload.extend_from_slice(&bytes[1..=take]);
            sequence = (sequence + 1) & 0xf;
            if self.config.receive_block_size != 0 {
                block_count += 1;
                if block_count == self.config.receive_block_size && payload.len() < length {
                    self.send_receive_flow_control(deadline)?;
                    block_count = 0;
                }
            }
        }
        Ok(payload)
    }
    fn send_receive_flow_control(&mut self, deadline: Duration) -> Result<()> {
        self.send_frame(
            &[
                0x30,
                self.config.receive_block_size,
                self.config.receive_stmin,
            ],
            deadline,
        )
    }
}
