use anyhow::Result;
use std::{cell::Cell, collections::VecDeque, rc::Rc, time::Duration};
use vcds_cli::{
    can::CanFrame,
    isotp::{CanLink, Clock, Config},
};

#[derive(Clone, Default)]
pub struct TestClock(pub Rc<Cell<Duration>>);
impl Clock for TestClock {
    fn now(&self) -> Duration {
        self.0.get()
    }
    fn sleep(&mut self, duration: Duration) {
        self.0.set(self.0.get() + duration);
    }
}
pub struct Peer {
    pub clock: TestClock,
    pub input: VecDeque<CanFrame>,
    pub sent: Vec<(Duration, CanFrame)>,
}
impl Peer {
    pub fn new(data: Vec<Vec<u8>>) -> Self {
        Self {
            clock: TestClock::default(),
            input: data
                .into_iter()
                .map(|data| CanFrame {
                    id: 0x7e8,
                    extended: false,
                    data,
                })
                .collect(),
            sent: vec![],
        }
    }
}
impl CanLink for Peer {
    fn send(&mut self, frame: &CanFrame) -> Result<()> {
        self.sent.push((self.clock.now(), frame.clone()));
        Ok(())
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>> {
        if let Some(frame) = self.input.pop_front() {
            self.clock.sleep(Duration::from_micros(10));
            Ok(Some(frame))
        } else {
            self.clock.sleep(timeout);
            Ok(None)
        }
    }
}
pub fn config() -> Config {
    Config {
        tx_id: 0x7e0,
        rx_id: 0x7e8,
        extended_id: false,
        padding: 0x55,
        receive_block_size: 2,
        receive_stmin: 0,
        max_wait_frames: 3,
        frame_timeout: Duration::from_millis(100),
    }
}
