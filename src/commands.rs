//! Typed envelopes for all 30 observed HC host opcodes.
//! Opaque configuration/boot fields deliberately retain their raw meaning.

use crate::hc::{self, AdapterVersion};
use anyhow::{Result, bail, ensure};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    EnterBootloader,
    Version,
    ChangeHostBaud115200,
    Identity,
    Reset,
    Eligibility { subtype: u8, opaque: [u8; 8] },
    ReadConfiguration { page: u8 },
    WriteConfiguration { page: u8, opaque: [u8; 40] },
    ReadBoot,
    SetBoot(u8),
    Counter,
    AlternateCounter,
    SetCounter(u32),
    ProtectedCounter,
    KLineTest,
    SlowInit { address: u8, timing: u8 },
    LineBaud(u32),
    FastInit { first: u8, second: u8 },
    Echo10400,
    KMode,
    CanReset,
    CanBegin,
    CanTiming { selector: u8 },
    CanMask { bank: u8, bytes: [u8; 3] },
    CanFilter { filter: u8, bytes: [u8; 3] },
    CanBuffer { bank: u8, value: u8 },
    CanState { iv: [u8; 8], ciphertext: [u8; 16] },
    CanTransmit([u8; 16]),
    ReadText,
    HostAck,
}

impl Request {
    pub fn payload(&self) -> Result<Vec<u8>> {
        let payload = match self {
            Self::EnterBootloader => vec![1],
            Self::Version => vec![2],
            Self::ChangeHostBaud115200 => vec![3, 0, 0xc2, 1, 0],
            Self::Identity => vec![4],
            Self::Reset => vec![8],
            Self::Eligibility { subtype, opaque } => [vec![9, *subtype], opaque.to_vec()].concat(),
            Self::ReadConfiguration { page } => {
                ensure!(*page <= 7, "configuration page must be 0..7");
                vec![0x0b, *page, 0]
            }
            Self::WriteConfiguration { page, opaque } => {
                ensure!(
                    matches!(page, 0..=3 | 6),
                    "only configuration pages 0..3 and 6 were observed for writes"
                );
                [vec![0x0c, *page, 0], opaque.to_vec()].concat()
            }
            Self::ReadBoot => vec![0x0d],
            Self::SetBoot(value) => vec![0x0e, *value],
            Self::Counter => vec![0x16],
            Self::AlternateCounter => vec![0x17],
            Self::SetCounter(value) => [vec![0x18], value.to_le_bytes().to_vec()].concat(),
            Self::ProtectedCounter => vec![0x19, 0],
            Self::KLineTest => vec![0x82],
            Self::SlowInit { address, timing } => {
                ensure!(*address <= 0x7f, "slow-init address must be seven bits");
                let address = if *address != 0x33 && address.count_ones().is_multiple_of(2) {
                    *address | 0x80
                } else {
                    *address
                };
                vec![0x84, address, *timing, 3]
            }
            Self::LineBaud(baud) => {
                ensure!(*baud > 0, "line baud must be nonzero");
                [vec![0x85], baud.to_le_bytes().to_vec()].concat()
            }
            Self::FastInit { first, second } => vec![
                0x98, 1, *first, *second, 1, 0, 0, 0xc1, 0x33, 0xf1, 0x81, 0x66,
            ],
            Self::Echo10400 => vec![0x9a],
            Self::KMode => vec![0xa0],
            Self::CanReset => vec![0xb0],
            Self::CanBegin => vec![0xb1],
            Self::CanTiming { selector } => {
                ensure!(*selector <= 1, "only timing selectors 0 and 1 are observed");
                vec![0xb2, *selector, 0xb8, 5]
            }
            Self::CanMask { bank, bytes } => {
                ensure!(*bank < 2, "CAN mask bank must be 0 or 1");
                vec![0xb3, *bank, bytes[0], bytes[1], bytes[2], 0]
            }
            Self::CanFilter { filter, bytes } => {
                ensure!(*filter < 6, "CAN filter must be 0..5");
                vec![0xb4, *filter, bytes[0], bytes[1], bytes[2], 0]
            }
            Self::CanBuffer { bank, value } => {
                ensure!(*bank < 2, "CAN buffer bank must be 0 or 1");
                vec![0xb5, *bank, *value]
            }
            Self::CanState { iv, ciphertext } => {
                [vec![0xb6, 2], iv.to_vec(), ciphertext.to_vec()].concat()
            }
            Self::CanTransmit(data) => [vec![0xb8], data.to_vec()].concat(),
            Self::ReadText => vec![0xd5, 4],
            Self::HostAck => vec![0xfe],
        };
        Ok(payload)
    }

    pub fn frame(&self) -> Result<Vec<u8>> {
        hc::encode_request(&self.payload()?)
    }

    /// Parse one response; opaque replies are preserved, not decrypted or labelled.
    pub fn parse_response(&self, payload: &[u8]) -> Result<Reply> {
        ensure!(!payload.is_empty(), "empty HC response");
        if payload == [0xff, 0x20] {
            bail!(
                "adapter rejected command: {payload:02x?}; HC FF 20 meaning is unknown. \
                 This response persisted after an interrupted process in a recorded hardware session. \
                 After a failed read, close the session. In a new process try query k-mode once, then adapter-version. If still blocked, power-cycle the adapter by disconnecting both USB \
                 and OBD before reconnecting; reconnecting USB alone did not recover that session. \
                 Recovery is not guaranteed; no automatic retry was attempted"
            );
        }
        if payload[0] == 0xff {
            bail!("adapter rejected command: {payload:02x?}");
        }
        let (opcode, minimum) = match self {
            Self::Version => return Ok(Reply::Version(AdapterVersion::from_payload(payload)?)),
            Self::Identity => (4, 17),
            Self::ReadBoot => (0x0d, 2),
            Self::Counter => (0x16, 5),
            Self::AlternateCounter => (0x17, 5),
            Self::ProtectedCounter => (0x19, 17),
            Self::ReadConfiguration { .. } => {
                ensure!(
                    payload.len() >= 41,
                    "configuration response needs at least 41 bytes"
                );
                // The host does not establish a unique response opcode for this opaque path.
                return Ok(Reply::Opaque(payload.to_vec()));
            }
            Self::Eligibility { .. } => bail!("eligibility response format is not established"),
            Self::KLineTest => (0x82, 3),
            Self::SlowInit { .. } => (0x84, 7),
            Self::HostAck => bail!("host ACK has no established response"),
            _ => (0xfe, 1),
        };
        ensure!(
            payload[0] == opcode,
            "expected response {opcode:02x}, received {:02x}",
            payload[0]
        );
        ensure!(
            payload.len() >= minimum,
            "response {opcode:02x} needs at least {minimum} bytes, received {}",
            payload.len()
        );
        Ok(match self {
            Self::Identity => Reply::Identity(payload[1..17].try_into()?),
            Self::ReadBoot => Reply::Boot(payload[1]),
            Self::Counter | Self::AlternateCounter => {
                Reply::Counter(u32::from_le_bytes(payload[1..5].try_into()?))
            }
            Self::KLineTest => Reply::KLines {
                k1: LineStatus::from(payload[1]),
                k2: LineStatus::from(payload[2]),
            },
            Self::SlowInit { .. } => Reply::SlowInit {
                baud: u32::from_le_bytes(payload[1..5].try_into()?),
                keywords: [payload[5], payload[6]],
            },
            Self::ReadConfiguration { .. } | Self::ProtectedCounter => {
                Reply::Opaque(payload.to_vec())
            }
            _ => Reply::Ack,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    Ack,
    Version(AdapterVersion),
    Identity([u8; 16]),
    Boot(u8),
    Counter(u32),
    KLines { k1: LineStatus, k2: LineStatus },
    SlowInit { baud: u32, keywords: [u8; 2] },
    Opaque(Vec<u8>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum LineStatus {
    Ok,
    ShortToGround,
    ShortToPositive,
    Unknown(u8),
}
impl From<u8> for LineStatus {
    fn from(value: u8) -> Self {
        match value {
            0 => Self::Ok,
            1 => Self::ShortToGround,
            2 => Self::ShortToPositive,
            other => Self::Unknown(other),
        }
    }
}

/// Observed opcodes; names for opaque operations do not imply decoded contents.
pub const CATALOG: &[(u8, &str, &str)] = &[
    (
        0x01,
        "enter-bootloader",
        "envelope only; firmware stream not implemented",
    ),
    (0x02, "version", "typed query"),
    (0x03, "host-baud-115200", "03/FE, baud switch, FD, host FE"),
    (0x04, "identity", "16 raw identity bytes"),
    (0x08, "reset", "envelope; not the full VCDS reset wrapper"),
    (0x09, "eligibility", "opaque; offline envelope only"),
    (0x0b, "read-configuration", "opaque reply"),
    (0x0c, "write-configuration", "opaque 40-byte contents"),
    (0x0d, "read-boot", "raw state byte"),
    (0x0e, "set-boot", "state write"),
    (0x16, "counter", "raw u32; semantics unknown"),
    (0x17, "alternate-counter", "raw u32; semantics unknown"),
    (0x18, "set-counter", "configuration write"),
    (0x19, "protected-counter", "opaque 16-byte contents"),
    (0x82, "kline-test", "K1/K2 status query"),
    (
        0x84,
        "slow-init",
        "address/parity, raw timing; returns baud/keywords",
    ),
    (0x85, "line-baud", "adapter line speed, not host UART"),
    (
        0x98,
        "fast-init",
        "raw timing fields; fixed embedded ECU request",
    ),
    (0x9a, "echo-10400", "echo mode ACK"),
    (0xa0, "k-mode", "clear CAN state after ACK"),
    (0xb0, "can-reset", "clear CAN state after ACK"),
    (0xb1, "can-begin", "setup ACK"),
    (
        0xb2,
        "can-timing",
        "raw selector, not verified physical bitrate",
    ),
    (0xb3, "can-mask", "bank and three register bytes"),
    (0xb4, "can-filter", "filter and three register bytes"),
    (0xb5, "can-buffer", "bank/control byte"),
    (
        0xb6,
        "can-state",
        "adapter session unavailable in offline build",
    ),
    (
        0xb8,
        "can-transmit",
        "classical CAN, XOR state, transport counter",
    ),
    (
        0xd5,
        "read-text",
        "ACK then raw text; offline envelope only",
    ),
    (0xfe, "host-ack", "baud-switch final acknowledgment"),
];
