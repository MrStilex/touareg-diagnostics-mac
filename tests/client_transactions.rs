use anyhow::{Result, bail};
use std::{collections::VecDeque, time::Duration};
use vcds_cli::{
    client::{AdapterClient, ByteTransport, ConfigurableTransport},
    commands::Request,
    hc::encode_request,
};

#[derive(Default)]
struct Scripted {
    on_write: VecDeque<Vec<Vec<u8>>>,
    input: VecDeque<Vec<u8>>,
    writes: Vec<Vec<u8>>,
    baud: Vec<u32>,
    fail_write: bool,
}
impl ByteTransport for Scripted {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.writes.push(bytes.to_vec());
        if self.fail_write {
            bail!("simulated short write");
        }
        self.input
            .extend(self.on_write.pop_front().unwrap_or_default());
        Ok(())
    }
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        if let Some(bytes) = self.input.pop_front() {
            return Ok(bytes);
        }
        std::thread::sleep(timeout);
        Ok(vec![])
    }
}
impl ConfigurableTransport for Scripted {
    fn set_baud(&mut self, baud: u32) -> Result<()> {
        self.baud.push(baud);
        Ok(())
    }
    fn purge_rx(&mut self) -> Result<()> {
        self.input.clear();
        Ok(())
    }
    fn set_break(&mut self, _: bool) -> Result<()> {
        Ok(())
    }
}
fn response(payload: &[u8]) -> Vec<u8> {
    let mut frame = encode_request(payload).unwrap();
    frame[0] = 0x4d;
    let last = frame.len() - 1;
    frame[last] = frame[..last].iter().fold(0, |a, b| a ^ b);
    frame
}
#[test]
fn public_build_does_not_send_adapter_setup() {
    let mut transport = Scripted::default();
    let mut client = AdapterClient::new(&mut transport);
    let config = vcds_cli::can::CanConfiguration {
        timing_selector: 0,
        masks: [[0; 3]; 2],
        filters: [[0; 3]; 6],
        buffers: [0; 2],
    };
    assert!(
        client
            .configure_can(&config, &[0; 24], Duration::from_secs(1))
            .is_err()
    );
    assert!(client.refresh_can_state(&[0; 24]).is_err());
    assert!(transport.writes.is_empty());
}

#[test]
fn write_failure_poisons_session_without_retry() {
    let mut transport = Scripted {
        fail_write: true,
        ..Scripted::default()
    };
    let mut client = AdapterClient::new(&mut transport);
    assert!(client.version(Duration::from_millis(1)).is_err());
    assert!(client.version(Duration::from_millis(1)).is_err());
    assert_eq!(transport.writes.len(), 1);
}

#[test]
fn rejects_partial_frame_even_when_prefix_checksum_is_zero() {
    let mut transport = Scripted {
        on_write: [vec![vec![0x4d, 7, 2, 0x48]]].into(),
        ..Scripted::default()
    };
    assert!(
        AdapterClient::new(&mut transport)
            .version(Duration::from_millis(20))
            .is_err()
    );
    assert_eq!(transport.writes.len(), 1);
}

#[test]
fn host_baud_switch_requires_both_acknowledgments() {
    for second in [0xfd, 0xfe] {
        let mut transport = Scripted {
            on_write: [vec![[response(&[0xfe]), response(&[second])].concat()]].into(),
            ..Scripted::default()
        };
        let result = AdapterClient::new(&mut transport).change_host_baud(Duration::from_millis(20));
        assert_eq!(result.is_ok(), second == 0xfd);
        assert_eq!(transport.baud, [115_200]);
        assert_eq!(transport.writes[0], [0x53, 8, 3, 0, 0xc2, 1, 0, 0x9b]);
        if second == 0xfd {
            assert_eq!(transport.writes[1], [0x53, 4, 0xfe, 0xa9]);
        } else {
            assert_eq!(transport.writes.len(), 1);
        }
    }
}

#[test]
fn status_only_until_deadline_does_not_loop_forever() {
    let mut transport = Scripted::default();
    assert!(
        AdapterClient::new(&mut transport)
            .version(Duration::from_millis(1))
            .is_err()
    );
    assert_eq!(transport.writes.len(), 1);
}

#[test]
fn stale_coalesced_reply_cannot_satisfy_a_new_transaction() {
    let reply = response(&[2, 0x12, 0x34, 0x43]);
    let mut transport = Scripted {
        on_write: [vec![[reply.clone(), reply].concat()]].into(),
        ..Scripted::default()
    };
    let mut client = AdapterClient::new(&mut transport);
    assert_eq!(
        client.version(Duration::from_millis(20)).unwrap().raw,
        0x1234
    );
    assert!(client.version(Duration::from_millis(20)).is_err());
    assert_eq!(transport.writes.len(), 1);
}

#[test]
fn kline_handoff_requires_init_and_preserves_coalesced_raw_bytes() {
    assert!(
        AdapterClient::new(Scripted::default())
            .into_raw_line()
            .is_err()
    );
    // Framed HC84 reply followed immediately by raw ECU bytes in the same read.
    let mut frame = vec![0x4d, 10, 0x84, 0xa0, 0x28, 0, 0, 8, 8];
    frame.push(frame.iter().fold(0, |acc, byte| acc ^ byte));
    frame.extend([0x83, 0xf1, 1]);
    let mut transport = Scripted::default();
    transport.on_write.push_back(vec![frame]);
    let mut adapter = AdapterClient::new(transport);
    adapter
        .command(
            &Request::SlowInit {
                address: 1,
                timing: 25,
            },
            Duration::from_secs(1),
        )
        .unwrap();
    let mut line = adapter.into_raw_line().unwrap();
    assert_eq!(
        line.read(Duration::from_millis(1)).unwrap(),
        [0x83, 0xf1, 1]
    );
}
