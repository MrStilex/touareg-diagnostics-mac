//! Synthetic ECU for CLI demonstrations. No USB or real vehicle data.
//! Uses fixed, explicitly fictional identification and DTC responses.

use crate::{can::CanFrame, isotp::CanLink};
use anyhow::{Result, ensure};
use std::{collections::VecDeque, time::Duration};

pub struct DemoEcu {
    cleared: bool,
    tx_id: u32,
    rx_id: u32,
    extended: bool,
    ready: VecDeque<CanFrame>,
    consecutive: VecDeque<Vec<u8>>,
}
impl DemoEcu {
    pub fn new(tx_id: u32, rx_id: u32, extended: bool) -> Self {
        Self {
            cleared: false,
            tx_id,
            rx_id,
            extended,
            ready: VecDeque::new(),
            consecutive: VecDeque::new(),
        }
    }
    fn queue(&mut self, mut data: Vec<u8>) {
        data.resize(8, 0x55);
        self.ready.push_back(CanFrame {
            id: self.rx_id,
            extended: self.extended,
            data,
        });
    }
    fn reply(&mut self, bytes: &[u8]) -> Result<()> {
        ensure!(
            self.consecutive.is_empty(),
            "simulator received request before previous response finished"
        );
        if bytes.len() <= 7 {
            let mut data = vec![u8::try_from(bytes.len())?];
            data.extend_from_slice(bytes);
            self.queue(data);
        } else {
            let size = u16::try_from(bytes.len())?.to_be_bytes();
            let mut data = vec![0x10 | size[0], size[1]];
            data.extend_from_slice(&bytes[..6]);
            self.queue(data);
            for (index, chunk) in bytes[6..].chunks(7).enumerate() {
                let mut data = vec![0x20 | u8::try_from((index + 1) & 0xf)?];
                data.extend_from_slice(chunk);
                self.consecutive.push_back(data);
            }
        }
        Ok(())
    }
    fn request(&mut self, bytes: &[u8]) -> Result<()> {
        let response = match bytes {
            [0x14, 0xff, 0xff, 0xff] => {
                self.cleared = true;
                vec![0x54]
            }
            [0x19, 2, _] if self.cleared => vec![0x59, 2, 0xff],
            [0x19, 1, _] if self.cleared => vec![0x59, 1, 0xff, 1, 0, 0],
            [0x19, 4 | 6, ..] if self.cleared => vec![0x7f, 0x19, 0x31],
            [1, 0] => vec![0x41, 0, 0x80, 0, 0, 0],
            [9, 0] => vec![0x49, 0, 0x40, 0, 0, 0],
            [9, 2] => {
                let mut response = vec![0x49, 2, 1];
                response.extend_from_slice(b"WVWZZZ1JZYW000001");
                response
            }

            [0x22, hi, lo] => {
                let value: &[u8] = match u16::from_be_bytes([*hi, *lo]) {
                    0xf190 => b"SIMULATEDVIN00001",
                    0xf187 => b"DEMO-PART-NUMBER",
                    0xf189 => b"DEMO-SW-0001",
                    0xf191 => b"DEMO-HW-0001",
                    0xf19e => b"SIMULATED_GATEWAY\0",
                    0xf1a2 => b"000001",
                    0xf197 => b"DEMO SYSTEM",
                    0x2a26 => &[0x01, 0x04],
                    0x04a3 => &[0x01, 0x0c],
                    0x2a28 => &[0, 0x04],
                    _ => return self.reply(&[0x7f, 0x22, 0x31]),
                };
                let mut response = vec![0x62, *hi, *lo];
                response.extend_from_slice(value);
                response
            }
            [0x19, sub @ (4 | 6), 0x12, 0x34, 0x56, record] => {
                if !matches!(*record, 1 | 0xff) {
                    return self.reply(&[0x7f, 0x19, 0x31]);
                }
                let mut response = vec![0x59, *sub, 0x12, 0x34, 0x56, 0x09];
                if *sub == 4 {
                    // Fictional record1, one DID1234, four opaque data bytes.
                    response.extend_from_slice(&[1, 1, 0x12, 0x34, 0xde, 0xad, 0xbe, 0xef]);
                } else {
                    response.extend_from_slice(&[1, 0x12, 0x34, 0x56, 0x78]);
                }
                response
            }
            [0x19, 4 | 6, ..] => vec![0x7f, 0x19, 0x31],
            [0x19, 1, mask] => {
                let count = u8::from(mask & 0x09 != 0) + u8::from(mask & 0x04 != 0);
                vec![0x59, 1, 0xff, 1, 0, count]
            }
            [0x19, 2, mask] => {
                let mut response = vec![0x59, 2, 0xff];
                for record in [[0x12, 0x34, 0x56, 0x09], [0xab, 0xcd, 0xef, 0x04]] {
                    if record[3] & mask != 0 {
                        response.extend_from_slice(&record);
                    }
                }
                response
            }
            [0x10, session @ (1 | 3)] => vec![0x50, *session, 0, 50, 1, 0xf4],
            [sid, ..] => vec![0x7f, *sid, 0x11],
            [] => anyhow::bail!("empty simulator request"),
        };
        self.reply(&response)
    }
}
impl CanLink for DemoEcu {
    fn send(&mut self, frame: &CanFrame) -> Result<()> {
        frame.validate()?;
        ensure!(
            frame.id == self.tx_id && frame.extended == self.extended && !frame.data.is_empty(),
            "unexpected simulator CAN destination"
        );
        match frame.data[0] >> 4 {
            0 => {
                let size = usize::from(frame.data[0] & 0xf);
                ensure!(
                    (1..=7).contains(&size) && frame.data.len() > size,
                    "invalid simulator SF"
                );
                self.request(&frame.data[1..=size])
            }
            3 => {
                ensure!(
                    frame.data.len() >= 3 && frame.data[0] == 0x30 && !self.consecutive.is_empty(),
                    "unexpected simulator flow control"
                );
                let delay = crate::isotp::separation_time(frame.data[2])?;
                let limit = if frame.data[1] == 0 {
                    self.consecutive.len()
                } else {
                    usize::from(frame.data[1])
                };
                for _ in 0..limit {
                    if let Some(data) = self.consecutive.pop_front() {
                        std::thread::sleep(delay);
                        self.queue(data);
                    }
                }
                Ok(())
            }
            _ => anyhow::bail!("demo ECU accepts single-frame diagnostic requests only"),
        }
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>> {
        if let Some(frame) = self.ready.pop_front() {
            return Ok(Some(frame));
        }
        std::thread::sleep(timeout);
        Ok(None)
    }
}

/// Two fictional OBD responders; validates functional discovery and physical follow-up.
pub struct DemoObd {
    ecus: [DemoEcu; 2],
    functional_id: u32,
    ready: VecDeque<CanFrame>,
}
impl DemoObd {
    pub fn new(extended: bool) -> Self {
        let (functional_id, routes) = if extended {
            (
                0x18db_33f1,
                [(0x18da_10f1, 0x18da_f110), (0x18da_1ef1, 0x18da_f11e)],
            )
        } else {
            (0x7df, [(0x7e0, 0x7e8), (0x7e1, 0x7e9)])
        };
        Self {
            ecus: routes.map(|(tx, rx)| DemoEcu::new(tx, rx, extended)),
            functional_id,
            ready: VecDeque::new(),
        }
    }
}
impl CanLink for DemoObd {
    fn send(&mut self, frame: &CanFrame) -> Result<()> {
        frame.validate()?;
        if frame.id == self.functional_id && frame.extended == self.ecus[0].extended {
            ensure!(
                frame.data.get(..3) == Some(&[2, 1, 0]),
                "demo discovery only accepts 01/00"
            );
            for ecu in &self.ecus {
                self.ready.push_back(CanFrame {
                    id: ecu.rx_id,
                    extended: ecu.extended,
                    data: vec![6, 0x41, 0, 0x80, 0, 0, 0, 0x55],
                });
            }
        } else if let Some(ecu) = self
            .ecus
            .iter_mut()
            .find(|e| e.tx_id == frame.id && e.extended == frame.extended)
        {
            ecu.send(frame)?;
            self.ready.append(&mut ecu.ready);
        }
        Ok(())
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<CanFrame>> {
        if let Some(frame) = self.ready.pop_front() {
            return Ok(Some(frame));
        }
        std::thread::sleep(timeout);
        Ok(None)
    }
}
