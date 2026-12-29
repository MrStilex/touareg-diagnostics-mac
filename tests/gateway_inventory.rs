use anyhow::Result;
use std::{collections::VecDeque, time::Duration};
use vcds_cli::{
    gateway::{IDENTITY_DIDS, TABLE_DIDS, compare_tables, identification_text, read_inventory},
    uds::{MessageLink, Timing, UdsClient},
};

struct Peer {
    replies: VecDeque<Vec<u8>>,
    sent: Vec<Vec<u8>>,
}
impl MessageLink for Peer {
    fn send_message(&mut self, bytes: &[u8], _: Duration) -> Result<()> {
        self.sent.push(bytes.to_vec());
        Ok(())
    }
    fn receive_message(&mut self, _: Duration, _: Duration) -> Result<Vec<u8>> {
        self.replies
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("timeout"))
    }
}
fn replies() -> Vec<Vec<u8>> {
    IDENTITY_DIDS
        .iter()
        .chain(TABLE_DIDS)
        .map(|(did, _)| {
            let [hi, lo] = did.to_be_bytes();
            vec![0x62, hi, lo, 1, 2]
        })
        .collect()
}
#[test]
fn missing_table_is_distinct_from_an_empty_or_failed_read() {
    let mut input = replies();
    *input.last_mut().unwrap() = vec![0x7f, 0x22, 0x31];
    let mut client = UdsClient::new(
        Peer {
            replies: input.into(),
            sent: vec![],
        },
        Timing::default(),
    )
    .unwrap();
    let report = read_inventory(&mut client).unwrap();
    assert_eq!(report.table(0x2a26), Some([1, 2].as_slice()));
    assert_eq!(report.table(0x2a2d), None);
    let peer = client.into_inner();
    assert_eq!(peer.sent.len(), 10);
    assert!(peer.sent.iter().all(|r| r.len() == 3 && r[0] == 0x22));
}
#[test]
fn unsupported_inventory_is_not_reported_as_no_installed_modules() {
    let mut input = replies();
    for reply in &mut input[IDENTITY_DIDS.len()..] {
        *reply = vec![0x7f, 0x22, 0x31];
    }
    let mut client = UdsClient::new(
        Peer {
            replies: input.into(),
            sent: vec![],
        },
        Timing::default(),
    )
    .unwrap();
    let error = read_inventory(&mut client).unwrap_err();
    assert!(
        error
            .downcast_ref::<vcds_cli::uds::NegativeResponse>()
            .is_some()
    );
}
#[test]
fn gateway_transport_error_stops_without_probing_other_dids() {
    let mut client = UdsClient::new(
        Peer {
            replies: VecDeque::new(),
            sent: vec![],
        },
        Timing::default(),
    )
    .unwrap();
    assert!(read_inventory(&mut client).is_err());
    assert_eq!(client.into_inner().sent.len(), 1);
}
#[test]
fn live_nine_byte_tables_are_compared_without_inventing_module_ids() {
    let present = [0xfd, 0xa1, 0xe8, 0x40, 0xfe, 0xe0, 0x60, 0x0d, 0];
    let coded = [0xfd, 0xa1, 0xe8, 0x40, 0xfe, 0xe4, 0x60, 0x0d, 0];
    let differences = compare_tables(&present, &coded).unwrap();
    assert_eq!(differences.len(), 1);
    assert_eq!(differences[0].byte_offset, 5);
    assert_eq!(differences[0].configured_only_mask, 4);
    assert_eq!(differences[0].present_only_mask, 0);
    assert!(compare_tables(&present, &coded[..8]).is_err());
    assert!(compare_tables(&[], &[]).is_err());
}
#[test]
fn identification_text_only_removes_terminal_padding() {
    assert_eq!(identification_text(b"EV_GatewUDS\0"), Some("EV_GatewUDS"));
    assert_eq!(identification_text(b"Part 123  \0"), Some("Part 123"));
    assert_eq!(identification_text(b"EV\0XYZ"), None);
    assert_eq!(identification_text(&[0xff]), None);
    assert_eq!(identification_text(&[]), None);
}

#[test]
fn vw526_combines_msb_first_status_with_gateway_address_slots() {
    use vcds_cli::gateway::decode_vw526;
    let addresses = [1, 2, 3, 4, 5, 6, 8, 9];
    let protocols = [1, 1, 1, 0, 2, 2, 1, 2];
    let rows = decode_vw526(&[0x90], &[0x92], &addresses, Some(&protocols)).unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (r.address.as_str(), r.present, r.configured, r.protocol_code))
            .collect::<Vec<_>>(),
        [
            ("01", true, true, Some(1)),
            ("04", true, true, Some(0)),
            ("08", false, true, Some(1))
        ]
    );
    assert!(decode_vw526(&[0x80], &[0x80], &[0; 8], None).is_err());
    assert!(decode_vw526(&[0x80], &[0x80], &[1], None).is_err());
}
