use anyhow::Result;
use std::{cell::Cell, collections::VecDeque, rc::Rc, time::Duration};
use vcds_cli::{
    can::CanFrame,
    isotp::{CanLink, Clock, IsoTp},
    obd::{self, Addressing, Client, NegativeResponse},
    simulator::DemoObd,
    uds::MessageLink,
};
#[derive(Clone, Default)]
struct TestClock(Rc<Cell<Duration>>);
impl Clock for TestClock {
    fn now(&self) -> Duration {
        self.0.get()
    }
    fn sleep(&mut self, duration: Duration) {
        self.0.set(self.0.get() + duration);
    }
}
const WINDOW: Duration = Duration::from_millis(100);

struct Bus {
    input: VecDeque<CanFrame>,
    sent: Vec<CanFrame>,
    clock: TestClock,
    fail: bool,
}
impl Bus {
    fn new(input: Vec<CanFrame>) -> Self {
        Self {
            input: input.into(),
            sent: vec![],
            clock: TestClock::default(),
            fail: false,
        }
    }
}
impl CanLink for Bus {
    fn send(&mut self, frame: &CanFrame) -> Result<()> {
        self.sent.push(frame.clone());
        Ok(())
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>> {
        anyhow::ensure!(!self.fail, "USB disconnected");
        let frame = self.input.pop_front();
        self.clock.sleep(if frame.is_some() {
            Duration::from_millis(1)
        } else {
            timeout
        });
        Ok(frame)
    }
}
fn frame(id: u32, extended: bool, data: &[u8]) -> CanFrame {
    CanFrame {
        id,
        extended,
        data: data.to_vec(),
    }
}
fn supported(id: u32, extended: bool) -> CanFrame {
    frame(id, extended, &[6, 0x41, 0, 0x80, 0, 0, 1, 0x55])
}

#[test]
fn discovers_multiple_responders_deduplicates_and_excludes_unrelated_traffic() {
    let mut bus = Bus::new(vec![
        supported(0x77a, false),
        supported(0x7e8, true),
        frame(0x7e8, false, &[3, 0x41, 5, 80]),
        frame(0x7e9, false, &[3, 0x7f, 1, 0x11]),
        supported(0x7e9, false),
        supported(0x7e8, false),
        supported(0x7e8, false),
    ]);
    let clock = bus.clock.clone();
    let replies = obd::discover(&mut bus, &clock, Addressing::Standard, WINDOW).unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(
        (replies[0].route.tx_id, replies[0].route.rx_id),
        (0x7e0, 0x7e8)
    );
    assert_eq!(replies[1].route.tx_id, 0x7e1);
    assert_eq!(replies[0].supported_pids, [1, 32]);
    assert_eq!(bus.sent.len(), 1);
    assert_eq!(bus.sent[0].id, 0x7df);
    assert_eq!(bus.sent[0].data[..3], [2, 1, 0]);
}

#[test]
fn learns_extended_physical_addresses_from_responder_source() {
    let mut bus = Bus::new(vec![
        supported(0x18da_f110, true),
        supported(0x18da_f142, true),
        supported(0x18da_1010, true),
        supported(0x7e8, false),
    ]);
    let clock = bus.clock.clone();
    let replies = obd::discover(&mut bus, &clock, Addressing::Extended, WINDOW).unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0].route.tx_id, 0x18da_10f1);
    assert_eq!(replies[1].route.tx_id, 0x18da_42f1);
    assert!(replies.iter().all(|r| r.route.extended));
    assert_eq!(bus.sent[0].id, 0x18db_33f1);
    assert!(bus.sent[0].extended);
}

#[test]
fn no_reply_is_empty_but_transport_errors_are_not_hidden_or_retried() {
    let mut bus = Bus::new(vec![]);
    let clock = bus.clock.clone();
    assert!(
        obd::discover(&mut bus, &clock, Addressing::Standard, WINDOW)
            .unwrap()
            .is_empty()
    );
    assert_eq!(clock.now(), WINDOW);
    bus.fail = true;
    assert!(obd::discover(&mut bus, &clock, Addressing::Standard, WINDOW).is_err());
    assert_eq!(bus.sent.len(), 2);
}

#[test]
fn discovery_rejects_malformed_conflicting_replies_and_caps_busy_bus() {
    let mut conflicting = supported(0x7e8, false);
    conflicting.data[3] = 0x40;
    for frames in [
        vec![frame(0x7e8, false, &[7, 0x41, 0, 0, 0, 0, 0, 0])],
        vec![supported(0x7e8, false), conflicting],
    ] {
        let mut bus = Bus::new(frames);
        let clock = bus.clock.clone();
        assert!(obd::discover(&mut bus, &clock, Addressing::Standard, WINDOW).is_err());
        assert_eq!(bus.sent.len(), 1);
    }
    let mut bus = Bus::new(vec![supported(0x77a, false); 1000]);
    let clock = bus.clock.clone();
    assert!(
        obd::discover(&mut bus, &clock, Addressing::Standard, WINDOW)
            .unwrap()
            .is_empty()
    );
    assert_eq!(clock.now(), WINDOW);
    assert!(!bus.input.is_empty());
}

#[test]
fn bitmap_and_vin_validate_structure_without_model_assumptions() {
    assert_eq!(
        obd::supported_pids(9, 0, &[0x49, 0, 0x50, 0, 0, 0]).unwrap(),
        [2, 4]
    );
    assert_eq!(
        obd::supported_pids(1, 32, &[0x41, 32, 0x80, 0, 0, 1]).unwrap(),
        [33, 64]
    );
    for response in [vec![], vec![0x49, 0, 0, 0, 0], vec![0x49, 1, 0, 0, 0, 0]] {
        assert!(obd::supported_pids(9, 0, &response).is_err());
    }
    let mut response = vec![0x49, 2, 1];
    response.extend_from_slice(b"1D4GP00R55B123456"); // ELM manual CAN example VIN.
    assert_eq!(obd::vin(&response).unwrap(), "1D4GP00R55B123456");
    response.pop();
    assert!(obd::vin(&response).is_err());
    response = vec![0x49, 2, 1];
    response.extend_from_slice(b"WVWZZZ1JZYW000001");
    assert_eq!(obd::vin(&response).unwrap(), "WVWZZZ1JZYW000001");
    response[3] = b'I';
    assert!(obd::vin(&response).is_err());
    response[3] = b'W';
    response[2] = 2;
    assert!(obd::vin(&response).is_err());
}

struct Messages {
    responses: VecDeque<Vec<u8>>,
    sent: Vec<Vec<u8>>,
    clock: TestClock,
}
impl Messages {
    fn new(responses: Vec<Vec<u8>>) -> Self {
        Self {
            responses: responses.into(),
            sent: vec![],
            clock: TestClock::default(),
        }
    }
}
impl MessageLink for Messages {
    fn send_message(&mut self, bytes: &[u8], _: Duration) -> Result<()> {
        self.sent.push(bytes.to_vec());
        Ok(())
    }
    fn receive_message(&mut self, _: Duration, _: Duration) -> Result<Vec<u8>> {
        self.clock.sleep(Duration::from_millis(1));
        self.responses
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("no response"))
    }
}

#[test]
fn physical_reads_handle_pending_and_nrc_without_resending_or_poisoning_valid_negative() {
    let messages = Messages::new(vec![
        vec![0x7f, 9, 0x78],
        vec![0x7f, 9, 0x12],
        vec![0x49, 0, 0, 0, 0, 0],
    ]);
    let clock = messages.clock.clone();
    let mut client = Client::with_clock(messages, clock, WINDOW).unwrap();
    assert_eq!(
        client
            .read_pid(9, 0)
            .unwrap_err()
            .downcast_ref::<NegativeResponse>()
            .unwrap()
            .code,
        0x12
    );
    assert_eq!(client.read_pid(9, 0).unwrap(), [0x49, 0, 0, 0, 0, 0]);
    assert_eq!(client.into_inner().sent, [vec![9, 0], vec![9, 0]]);
}

#[test]
fn physical_reads_reject_write_modes_and_stop_after_bad_response_or_deadline() {
    for replies in [
        vec![vec![0x49, 2, 1]],
        vec![vec![0x7f, 1, 0x12]],
        vec![vec![]],
        vec![vec![0x7f, 9, 0x78]; 100],
    ] {
        let messages = Messages::new(replies);
        let clock = messages.clock.clone();
        let mut client = Client::with_clock(messages, clock, Duration::from_millis(3)).unwrap();
        assert!(client.read_pid(4, 0).is_err());
        assert!(client.read_pid(9, 0).is_err());
        assert!(client.read_pid(9, 0).is_err());
        assert_eq!(client.into_inner().sent, [vec![9, 0]]);
    }
}

#[test]
fn discovered_routes_read_multiframe_vin_through_real_isotp_for_both_formats() {
    for format in [Addressing::Standard, Addressing::Extended] {
        let mut bus = DemoObd::new(format.extended());
        let replies = obd::discover(
            &mut bus,
            &vcds_cli::isotp::SystemClock::default(),
            format,
            Duration::from_millis(5),
        )
        .unwrap();
        assert_eq!(replies.len(), 2);
        for responder in replies {
            let mut client = Client::new(
                IsoTp::new(&mut bus, responder.route.config()).unwrap(),
                WINDOW,
            )
            .unwrap();
            let bitmap = client.read_pid(9, 0).unwrap();
            assert!(obd::supported_pids(9, 0, &bitmap).unwrap().contains(&2));
            assert_eq!(
                obd::vin(&client.read_pid(9, 2).unwrap()).unwrap(),
                "WVWZZZ1JZYW000001"
            );
        }
    }
}

#[test]
fn empty_standard_probe_leaves_bus_usable_for_extended_discovery() {
    let mut bus = DemoObd::new(true);
    let clock = vcds_cli::isotp::SystemClock::default();
    assert!(
        obd::discover(
            &mut bus,
            &clock,
            Addressing::Standard,
            Duration::from_millis(5)
        )
        .unwrap()
        .is_empty()
    );
    let replies = obd::discover(
        &mut bus,
        &clock,
        Addressing::Extended,
        Duration::from_millis(5),
    )
    .unwrap();
    assert_eq!(replies.len(), 2);
}

#[test]
fn response_pending_count_is_bounded_even_with_time_remaining() {
    let messages = Messages::new(vec![vec![0x7f, 9, 0x78]; 100]);
    let clock = messages.clock.clone();
    let mut client = Client::with_clock(messages, clock, Duration::from_secs(10)).unwrap();
    assert!(
        client
            .read_pid(9, 0)
            .unwrap_err()
            .to_string()
            .contains("pending limit")
    );
    assert_eq!(client.into_inner().sent, [vec![9, 0]]);
}
