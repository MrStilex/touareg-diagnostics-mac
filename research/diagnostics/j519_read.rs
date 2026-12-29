use anyhow::{Context, Result, bail};
use std::{
    fs::File,
    io::{Read, Write},
    net::TcpStream,
    time::Duration,
};
use vcds_cli::{
    can::CanConfiguration,
    client::{AdapterClient, ByteTransport},
    commands::Request,
    kwp, tp20,
};

struct TcpTransport(TcpStream);

impl ByteTransport for TcpTransport {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.0.write_all(bytes)?;
        Ok(())
    }

    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        self.0
            .set_read_timeout(Some(timeout.max(Duration::from_micros(1))))?;
        let mut buffer = vec![0; 4096];
        match self.0.read(&mut buffer) {
            Ok(0) => bail!("USB bridge disconnected"),
            Ok(size) => {
                buffer.truncate(size);
                Ok(buffer)
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(vec![])
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn main() -> Result<()> {
    let stream = TcpStream::connect_timeout(
        &"127.0.0.1:5555".parse().expect("constant socket address"),
        Duration::from_secs(2),
    )?;
    stream.set_nodelay(true)?;
    let mut transport = TcpTransport(stream);
    let mut adapter = AdapterClient::new(&mut transport);

    let version = adapter.version(Duration::from_secs(3))?;
    println!(
        "adapter version=0x{:04X} type=0x{:02X}",
        version.raw, version.type_code
    );

    let mut entropy = [0_u8; 24];
    File::open("/dev/urandom")?.read_exact(&mut entropy)?;
    let setup = CanConfiguration {
        timing_selector: 0,
        masks: [[0; 3]; 2],
        filters: [[0; 3]; 6],
        buffers: [0x64, 0x60],
    };
    adapter
        .configure_can(&setup, &entropy, Duration::from_secs(2))
        .context("configure CAN")?;
    println!("CAN configured (selector 0)");

    let operation = (|| -> Result<()> {
        let channel = tp20::Channel::open(&mut adapter, 0x09, Duration::from_secs(3))
            .context("open TP2.0 channel to logical address 09")?;
        let (tx_id, rx_id) = channel.ids();
        println!("TP2.0 address 09 open: TX={tx_id:03X} RX={rx_id:03X}");
        let mut client = kwp::Client::new(channel, Duration::from_secs(3))?;
        let session = client.start_session(0x89).context("start KWP session 89")?;
        println!("KWP session: {:02X?}", session);

        for id in [0x9b_u8, 0x91, 0x92, 0x94, 0x95, 0x9a] {
            match client.identification(id) {
                Ok(reply) => println!("1A {id:02X}: {:02X?}", reply),
                Err(error) if error.downcast_ref::<kwp::NegativeResponse>().is_some() => {
                    println!("1A {id:02X}: {error}");
                }
                Err(error) => return Err(error.context(format!("identification 1A {id:02X}"))),
            }
        }

        let _ = client.stop_session().context("stop KWP session")?;
        let mut channel = client.into_inner();
        channel
            .close(Duration::from_secs(2))
            .context("close TP2.0 channel")?;
        Ok(())
    })();

    // A TP2.0 timeout is an expected diagnostic outcome, not a reason to leave
    // the HC firmware in CAN mode. Always attempt cleanup while the HC client
    // is still healthy; this prevents the next process from receiving FF 20.
    let cleanup = adapter
        .command(&Request::KMode, Duration::from_secs(2))
        .context("return adapter to KMode");
    match (operation, cleanup) {
        (Ok(()), Ok(_)) => {
            println!("read-only J519 session closed cleanly");
            Ok(())
        }
        (Err(error), Ok(_)) => Err(error.context("J519 read failed; adapter cleanup succeeded")),
        (Ok(()), Err(cleanup)) => Err(cleanup),
        (Err(error), Err(cleanup)) => Err(error.context(format!(
            "J519 read failed and adapter cleanup also failed: {cleanup:#}"
        ))),
    }
}
