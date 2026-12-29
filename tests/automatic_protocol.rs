use anyhow::Result;
use std::{collections::VecDeque, time::Duration};
use vcds_cli::{
    auto_diag::{self, Identification},
    can::CanFrame,
    isotp::CanLink,
    obd,
    protocol::{self, Candidate, ObdTransport},
};

#[derive(Clone, Copy)]
enum Mode {
    Uds,
    Tp20,
    NoReply,
    BadReply,
    Partial,
    Pending,
    Disconnected,
}
struct Bus {
    mode: Mode,
    queue: VecDeque<CanFrame>,
    sent: Vec<CanFrame>,
    sequence: u8,
}
impl Bus {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            queue: VecDeque::new(),
            sent: vec![],
            sequence: 0,
        }
    }
    fn queue(&mut self, id: u32, data: Vec<u8>) {
        self.queue.push_back(CanFrame {
            id,
            extended: false,
            data,
        });
    }
}
impl CanLink for Bus {
    fn send(&mut self, frame: &CanFrame) -> Result<()> {
        self.sent.push(frame.clone());
        match (frame.id, frame.data.as_slice()) {
            (0x7df, [2, 1, 0, ..]) => self.queue(0x7e8, vec![6, 0x41, 0, 0x80, 0, 0, 0]),
            (0x7e0, [3, 0x22, 0xf1, 0x87, ..]) => match self.mode {
                Mode::Uds => self.queue(0x7e8, vec![7, 0x62, 0xf1, 0x87, b'P', b'A', b'R', b'T']),
                Mode::BadReply => self.queue(0x7e8, vec![3, 0x62, 0xf1, 0x89]),
                Mode::Partial => self.queue(0x7e8, vec![0x10, 20, 0x62, 0xf1, 0x87, 1, 2, 3]),
                Mode::Pending => self.queue(0x7e8, vec![3, 0x7f, 0x22, 0x78]),
                _ => {}
            },
            (0x200, [1, 0xc0, 0, 0x10, 0, 3, 1]) if matches!(self.mode, Mode::Tp20) => {
                self.queue(0x201, vec![0, 0xd0, 0, 3, 0xa0, 6, 1]);
            }
            (0x6a0, [0xa0, ..]) => self.queue(0x300, vec![0xa1, 15, 0x8a, 0xff, 0, 0xff]),
            (0x6a0, [0xa8]) => self.queue(0x300, vec![0xa8]),
            (0x6a0, [op, 0, len, service, params @ ..]) if op >> 4 == 1 => {
                self.queue(0x300, vec![0xb0 | ((op + 1) & 15)]);
                let mut payload = vec![service + 0x40];
                payload.extend(params);
                if *service == 0x1a {
                    payload.extend(b"OLD");
                }
                assert_eq!(usize::from(*len), params.len() + 1);
                let mut reply = vec![
                    0x10 | self.sequence,
                    0,
                    u8::try_from(payload.len()).unwrap(),
                ];
                reply.extend(payload);
                self.sequence = (self.sequence + 1) & 15;
                self.queue(0x300, reply);
            }
            _ => {}
        }
        Ok(())
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>> {
        if matches!(self.mode, Mode::Disconnected) {
            anyhow::bail!("USB disconnected");
        }
        if let Some(frame) = self.queue.pop_front() {
            Ok(Some(frame))
        } else {
            std::thread::sleep(timeout);
            Ok(None)
        }
    }
}
fn route() -> obd::Route {
    obd::Route {
        tx_id: 0x7e0,
        rx_id: 0x7e8,
        extended: false,
    }
}

#[test]
fn obd_mapping_selects_candidate_families_without_assuming_a_protocol_version() {
    assert_eq!(
        protocol::candidates(ObdTransport::Can11),
        [Candidate::UdsIsoTp, Candidate::KwpTp20]
    );
    assert_eq!(
        protocol::candidates(ObdTransport::Can29),
        [Candidate::UdsIsoTp]
    );
    assert_eq!(
        protocol::candidates(ObdTransport::KwpFastInit),
        [Candidate::KwpKline]
    );
    assert_eq!(protocol::logical_address(route()), Some(1));
    assert_eq!(
        protocol::logical_address(obd::Route {
            tx_id: 0x710,
            rx_id: 0x77a,
            extended: false
        }),
        None
    );
}

#[test]
fn discovers_obd_then_selects_uds_or_negotiates_tp20_without_user_parameters() {
    for mode in [Mode::Uds, Mode::Tp20] {
        let mut bus = Bus::new(mode);
        let responders = obd::discover(
            &mut bus,
            &vcds_cli::isotp::SystemClock::default(),
            obd::Addressing::Standard,
            Duration::from_millis(10),
        )
        .unwrap();
        let result =
            auto_diag::identify(&mut bus, responders[0].route, Duration::from_millis(50)).unwrap();
        match result {
            Identification::IsoTpReadDid { value } => assert_eq!(value, b"PART"),
            Identification::KwpTp20 {
                response,
                tx_id,
                rx_id,
            } => {
                assert_eq!(response, [0x5a, 0x9b, b'O', b'L', b'D']);
                assert_eq!((tx_id, rx_id), (0x6a0, 0x300));
                assert_eq!(bus.sent.last().unwrap().data, [0xa8]);
            }
            other => panic!("{other:?}"),
        }
        if matches!(mode, Mode::Uds) {
            assert!(!bus.sent.iter().any(|f| f.id == 0x200));
        }
    }
}

#[test]
fn malformed_partial_pending_and_usb_errors_never_trigger_protocol_fallback() {
    for mode in [
        Mode::BadReply,
        Mode::Partial,
        Mode::Pending,
        Mode::Disconnected,
    ] {
        let mut bus = Bus::new(mode);
        assert!(auto_diag::identify(&mut bus, route(), Duration::from_millis(5)).is_err());
        assert!(!bus.sent.iter().any(|f| f.id == 0x200));
    }
}

#[test]
fn silence_is_unconfirmed_not_absence_and_does_not_loop() {
    let mut bus = Bus::new(Mode::NoReply);
    assert!(matches!(
        auto_diag::identify(&mut bus, route(), Duration::from_millis(5)).unwrap(),
        Identification::Unconfirmed
    ));
    assert_eq!(bus.sent.len(), 2);
}
