//! HC framing recovered from VCDS. See research report 17; fixtures are synthetic.

use anyhow::{Result, bail, ensure};

const REQUEST_MARKER: u8 = 0x53;
const RESPONSE_MARKER: u8 = 0x4d;
const MAX_RESPONSE_LEN: usize = 0x30;
const VERSION_COMMAND: u8 = 0x02;

fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |sum, byte| sum ^ byte)
}

/// Build a host request. The observed HC sender permits 1..=80 payload bytes.
pub fn encode_request(payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        (1..=80).contains(&payload.len()),
        "HC request payload must have 1..=80 bytes"
    );
    let mut frame = vec![REQUEST_MARKER, u8::try_from(payload.len() + 3)?];
    frame.extend_from_slice(payload);
    frame.push(checksum(&frame));
    Ok(frame)
}

pub fn version_request() -> Vec<u8> {
    vec![0x53, 4, VERSION_COMMAND, 0x55]
}

/// Incremental parser for one response, independent of USB packet boundaries.
#[derive(Default)]
pub struct ResponseDecoder {
    bytes: Vec<u8>,
}

impl ResponseDecoder {
    pub fn push(&mut self, byte: u8) -> Result<Option<Vec<u8>>> {
        if self.bytes.is_empty() {
            ensure!(
                byte == RESPONSE_MARKER,
                "expected HC response marker 4d, received {byte:02x}"
            );
        }
        if self.bytes.len() == 1 {
            ensure!(
                (4..=MAX_RESPONSE_LEN).contains(&usize::from(byte)),
                "invalid HC frame length {byte}"
            );
        }
        self.bytes.push(byte);
        if self.bytes.len() < 2 || self.bytes.len() < usize::from(self.bytes[1]) {
            return Ok(None);
        }
        let frame = std::mem::take(&mut self.bytes);
        ensure!(checksum(&frame) == 0, "HC checksum mismatch: {frame:02x?}");
        Ok(Some(frame[2..frame.len() - 1].to_vec()))
    }

    pub fn received_len(&self) -> usize {
        self.bytes.len()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct AdapterVersion {
    /// Raw big-endian value; decimal/release interpretation is not established.
    pub raw: u16,
    /// Raw type byte. The original program uses this in its C/D/F classification.
    pub type_code: u8,
    pub extra: Vec<u8>,
}

impl AdapterVersion {
    pub fn from_payload(payload: &[u8]) -> Result<Self> {
        ensure!(
            payload.len() >= 4,
            "version response needs command, two version bytes and type; received {payload:02x?}"
        );
        ensure!(
            payload[0] == VERSION_COMMAND,
            "expected version command 02, received {:02x}",
            payload[0]
        );
        Ok(Self {
            raw: u16::from_be_bytes([payload[1], payload[2]]),
            type_code: payload[3],
            extra: payload[4..].to_vec(),
        })
    }
}

pub fn decode_frame(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = ResponseDecoder::default();
    for (index, &byte) in bytes.iter().enumerate() {
        if let Some(payload) = decoder.push(byte)? {
            ensure!(index + 1 == bytes.len(), "trailing bytes after HC frame");
            return Ok(payload);
        }
    }
    bail!("incomplete HC frame: {} bytes", decoder.received_len())
}

pub fn decode_version_frame(bytes: &[u8]) -> Result<AdapterVersion> {
    AdapterVersion::from_payload(&decode_frame(bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYNTHETIC_REPLY: [u8; 7] = [0x4d, 7, 2, 0x12, 0x34, 0x43, 0x2d];

    #[test]
    fn matches_recovered_cpu_fixture() {
        assert_eq!(version_request(), [0x53, 4, 2, 0x55]);
        assert_eq!(
            decode_version_frame(&SYNTHETIC_REPLY).unwrap(),
            AdapterVersion {
                raw: 0x1234,
                type_code: 0x43,
                extra: vec![],
            }
        );
    }

    #[test]
    fn rejects_corruption_truncation_and_trailing_data() {
        for bit in 0..56 {
            let mut frame = SYNTHETIC_REPLY;
            frame[bit / 8] ^= 1 << (bit % 8);
            assert!(decode_version_frame(&frame).is_err());
        }
        for length in 0..7 {
            assert!(decode_version_frame(&SYNTHETIC_REPLY[..length]).is_err());
        }
        let mut frame = SYNTHETIC_REPLY.to_vec();
        frame.push(0);
        assert!(decode_version_frame(&frame).is_err());
    }

    #[test]
    fn validates_response_length_and_command() {
        for length in [0, 1, 2, 3, 49, 255] {
            assert!(decode_version_frame(&[0x4d, length]).is_err());
        }
        assert!(AdapterVersion::from_payload(&[3, 0, 1, 0x43]).is_err());
        assert!(AdapterVersion::from_payload(&[2, 0, 1]).is_err());
        let mut frame = vec![0x4d, 48, 2, 0x12, 0x34, 0x43];
        frame.resize(47, 0);
        frame.push(checksum(&frame));
        assert_eq!(decode_version_frame(&frame).unwrap().extra.len(), 41);
    }
}
