//! Explicit FT232R-compatible probes. No OUT requests or UART configuration.

use anyhow::Result;
use nusb::Device;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn probe_bulk(device: &Device) -> Result<()> {
    use anyhow::{Context, ensure};
    use nusb::{
        MaybeFuture,
        transfer::{Buffer, Bulk, In, TransferError},
    };
    use std::time::Duration;

    let descriptor = device.device_descriptor();
    ensure!(
        descriptor.vendor_id() == 0x0403
            && descriptor.product_id() == 0xfa24
            && descriptor.device_version() == 0x0600,
        "bulk probe is limited to the inspected 0403:fa24 / bcdDevice 0600 adapter"
    );
    let interface = device
        .claim_interface(0)
        .wait()
        .context("could not claim interface 0; no kernel driver will be detached")?;
    let result = (|| -> Result<()> {
        let mut endpoint = interface
            .endpoint::<Bulk, In>(0x81)
            .context("could not open bulk IN endpoint 0x81")?;
        ensure!(
            endpoint.max_packet_size() == 64,
            "expected a 64-byte endpoint"
        );
        println!(
            "Reading up to 3 packets from 0x81, 1-second timeout each; queued data may be consumed."
        );
        for number in 1..=3 {
            // Request one packet so status-byte boundaries stay unambiguous.
            let completion = endpoint.transfer_blocking(Buffer::new(64), Duration::from_secs(1));
            let bytes = &completion.buffer[..];
            println!(
                "Bulk IN {number}: {} bytes, status {:?}, raw {bytes:02x?}",
                bytes.len(),
                completion.status
            );
            if completion.status == Err(TransferError::Cancelled) {
                println!("Read timed out or was cancelled; stopping without retry.");
                break;
            }
            completion
                .status
                .context("bulk IN failed; stopping without reset or clear-halt")?;
            if bytes.len() < 2 {
                println!("Packet has no complete FTDI status pair; stopping.");
                break;
            }
            println!(
                "  Assuming FTDI framing: modem=0x{:02x}, line=0x{:02x}, payload={:02x?}",
                bytes[0],
                bytes[1],
                &bytes[2..]
            );
        }
        Ok(())
    })();
    interface
        .release()
        .wait()
        .context("failed to release interface 0")?;
    result
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn probe_bulk(_device: &Device) -> Result<()> {
    anyhow::bail!("FTDI bulk probe currently supports Linux and macOS only")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn probe(device: &Device) -> Result<()> {
    use anyhow::{Context, ensure};
    use nusb::{
        MaybeFuture,
        transfer::{ControlIn, ControlType, Recipient},
    };
    use std::time::Duration;

    let descriptor = device.device_descriptor();
    ensure!(
        descriptor.vendor_id() == 0x0403
            && descriptor.product_id() == 0xfa24
            && descriptor.device_version() == 0x0600,
        "FTDI probe is limited to the inspected 0403:fa24 / bcdDevice 0600 adapter"
    );

    // FT232R uses channel index 0. See Linux ftdi_determine_type(),
    // _read_latency_timer(), and FTDI_SIO_GET_MODEM_STATUS in ftdi_sio.h.
    for (name, request, length) in [
        ("GET_MODEM_STATUS", 0x05, 2),
        ("GET_LATENCY_TIMER", 0x0a, 1),
    ] {
        println!(
            "FTDI {name}: bmRequestType=c0 request={request:02x} value=0000 index=0000 length={length}"
        );
        let bytes = device
            .control_in(
                ControlIn {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Device,
                    request,
                    value: 0,
                    index: 0,
                    length,
                },
                Duration::from_secs(1),
            )
            .wait()
            .with_context(|| format!("{name} failed; probe stopped"))?;
        println!("  Response: {bytes:02x?}");
        ensure!(
            bytes.len() == usize::from(length),
            "{name}: expected {length} bytes, received {}; probe stopped",
            bytes.len()
        );
        if request == 0x0a {
            println!("  Latency timer: {} ms", bytes[0]);
        } else {
            println!(
                "  Modem status: 0x{:02x}; line status: 0x{:02x}",
                bytes[0], bytes[1]
            );
        }
    }
    println!("Both FTDI reads succeeded. MCU protocol and bulk framing remain unverified.");
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn probe(_device: &Device) -> Result<()> {
    anyhow::bail!("FTDI probe currently supports Linux and macOS only")
}
