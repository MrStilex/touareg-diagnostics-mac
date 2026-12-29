//! Gateway inventory reads, kept independent of USB and OEM bit-to-module maps.
use crate::{
    isotp::Clock,
    uds::{MessageLink, NegativeResponse, UdsClient},
};
use anyhow::{Result, ensure};

pub const TABLE_DIDS: &[(u16, &str)] = &[
    (0x2a26, "Present installations"),
    (0x04a3, "Configured installations"),
    (0x2a28, "Event-memory flags"),
    (0x2a2d, "Bus identification"),
];

pub const VW526_SLOT_DIDS: &[(u16, &str)] = &[
    (0x2a2a, "Diagnostic addresses by slot"),
    (0x2a29, "Diagnostic protocols by slot"),
];
pub const IDENTITY_DIDS: &[(u16, &str)] = &[
    (0xf187, "Part number"),
    (0xf189, "Software version"),
    (0xf191, "Hardware number"),
    (0xf19e, "ASAM/ODX identifier"),
    (0xf1a2, "ASAM/ODX version"),
    (0xf197, "System name"),
];

#[derive(Debug, PartialEq, Eq)]
pub struct Field {
    pub did: u16,
    pub label: &'static str,
    /// None specifically means NRC31, never timeout or a missing response.
    pub value: Option<Vec<u8>>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct GatewayInventory {
    pub identity: Vec<Field>,
    pub tables: Vec<Field>,
}
impl GatewayInventory {
    pub fn table(&self, did: u16) -> Option<&[u8]> {
        self.tables
            .iter()
            .find(|field| field.did == did)?
            .value
            .as_deref()
    }
}

pub fn read_inventory<L: MessageLink, C: Clock>(
    client: &mut UdsClient<L, C>,
) -> Result<GatewayInventory> {
    let identity = read_fields(client, IDENTITY_DIDS)?;
    let mut tables = read_fields(client, TABLE_DIDS)?;
    if identity.iter().any(|field| {
        field.did == 0xf19e
            && field.value.as_deref().and_then(identification_text) == Some("EV_GatewVW526UDS")
    }) {
        tables.extend(read_fields(client, VW526_SLOT_DIDS)?);
    }
    if tables.iter().all(|field| field.value.is_none()) {
        // Preserve the valid ECU negative response type so hardware cleanup runs.
        return Err(anyhow::Error::new(NegativeResponse {
            service: 0x22,
            code: 0x31,
        })
        .context("gateway returned none of the inventory tables"));
    }
    Ok(GatewayInventory { identity, tables })
}

fn read_fields<L: MessageLink, C: Clock>(
    client: &mut UdsClient<L, C>,
    fields: &[(u16, &'static str)],
) -> Result<Vec<Field>> {
    fields
        .iter()
        .map(|&(did, label)| {
            let value = match client.read_did(did) {
                Ok(bytes) => Some(bytes),
                Err(error)
                    if error
                        .downcast_ref::<NegativeResponse>()
                        .is_some_and(|nrc| nrc.code == 0x31) =>
                {
                    None
                }
                Err(error) => return Err(error.context(format!("gateway DID {did:04X}"))),
            };
            Ok(Field { did, label, value })
        })
        .collect()
}

#[derive(Debug, serde::Serialize)]
pub struct InstalledModule {
    pub address: String,
    pub slot: usize,
    pub present: bool,
    pub configured: bool,
    pub protocol_code: Option<u8>,
}

/// VW526 uses MSB-first flags aligned to the ECU address slots returned by DID 2A2A.
pub fn decode_vw526(
    present: &[u8],
    configured: &[u8],
    addresses: &[u8],
    protocols: Option<&[u8]>,
) -> Result<Vec<InstalledModule>> {
    ensure!(
        !present.is_empty()
            && present.len() == configured.len()
            && addresses.len() == present.len() * 8
            && protocols.is_none_or(|p| p.len() == addresses.len()),
        "incompatible VW526 gateway table lengths"
    );
    let mut modules = Vec::new();
    for (slot, &address) in addresses.iter().enumerate() {
        let mask = 0x80 >> (slot % 8);
        let present = present[slot / 8] & mask != 0;
        let configured = configured[slot / 8] & mask != 0;
        if present || configured {
            ensure!(address != 0, "active VW526 slot {slot} has no address");
            modules.push(InstalledModule {
                address: format!("{address:02X}"),
                slot,
                present,
                configured,
                protocol_code: protocols.map(|p| p[slot]),
            });
        }
    }
    Ok(modules)
}

/// Decode an identification string while retaining the original bytes separately.
/// Only terminal NUL/space padding is removed; embedded control bytes are rejected.
pub fn identification_text(bytes: &[u8]) -> Option<&str> {
    let end = bytes.iter().rposition(|b| !matches!(*b, 0 | b' '))? + 1;
    let bytes = &bytes[..end];
    bytes
        .iter()
        .all(|b| b.is_ascii_graphic() || *b == b' ')
        .then(|| std::str::from_utf8(bytes).ok())
        .flatten()
}

#[derive(Debug, PartialEq, Eq)]
pub struct TableDifference {
    pub byte_offset: usize,
    pub configured_only_mask: u8,
    pub present_only_mask: u8,
}
/// Compare raw flags without assuming that bit positions identify CAN nodes.
pub fn compare_tables(present: &[u8], configured: &[u8]) -> Result<Vec<TableDifference>> {
    ensure!(
        !present.is_empty() && present.len() == configured.len(),
        "installation tables have incompatible lengths"
    );
    Ok(present
        .iter()
        .zip(configured)
        .enumerate()
        .filter_map(|(byte_offset, (&p, &c))| {
            (p != c).then_some(TableDifference {
                byte_offset,
                configured_only_mask: c & !p,
                present_only_mask: p & !c,
            })
        })
        .collect())
}
