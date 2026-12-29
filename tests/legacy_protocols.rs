use anyhow::{Result, ensure};
use std::{cell::Cell, collections::VecDeque, rc::Rc, time::Duration};
use vcds_cli::{
    can::CanFrame,
    client::ByteTransport,
    isotp::{CanLink, Clock},
    kline, kwp, tp20,
    uds::MessageLink,
};
const TIMEOUT: Duration = Duration::from_secs(2);
#[derive(Clone, Default)]
struct FakeClock(Rc<Cell<Duration>>);
impl Clock for FakeClock {
    fn now(&self) -> Duration {
        self.0.get()
    }
    fn sleep(&mut self, t: Duration) {
        self.0.set(self.0.get() + t);
    }
}
struct Replay {
    events: VecDeque<(bool, CanFrame)>,
    clock: FakeClock,
    sent: Vec<(Duration, CanFrame)>,
}
impl Replay {
    fn from_text(text: &str) -> Self {
        let events = text
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|line| {
                let v: Vec<_> = line.split('|').collect();
                (
                    v[0] == "TX",
                    CanFrame {
                        id: u32::from_str_radix(v[1], 16).unwrap(),
                        extended: false,
                        data: v[2]
                            .split_whitespace()
                            .map(|b| u8::from_str_radix(b, 16).unwrap())
                            .collect(),
                    },
                )
            })
            .collect();
        Self {
            events,
            clock: FakeClock::default(),
            sent: vec![],
        }
    }
}
impl CanLink for Replay {
    fn send(&mut self, frame: &CanFrame) -> Result<()> {
        let (tx, expected) = self
            .events
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("unexpected send"))?;
        ensure!(
            tx && *frame == expected,
            "expected {expected:?}, got {frame:?}"
        );
        self.sent.push((self.clock.now(), frame.clone()));
        Ok(())
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>> {
        if self.events.front().is_some_and(|(tx, _)| !tx) {
            self.clock.sleep(Duration::from_micros(10));
            Ok(Some(self.events.pop_front().unwrap().1))
        } else {
            self.clock.sleep(timeout);
            Ok(None)
        }
    }
}

#[test]
fn published_tp20_trace_replays_channel_negotiation_kwp_and_multiframe_response() {
    let bus = Replay::from_text(include_str!("fixtures/protocols/tp20-published.txt"));
    let clock = bus.clock.clone();
    let channel = tp20::Channel::with_clock(bus, clock.clone(), 1, TIMEOUT).unwrap();
    assert_eq!(channel.ids(), (0x740, 0x300));
    assert_eq!(
        channel.parameters().packet_interval,
        Duration::from_millis(10)
    );
    let mut client = kwp::Client::with_clock(channel, clock, TIMEOUT).unwrap();
    assert_eq!(client.start_session(0x89).unwrap(), [0x50, 0x89]);
    let reply = client.local_data(1).unwrap();
    assert_eq!(reply.len(), 26);
    assert_eq!(reply[..2], [0x61, 1]);
    let mut channel = client.into_inner();
    channel.close(TIMEOUT).unwrap();
    assert!(channel.send(&[0x21, 1], TIMEOUT).is_err());
    assert!(channel.into_inner().events.is_empty());
}

#[test]
fn tp20_rejects_bad_routes_parameters_and_ack_sequence() {
    let original = include_str!("fixtures/protocols/tp20-published.txt");
    for (from, to) in [
        ("00 d0 00 03 40 07 01", "00 d0 00 13 40 07 01"),
        ("a1 0f 8a ff 4a ff", "a1 00 8a ff 4a ff"),
        ("a1 0f 8a ff 4a ff", "a1 0f 01 ff 4a ff"),
    ] {
        let bus = Replay::from_text(&original.replace(from, to));
        let clock = bus.clock.clone();
        assert!(tp20::Channel::with_clock(bus, clock, 1, TIMEOUT).is_err());
    }
    let bus = Replay::from_text(&original.replacen("RX|300|b1", "RX|300|b2", 1));
    let clock = bus.clock.clone();
    let mut channel = tp20::Channel::with_clock(bus, clock, 1, TIMEOUT).unwrap();
    assert!(channel.send(&[0x10, 0x89], TIMEOUT).is_err());
    assert!(channel.send(&[0x10, 0x89], TIMEOUT).is_err());
    assert_eq!(channel.into_inner().sent.len(), 3);
}

#[test]
fn tp20_timing_encodings_cover_all_units() {
    for (byte, micros) in [
        (0x32, 5_000),
        (0x4a, 10_000),
        (0x8a, 100_000),
        (0xc2, 200_000),
    ] {
        assert_eq!(tp20::duration(byte), Duration::from_micros(micros));
    }
}

struct Bytes {
    chunks: VecDeque<Vec<u8>>,
    written: Vec<u8>,
    clock: FakeClock,
    echo: bool,
}
impl ByteTransport for Bytes {
    fn write(&mut self, data: &[u8]) -> Result<()> {
        self.written.extend(data);
        if self.echo {
            self.chunks.push_front(data.to_vec());
        }
        Ok(())
    }
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        if let Some(chunk) = self.chunks.pop_front() {
            self.clock.sleep(Duration::from_micros(10));
            Ok(chunk)
        } else {
            self.clock.sleep(timeout);
            Ok(vec![])
        }
    }
}
fn bytes(chunks: Vec<Vec<u8>>, echo: bool) -> Bytes {
    Bytes {
        chunks: chunks.into(),
        written: vec![],
        clock: FakeClock::default(),
        echo,
    }
}

#[test]
fn kline_echo_and_split_coalesced_replies_do_not_lose_bytes() {
    let first = kline::kwp_request(0xf1, 1, &[0x7f, 0x1a, 0x78]).unwrap();
    let second = kline::kwp_request(0xf1, 1, &[0x5a, 0x9b, b'A']).unwrap();
    let mut tail = first[2..].to_vec();
    tail.extend(second);
    let transport = bytes(vec![first[..1].to_vec(), first[1..2].to_vec(), tail], true);
    let clock = transport.clock.clone();
    let line = kline::Link::with_clock(transport, clock.clone(), 1, 0xf1, true);
    let mut client = kwp::Client::with_clock(line, clock, TIMEOUT).unwrap();
    assert_eq!(client.identification(0x9b).unwrap(), [0x5a, 0x9b, b'A']);
    let raw = client.into_inner().into_inner();
    assert_eq!(
        raw.written,
        kline::kwp_request(1, 0xf1, &[0x1a, 0x9b]).unwrap()
    );
}

#[test]
fn kline_bad_checksum_address_or_echo_poison_link_without_retry() {
    let valid = kline::kwp_request(0xf1, 1, &[0x5a, 0x9b, 1]).unwrap();
    for packet in [
        vec![],
        {
            let mut v = valid.clone();
            v[1] = 0;
            v
        },
        {
            let mut v = valid.clone();
            *v.last_mut().unwrap() ^= 1;
            v
        },
    ] {
        let raw = bytes(vec![packet], false);
        let clock = raw.clock.clone();
        let mut line = kline::Link::with_clock(raw, clock, 1, 0xf1, false);
        assert!(line.receive_message(TIMEOUT, TIMEOUT).is_err());
        assert!(line.send_message(&[0x1a, 0x9b], TIMEOUT).is_err());
        assert!(line.into_inner().written.is_empty());
    }
    let raw = bytes(vec![vec![0]], false);
    let clock = raw.clock.clone();
    let mut line = kline::Link::with_clock(raw, clock, 1, 0xf1, true);
    assert!(line.send_message(&[0x1a, 0x9b], TIMEOUT).is_err());
    assert_eq!(line.into_inner().written.len(), 1);
}

#[test]
fn kwp_negative_response_does_not_poison_but_wrong_identifier_does() {
    for (payload, allows_next) in [(vec![0x7f, 0x1a, 0x31], true), (vec![0x5a, 0x90], false)] {
        let packet = kline::kwp_request(0xf1, 1, &payload).unwrap();
        let raw = bytes(vec![packet], true);
        let clock = raw.clock.clone();
        let line = kline::Link::with_clock(raw, clock.clone(), 1, 0xf1, true);
        let mut client = kwp::Client::with_clock(line, clock, TIMEOUT).unwrap();
        let error = client.identification(0x9b).unwrap_err();
        assert_eq!(
            error.downcast_ref::<kwp::NegativeResponse>().is_some(),
            allows_next
        );
        let _ = client.identification(0x9b);
        assert_eq!(
            client.into_inner().into_inner().written.len(),
            if allows_next { 12 } else { 6 }
        );
    }
}

#[test]
fn tp20_channel_test_and_not_ready_are_handled_without_retransmission() {
    let trace = include_str!("fixtures/protocols/tp20-published.txt").replacen(
        "RX|300|b1",
        "RX|300|a3\nTX|740|a1 0f 8a ff 32 ff\nRX|300|91\nRX|300|b1",
        1,
    );
    let bus = Replay::from_text(&trace);
    let clock = bus.clock.clone();
    let channel = tp20::Channel::with_clock(bus, clock.clone(), 1, TIMEOUT).unwrap();
    let mut client = kwp::Client::with_clock(channel, clock, TIMEOUT).unwrap();
    client.start_session(0x89).unwrap();
    client.local_data(1).unwrap();
    let mut channel = client.into_inner();
    channel.close(TIMEOUT).unwrap();
    assert!(channel.into_inner().events.is_empty());
}

#[test]
fn tp20_receive_sequence_error_stops_without_acknowledging_corrupt_data() {
    let trace = include_str!("fixtures/protocols/tp20-published.txt")
        .replace("RX|300|22 27", "RX|300|25 27");
    let bus = Replay::from_text(&trace);
    let clock = bus.clock.clone();
    let channel = tp20::Channel::with_clock(bus, clock.clone(), 1, TIMEOUT).unwrap();
    let mut client = kwp::Client::with_clock(channel, clock, TIMEOUT).unwrap();
    client.start_session(0x89).unwrap();
    assert!(client.local_data(1).is_err());
    let mut channel = client.into_inner();
    assert!(channel.close(TIMEOUT).is_err());
    assert_eq!(
        channel.into_inner().sent.last().unwrap().1.data,
        [0x11, 0, 2, 0x21, 1]
    );
}

#[test]
fn kline_extended_length_response_is_bounded_and_checksum_checked() {
    let mut packet = vec![0x80, 0xf1, 1, 70];
    packet.extend([0xaa; 70]);
    packet.push(
        packet
            .iter()
            .fold(0_u8, |sum, byte| sum.wrapping_add(*byte)),
    );
    let raw = bytes(vec![packet], false);
    let clock = raw.clock.clone();
    let mut line = kline::Link::with_clock(raw, clock, 1, 0xf1, false);
    assert_eq!(line.receive_message(TIMEOUT, TIMEOUT).unwrap(), [0xaa; 70]);
}
