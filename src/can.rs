//! Classical CAN envelopes B7/B8, independent of ECU transport.

use crate::commands::Request;
use anyhow::{Result, ensure};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanFrame {
    pub id: u32,
    pub extended: bool,
    pub data: Vec<u8>,
}

impl CanFrame {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.id <= if self.extended { 0x1fff_ffff } else { 0x7ff },
            "CAN ID is out of range"
        );
        ensure!(
            self.data.len() <= 8,
            "classical CAN data must have at most eight bytes"
        );
        Ok(())
    }

    pub fn request(&self, counter: u16, state: &[u8; 16]) -> Result<Request> {
        self.validate()?;
        let base = if self.extended {
            self.id >> 18
        } else {
            self.id
        };
        let eid = if self.extended { self.id & 0x3ffff } else { 0 };
        let mut bytes = [0; 16];
        bytes[1] = u8::try_from(base >> 3)?;
        bytes[2] = u8::try_from((base & 7) << 5 | (eid >> 16))? | if self.extended { 8 } else { 0 };
        bytes[3] = u8::try_from((eid >> 8) & 0xff)?;
        bytes[4] = u8::try_from(eid & 0xff)?;
        bytes[5] = u8::try_from(self.data.len())?;
        bytes[6..6 + self.data.len()].copy_from_slice(&self.data);
        bytes[14..16].copy_from_slice(&counter.to_le_bytes());
        for (byte, key) in bytes.iter_mut().zip(state) {
            *byte ^= key;
        }
        Ok(Request::CanTransmit(bytes))
    }

    pub fn from_response(payload: &[u8], state: &[u8; 16]) -> Result<(Self, u16)> {
        ensure!(
            payload.len() == 17 && payload[0] == 0xb7,
            "B7 response must contain exactly 16 encoded bytes"
        );
        let mut bytes = [0; 16];
        for ((byte, encoded), key) in bytes.iter_mut().zip(&payload[1..]).zip(state) {
            *byte = encoded ^ key;
        }
        ensure!(
            bytes[0] == 0 && bytes[5] <= 8,
            "unsupported CAN selector, RTR flags or DLC"
        );
        let extended = bytes[2] & 8 != 0;
        let base = (u32::from(bytes[1]) << 3) | u32::from(bytes[2] >> 5);
        let id = if extended {
            // Preserve BOTH EID17 and EID16; the observed VCDS decoder loses bit16.
            (base << 18)
                | (u32::from(bytes[2] & 3) << 16)
                | (u32::from(bytes[3]) << 8)
                | u32::from(bytes[4])
        } else {
            base
        };
        let frame = Self {
            id,
            extended,
            data: bytes[6..6 + usize::from(bytes[5])].to_vec(),
        };
        frame.validate()?;
        Ok((frame, u16::from_le_bytes([bytes[14], bytes[15]])))
    }
}

/// Raw recovered timing/filter register values, not a hardware bitrate promise.
pub struct CanConfiguration {
    pub timing_selector: u8,
    pub masks: [[u8; 3]; 2],
    pub filters: [[u8; 3]; 6],
    pub buffers: [u8; 2],
}

impl CanConfiguration {
    pub fn requests(&self) -> Result<Vec<Request>> {
        let mut requests = vec![
            Request::CanReset,
            Request::CanBegin,
            Request::CanTiming {
                selector: self.timing_selector,
            },
        ];
        for (bank, bytes) in self.masks.iter().enumerate() {
            requests.push(Request::CanMask {
                bank: u8::try_from(bank)?,
                bytes: *bytes,
            });
        }
        for (filter, bytes) in self.filters.iter().enumerate() {
            requests.push(Request::CanFilter {
                filter: u8::try_from(filter)?,
                bytes: *bytes,
            });
        }
        for (bank, value) in self.buffers.iter().enumerate() {
            requests.push(Request::CanBuffer {
                bank: u8::try_from(bank)?,
                value: *value,
            });
        }
        for request in &requests {
            request.payload()?;
        }
        Ok(requests)
    }
}
