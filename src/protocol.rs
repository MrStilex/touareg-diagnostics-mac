//! Internal protocol selection: observed OBD transport -> candidate diagnostic backends.
//! OBD transport does not uniquely identify the manufacturer's application protocol.
use crate::obd::Route;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObdTransport {
    Can11,
    Can29,
    Iso9141,
    KwpSlowInit,
    KwpFastInit,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Candidate {
    UdsIsoTp,
    KwpTp20,
    KwpKline,
    Kwp1281,
}

pub const fn candidates(observed: ObdTransport) -> &'static [Candidate] {
    match observed {
        ObdTransport::Can11 => &[Candidate::UdsIsoTp, Candidate::KwpTp20],
        ObdTransport::Can29 => &[Candidate::UdsIsoTp],
        ObdTransport::Iso9141 => &[Candidate::Kwp1281, Candidate::KwpKline],
        ObdTransport::KwpSlowInit | ObdTransport::KwpFastInit => &[Candidate::KwpKline],
    }
}

pub const fn can_transport(route: Route) -> ObdTransport {
    if route.extended {
        ObdTransport::Can29
    } else {
        ObdTransport::Can11
    }
}

/// Established VAG OBD powertrain routing conventions only. These are candidate
/// logical addresses, never confirmation of the ECU's function or installed state.
pub const fn logical_address(route: Route) -> Option<u8> {
    match (route.extended, route.tx_id, route.rx_id) {
        (false, 0x7e0, 0x7e8) => Some(1),
        (false, 0x7e1, 0x7e9) => Some(2),
        _ => None,
    }
}
