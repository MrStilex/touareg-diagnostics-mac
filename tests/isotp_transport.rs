mod support;
use std::time::Duration;
use support::{Peer, config};
use vcds_cli::isotp::{IsoTp, separation_time};

const TIMEOUT: Duration = Duration::from_secs(2);

#[test]
fn sends_boundaries_without_vcds_extra_padding_frame_and_wraps_sequence() {
    for length in [1, 7, 8, 13, 14, 20, 120, 4095] {
        let payload: Vec<_> = (0..length)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        let peer = Peer::new(vec![vec![0x30, 0, 0]]);
        let clock = peer.clock.clone();
        let mut iso = IsoTp::with_clock(peer, config(), clock).unwrap();
        iso.send(&payload, TIMEOUT).unwrap();
        let peer = iso.into_inner();
        if length <= 7 {
            assert_eq!(peer.sent.len(), 1);
            assert_eq!(usize::from(peer.sent[0].1.data[0]), length);
            assert_eq!(&peer.sent[0].1.data[1..=length], payload);
        } else {
            assert_eq!(peer.sent.len(), 1 + (length - 6).div_ceil(7));
            let first = &peer.sent[0].1.data;
            assert_eq!(
                (usize::from(first[0] & 0xf) << 8) | usize::from(first[1]),
                length
            );
            let mut reconstructed = first[2..].to_vec();
            for (index, (_, frame)) in peer.sent[1..].iter().enumerate() {
                assert_eq!(
                    frame.data[0],
                    0x20 | u8::try_from((index + 1) & 0xf).unwrap()
                );
                reconstructed.extend_from_slice(&frame.data[1..]);
            }
            reconstructed.truncate(length);
            assert_eq!(reconstructed, payload);
        }
    }
}

#[test]
fn honors_block_size_wait_and_millisecond_and_microsecond_stmin() {
    let peer = Peer::new(vec![
        vec![0x31, 0, 0],
        vec![0x30, 2, 5],
        vec![0x30, 0, 0xf1],
    ]);
    let clock = peer.clock.clone();
    let mut iso = IsoTp::with_clock(peer, config(), clock).unwrap();
    iso.send(&[0xaa; 27], TIMEOUT).unwrap();
    let peer = iso.into_inner();
    assert_eq!(peer.sent.len(), 4);
    assert!(peer.input.is_empty());
    assert!(peer.sent[1].0.checked_sub(peer.sent[0].0).unwrap() >= Duration::from_millis(5));
    assert!(peer.sent[2].0.checked_sub(peer.sent[1].0).unwrap() >= Duration::from_millis(5));
    assert!(peer.sent[3].0.checked_sub(peer.sent[2].0).unwrap() >= Duration::from_micros(100));
}

#[test]
fn rejects_overflow_wait_storm_bad_flow_control_and_timeout() {
    for input in [
        vec![],
        vec![vec![0x32, 0, 0]],
        vec![vec![0x31, 0, 0]; 4],
        vec![vec![0x30, 0, 0x80]],
        vec![vec![0x30]],
        vec![vec![0x33, 0, 0]],
    ] {
        let peer = Peer::new(input);
        let clock = peer.clock.clone();
        let mut iso = IsoTp::with_clock(peer, config(), clock).unwrap();
        assert!(iso.send(&[0; 8], TIMEOUT).is_err());
        assert!(iso.send(&[1], TIMEOUT).is_err());
        assert_eq!(iso.into_inner().sent.len(), 1);
    }
}

fn multi_reply(length: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
    let payload: Vec<_> = (0..length)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let len = u16::try_from(length).unwrap().to_be_bytes();
    let mut first = vec![0x10 | len[0], len[1]];
    first.extend_from_slice(&payload[..6]);
    let mut frames = vec![first];
    for (index, chunk) in payload[6..].chunks(7).enumerate() {
        let mut frame = vec![0x20 | u8::try_from((index + 1) & 15).unwrap()];
        frame.extend_from_slice(chunk);
        frame.resize(8, 0x55);
        frames.push(frame);
    }
    (payload, frames)
}

#[test]
fn reassembles_multiframe_sends_flow_control_and_preserves_next_message() {
    for length in [8, 13, 20, 130, 4095] {
        let (payload, mut frames) = multi_reply(length);
        frames.push(vec![1, 0x62]);
        let peer = Peer::new(frames);
        let clock = peer.clock.clone();
        let mut iso = IsoTp::with_clock(peer, config(), clock).unwrap();
        assert_eq!(iso.receive(TIMEOUT).unwrap(), payload);
        assert_eq!(iso.receive(TIMEOUT).unwrap(), [0x62]);
        let peer = iso.into_inner();
        let cf_count = (length - 6).div_ceil(7);
        assert_eq!(peer.sent.len(), cf_count.div_ceil(2));
        assert!(peer.sent.iter().all(|(_, f)| f.data[..3] == [0x30, 2, 0]));
    }
}

#[test]
fn rejects_invalid_lengths_short_frames_and_wrong_sequence() {
    for frames in [
        vec![vec![0]],
        vec![vec![8, 1, 2, 3, 4, 5, 6, 7]],
        vec![vec![3, 1]],
        vec![vec![0x10, 0, 0, 0, 0, 0, 0, 0]],
        vec![vec![0x10, 8, 0, 0, 0, 0, 0, 0], vec![0x22, 1, 2]],
        vec![vec![0x10, 9, 0, 0, 0, 0, 0, 0], vec![0x21, 1]],
        vec![vec![0x10, 9, 0, 0, 0, 0, 0, 0]],
    ] {
        let peer = Peer::new(frames);
        let clock = peer.clock.clone();
        let mut iso = IsoTp::with_clock(peer, config(), clock).unwrap();
        assert!(iso.receive(TIMEOUT).is_err());
        assert!(iso.receive(TIMEOUT).is_err());
    }
}

#[test]
fn filters_unrelated_ids_without_using_their_payload() {
    let mut peer = Peer::new(vec![vec![1, 0xaa], vec![1, 0xbb]]);
    peer.input[0].id = 0x123;
    let clock = peer.clock.clone();
    let mut iso = IsoTp::with_clock(peer, config(), clock).unwrap();
    assert_eq!(iso.receive(TIMEOUT).unwrap(), [0xbb]);
}

#[test]
fn validates_addressing_and_stmin_ranges() {
    for value in [0x80, 0xf0, 0xfa, 0xff] {
        assert!(separation_time(value).is_err());
    }
    assert_eq!(separation_time(0xf9).unwrap(), Duration::from_micros(900));
    let mut cfg = config();
    cfg.tx_id = cfg.rx_id;
    assert!(cfg.validate().is_err());
    cfg.tx_id = 0x800;
    assert!(cfg.validate().is_err());
    cfg.extended_id = true;
    assert!(cfg.validate().is_ok());
}

use anyhow::Result;
use std::collections::VecDeque;
use vcds_cli::{
    isotp::Clock,
    uds::{MessageLink, NegativeResponse, Timing, UdsClient, parse_dtcs},
};

struct Messages {
    clock: support::TestClock,
    input: VecDeque<(Duration, Vec<u8>)>,
    sent: Vec<Vec<u8>>,
    waits: Vec<Duration>,
}
impl Messages {
    fn new(input: Vec<Vec<u8>>) -> Self {
        Self {
            clock: support::TestClock::default(),
            input: input
                .into_iter()
                .map(|p| (Duration::from_millis(1), p))
                .collect(),
            sent: vec![],
            waits: vec![],
        }
    }
}
impl MessageLink for Messages {
    fn send_message(&mut self, payload: &[u8], _: Duration) -> Result<()> {
        self.sent.push(payload.to_vec());
        Ok(())
    }
    fn receive_message(&mut self, initial: Duration, _: Duration) -> Result<Vec<u8>> {
        self.waits.push(initial);
        let (delay, message) = self
            .input
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("no ECU response"))?;
        self.clock.sleep(delay);
        Ok(message)
    }
}

#[test]
fn uds_pending_does_not_resend_request_and_is_bounded() {
    let messages = Messages::new(vec![
        vec![0x7f, 0x22, 0x78],
        vec![0x7f, 0x22, 0x78],
        vec![0x62, 0xf1, 0x89, b'1'],
    ]);
    let clock = messages.clock.clone();
    let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
    assert_eq!(uds.read_did(0xf189).unwrap(), b"1");
    let messages = uds.into_inner();
    assert_eq!(messages.sent, [vec![0x22, 0xf1, 0x89]]);
    assert_eq!(
        messages.waits,
        [
            Duration::from_secs(1),
            Duration::from_secs(5),
            Duration::from_secs(5)
        ]
    );
    let messages = Messages::new(vec![vec![0x7f, 0x22, 0x78]; 3]);
    let clock = messages.clock.clone();
    let mut uds = UdsClient::with_clock(
        messages,
        Timing {
            max_pending: 2,
            ..Timing::default()
        },
        clock,
    )
    .unwrap();
    assert!(uds.read_did(0xf189).is_err());
    assert!(uds.read_did(0xf189).is_err());
    assert_eq!(uds.into_inner().sent.len(), 1);
}

#[test]
fn uds_overall_deadline_caps_pending_extensions() {
    let mut messages = Messages::new(vec![vec![0x7f, 0x22, 0x78]; 4]);
    for item in &mut messages.input {
        item.0 = Duration::from_secs(4);
    }
    let clock = messages.clock.clone();
    let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
    assert!(uds.read_did(0xf189).is_err());
    assert_eq!(uds.into_inner().sent.len(), 1);
}

#[test]
fn unsupported_did_is_reported_and_does_not_poison_next_query() {
    let messages = Messages::new(vec![vec![0x7f, 0x22, 0x31], vec![0x62, 0xf1, 0x89, b'2']]);
    let clock = messages.clock.clone();
    let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
    let error = uds.read_did(0xf187).unwrap_err();
    assert_eq!(error.downcast_ref::<NegativeResponse>().unwrap().code, 0x31);
    assert_eq!(uds.read_did(0xf189).unwrap(), b"2");
}

#[test]
fn malformed_or_mismatched_uds_responses_poison_client() {
    for response in [
        vec![],
        vec![0x7f, 0x22],
        vec![0x7f, 0x19, 0x31],
        vec![0x63],
        vec![0x62, 0xf1, 0x87, b'x'],
        vec![0x62, 0xf1, 0x89],
    ] {
        let messages = Messages::new(vec![response]);
        let clock = messages.clock.clone();
        let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
        assert!(uds.read_did(0xf189).is_err());
        assert!(uds.read_did(0xf189).is_err());
        assert_eq!(uds.into_inner().sent.len(), 1);
    }
}

#[test]
fn dtc_reports_preserve_24bit_codes_status_and_empty_results() {
    let report = parse_dtcs(&[0x59, 2, 0xff, 0x12, 0x34, 0x56, 9, 0xab, 0xcd, 0xef, 4]).unwrap();
    assert_eq!(report.records.len(), 2);
    assert_eq!(report.records[0].code, 0x12_3456);
    assert_eq!(
        report.records[0].status_names(),
        ["testFailed", "confirmedDTC"]
    );
    assert_eq!(report.records[1].status_names(), ["pendingDTC"]);
    assert!(parse_dtcs(&[0x59, 2, 0xff]).unwrap().records.is_empty());
    for bad in [vec![0x59, 1, 0xff], vec![0x59, 2], vec![0x59, 2, 0xff, 1]] {
        assert!(parse_dtcs(&bad).is_err());
    }
    let messages = Messages::new(vec![vec![0x59, 2, 0xff]]);
    let clock = messages.clock.clone();
    let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
    assert!(uds.read_dtcs(0xff).unwrap().records.is_empty());
    assert_eq!(uds.into_inner().sent, [vec![0x19, 2, 0xff]]);
}

#[test]
fn explicit_session_updates_p2_and_p2star_in_correct_units() {
    let messages = Messages::new(vec![
        vec![0x50, 3, 0, 50, 1, 0xf4],
        vec![0x7f, 0x22, 0x78],
        vec![0x62, 0xf1, 0x89, b'1'],
    ]);
    let clock = messages.clock.clone();
    let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
    assert!(uds.select_session(2).is_err()); // rejected before any write
    uds.select_session(3).unwrap();
    uds.read_did(0xf189).unwrap();
    let messages = uds.into_inner();
    assert_eq!(messages.sent[0], [0x10, 3]);
    assert_eq!(
        messages.waits,
        [
            Duration::from_secs(1),
            Duration::from_millis(100),
            Duration::from_millis(5050)
        ]
    );
}

#[test]
fn simulated_ecu_exercises_real_isotp_and_uds_including_multiframe_vin() {
    use vcds_cli::simulator::DemoEcu;
    let iso = IsoTp::new(DemoEcu::new(0x7e0, 0x7e8, false), config()).unwrap();
    let mut uds = UdsClient::new(iso, Timing::default()).unwrap();
    uds.select_session(3).unwrap();
    assert_eq!(uds.read_did(0xf190).unwrap(), b"SIMULATEDVIN00001");
    assert_eq!(uds.read_did(0xf189).unwrap(), b"DEMO-SW-0001");
    assert_eq!(uds.read_dtcs(0xff).unwrap().records.len(), 2);
    assert_eq!(uds.read_dtcs(4).unwrap().records.len(), 1);
    uds.select_session(1).unwrap();
}

#[test]
fn first_response_timeout_does_not_cut_off_progressing_multiframe_message() {
    // A 130-byte message takes 19 received frames at 10 us each in this peer.
    // The first arrives before 15 us; completion legitimately takes longer.
    let (payload, frames) = multi_reply(130);
    let peer = Peer::new(frames);
    let clock = peer.clock.clone();
    let mut iso = IsoTp::with_clock(peer, config(), clock).unwrap();
    assert_eq!(
        iso.receive_timed(Duration::from_micros(15), TIMEOUT)
            .unwrap(),
        payload
    );
}

#[test]
fn dtc_count_preserves_unknown_format_and_rejects_malformed_reply() {
    let messages = Messages::new(vec![vec![0x59, 1, 0x19, 0xee, 1, 2]]);
    let clock = messages.clock.clone();
    let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
    let report = uds.read_dtc_count(0xaf).unwrap();
    assert_eq!(report.count, 258);
    assert_eq!(report.format, 0xee);
    assert_eq!(report.status_availability, 0x19);
    assert_eq!(uds.into_inner().sent, [vec![0x19, 1, 0xaf]]);
    for reply in [
        vec![],
        vec![0x59, 1, 0xff, 1, 0],
        vec![0x59, 2, 0xff, 1, 0, 1],
        vec![0x59, 1, 0xff, 1, 0, 1, 0],
    ] {
        let messages = Messages::new(vec![reply]);
        let clock = messages.clock.clone();
        let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
        assert!(uds.read_dtc_count(0xaf).is_err());
        assert!(uds.read_dtc_count(0xaf).is_err());
        assert_eq!(uds.into_inner().sent.len(), 1);
    }
}

#[test]
fn dtc_detail_checks_identity_and_preserves_record_bytes() {
    use vcds_cli::uds::{DtcDetailKind, parse_dtc_detail};
    for kind in [DtcDetailKind::Snapshot, DtcDetailKind::Extended] {
        let reply = vec![0x59, kind.subfunction(), 0, 0x16, 0x61, 9, 1, 2, 0, 0xff];
        let messages = Messages::new(vec![vec![0x7f, 0x19, 0x78], reply.clone()]);
        let clock = messages.clock.clone();
        let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
        let detail = uds.read_dtc_detail(kind, 0x1661, 1).unwrap();
        assert_eq!(detail.raw_response, reply);
        assert_eq!(detail.raw_records, [1, 2, 0, 0xff]);
        assert_eq!(detail.dtc.status, 9);
        assert_eq!(
            uds.into_inner().sent,
            [vec![0x19, kind.subfunction(), 0, 0x16, 0x61, 1]]
        );
        for index in [0, 1, 2, 3, 4, 6] {
            let mut bad = reply.clone();
            bad[index] ^= 1;
            assert!(parse_dtc_detail(kind, 0x1661, 1, &bad).is_err());
        }
        for length in 0..6 {
            assert!(parse_dtc_detail(kind, 0x1661, 1, &reply[..length]).is_err());
        }
        assert!(
            parse_dtc_detail(kind, 0x1661, 1, &reply[..6])
                .unwrap()
                .raw_records
                .is_empty()
        );
    }
}

#[test]
fn malformed_dtc_detail_stops_further_requests_but_nrc_does_not() {
    use vcds_cli::uds::DtcDetailKind;
    let messages = Messages::new(vec![
        vec![0x7f, 0x19, 0x31],
        vec![0x59, 4, 0, 0x16, 0x62, 9],
    ]);
    let clock = messages.clock.clone();
    let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
    assert!(
        uds.read_dtc_detail(DtcDetailKind::Snapshot, 0x1661, 0xff)
            .is_err()
    );
    assert!(
        uds.read_dtc_detail(DtcDetailKind::Snapshot, 0x1661, 0xff)
            .is_err()
    );
    assert!(
        uds.read_dtc_detail(DtcDetailKind::Snapshot, 0x1661, 0xff)
            .is_err()
    );
    assert_eq!(uds.into_inner().sent.len(), 2);
}

#[test]
fn detail_invalid_request_is_rejected_before_send() {
    use vcds_cli::uds::DtcDetailKind;
    let messages = Messages::new(vec![]);
    let clock = messages.clock.clone();
    let mut uds = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
    assert!(
        uds.read_dtc_detail(DtcDetailKind::Snapshot, 0x100_0000, 1)
            .is_err()
    );
    assert!(
        uds.read_dtc_detail(DtcDetailKind::Extended, 0x1661, 0)
            .is_err()
    );
    assert!(uds.into_inner().sent.is_empty());
}

#[test]
fn clear_dtcs_requires_exact_ack_and_never_retries() {
    let messages = Messages::new(vec![vec![0x7f, 0x14, 0x78], vec![0x54]]);
    let clock = messages.clock.clone();
    let mut client = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
    client.clear_dtcs().unwrap();
    assert_eq!(client.into_inner().sent, [vec![0x14, 0xff, 0xff, 0xff]]);
    for replies in [
        vec![],
        vec![vec![0x54, 0]],
        vec![vec![0x55]],
        vec![vec![0x7f, 0x14, 0x22]],
        vec![vec![0x7f, 0x14, 0x31]],
    ] {
        let messages = Messages::new(replies);
        let clock = messages.clock.clone();
        let mut client = UdsClient::with_clock(messages, Timing::default(), clock).unwrap();
        assert!(client.clear_dtcs().is_err());
        assert_eq!(client.into_inner().sent.len(), 1);
    }
}
