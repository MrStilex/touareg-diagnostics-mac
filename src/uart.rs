//! FT232R transport for the inspected 0403:fa24 / 0600 adapter.
//! USB request definitions: Linux `drivers/usb/serial/ftdi_sio.h`.

use anyhow::{Result, ensure};

/// One USB packet contains two FTDI status bytes followed by UART data.
fn uart_payload(packet: &[u8]) -> Result<&[u8]> {
    ensure!(
        (2..=64).contains(&packet.len()),
        "invalid FTDI packet length {}",
        packet.len()
    );
    // OE, PE, FE, BI and FIFO error; THRE/TEMT are not errors.
    ensure!(
        packet[1] & 0x9e == 0,
        "FTDI UART line error: status {:02x}",
        packet[1]
    );
    Ok(&packet[2..])
}

/// Blocking IN timeouts may return bytes received before cancellation.
/// A single-packet read keeps FTDI framing intact even for partial completions.
fn completion_payload(
    status: std::result::Result<(), nusb::transfer::TransferError>,
    actual_len: usize,
    packet: &[u8],
) -> Result<&[u8]> {
    use anyhow::Context;
    use nusb::transfer::TransferError;
    ensure!(actual_len == packet.len(), "USB IN length/buffer mismatch");
    if status != Err(TransferError::Cancelled) {
        status.context("USB bulk IN failed")?;
    }
    if packet.is_empty() {
        return Ok(packet);
    }
    uart_payload(packet)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux {
    use super::completion_payload;
    use crate::client::ByteTransport;
    use anyhow::{Context, Result, ensure};
    use nusb::{
        Device, Endpoint, Interface, MaybeFuture,
        transfer::{Buffer, Bulk, ControlOut, ControlType, In, Out, Recipient, TransferError},
    };
    use std::time::Duration;

    pub struct FtdiUart {
        input: Endpoint<Bulk, In>,
        output: Endpoint<Bulk, Out>,
        interface: Interface,
        trace: bool,
        status_packets: usize,
        device: Device,
    }

    impl FtdiUart {
        pub fn open(device: &Device, trace: bool) -> Result<Self> {
            Self::open_at_baud(device, trace, 115_200)
        }

        pub fn open_at_baud(device: &Device, trace: bool, baud: u32) -> Result<Self> {
            let divisor = baud_divisor(baud)?;
            let descriptor = device.device_descriptor();
            ensure!(
                descriptor.vendor_id() == 0x0403
                    && descriptor.product_id() == 0xfa24
                    && descriptor.device_version() == 0x0600,
                "UART client supports only inspected 0403:fa24 / bcdDevice 0600"
            );
            let interface = device
                .claim_interface(0)
                .wait()
                .context("claim interface 0 (kernel driver is not detached)")?;
            let input = interface
                .endpoint::<Bulk, In>(0x81)
                .context("open bulk IN 81")?;
            let output = interface
                .endpoint::<Bulk, Out>(0x02)
                .context("open bulk OUT 02")?;
            ensure!(
                input.max_packet_size() == 64 && output.max_packet_size() == 64,
                "expected 64-byte bulk endpoints"
            );
            let uart = Self {
                input,
                output,
                interface,
                trace,
                status_packets: 0,
                device: device.clone(),
            };
            // FT232R 3 MHz clock with FTDI fractional divisor encoding.
            // Initial setup purges queues; later baud changes do not purge.
            for (name, request, value) in [
                ("8N1", 4, 8),
                ("latency 1 ms", 9, 1),
                ("host baud", 3, divisor),
                ("purge RX", 0, 1),
                ("purge TX", 0, 2),
                ("clear DTR", 1, 0x0100),
                ("clear RTS", 1, 0x0200),
            ] {
                if trace {
                    eprintln!(
                        "USB control OUT {name}: request={request:02x} value={value:04x} index=0000"
                    );
                }
                device
                    .control_out(
                        ControlOut {
                            control_type: ControlType::Vendor,
                            recipient: Recipient::Device,
                            request,
                            value,
                            index: 0,
                            data: &[],
                        },
                        Duration::from_secs(1),
                    )
                    .wait()
                    .with_context(|| format!("FTDI setup: {name}"))?;
            }
            Ok(uart)
        }

        pub fn close(self) -> Result<()> {
            let Self {
                input,
                output,
                interface,
                ..
            } = self;
            if self.trace && self.status_packets > 0 {
                eprintln!(
                    "FTDI status-only packets: {} (no UART payload)",
                    self.status_packets
                );
            }
            drop(input);
            drop(output);
            interface.release().wait().context("release interface 0")
        }
    }

    impl crate::client::ConfigurableTransport for FtdiUart {
        fn set_baud(&mut self, baud: u32) -> Result<()> {
            self.device
                .control_out(
                    ControlOut {
                        control_type: ControlType::Vendor,
                        recipient: Recipient::Device,
                        request: 3,
                        value: baud_divisor(baud)?,
                        index: 0,
                        data: &[],
                    },
                    Duration::from_secs(1),
                )
                .wait()
                .context("set host baud")
        }
        fn purge_rx(&mut self) -> Result<()> {
            self.device
                .control_out(
                    ControlOut {
                        control_type: ControlType::Vendor,
                        recipient: Recipient::Device,
                        request: 0,
                        value: 1,
                        index: 0,
                        data: &[],
                    },
                    Duration::from_secs(1),
                )
                .wait()
                .context("purge UART RX")
        }
        fn set_break(&mut self, enabled: bool) -> Result<()> {
            self.device
                .control_out(
                    ControlOut {
                        control_type: ControlType::Vendor,
                        recipient: Recipient::Device,
                        request: 4,
                        value: if enabled { 0x4008 } else { 8 },
                        index: 0,
                        data: &[],
                    },
                    Duration::from_secs(1),
                )
                .wait()
                .context("set UART break")
        }
    }

    fn baud_divisor(baud: u32) -> Result<u16> {
        match baud {
            9600 => Ok(0x4138),
            19200 => Ok(0x809c),
            115_200 => Ok(0x001a),
            _ => anyhow::bail!("supported host baud rates: 9600, 19200, 115200"),
        }
    }

    impl ByteTransport for FtdiUart {
        fn write(&mut self, bytes: &[u8]) -> Result<()> {
            if self.trace {
                eprintln!("UART TX: {bytes:02x?}");
            }
            let completion = self
                .output
                .transfer_blocking(Buffer::from(bytes), Duration::from_millis(100));
            completion
                .status
                .context("USB bulk OUT failed; not retrying a possibly partial command")?;
            ensure!(
                completion.actual_len == bytes.len(),
                "short USB write: {} / {} bytes; not retrying",
                completion.actual_len,
                bytes.len()
            );
            Ok(())
        }

        fn read(&mut self, timeout: Duration) -> Result<Vec<u8>> {
            // Exactly one USB packet per transfer: every packet has its own status pair.
            let completion = self.input.transfer_blocking(Buffer::new(64), timeout);
            let status_only = matches!(completion.status, Ok(()) | Err(TransferError::Cancelled))
                && completion.buffer.len() == 2;
            if status_only {
                self.status_packets += 1;
            }
            if self.trace
                && (!status_only || self.status_packets == 1 || completion.status.is_err())
            {
                eprintln!(
                    "USB RX: {:02x?} ({:?})",
                    &completion.buffer[..],
                    completion.status
                );
            }
            // transfer_blocking consumes/cancels its one submitted transfer on
            // timeout. Preserve received bytes; HC/UDS retain their own deadlines.
            let payload =
                completion_payload(completion.status, completion.actual_len, &completion.buffer)?;
            if self.trace && !payload.is_empty() {
                eprintln!("UART RX: {payload:02x?}");
            }
            Ok(payload.to_vec())
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use linux::FtdiUart;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strips_status_without_confusing_status_only_with_uart_data() {
        assert!(uart_payload(&[1, 0x60]).unwrap().is_empty());
        assert_eq!(uart_payload(&[1, 0x60, 0x4d, 7]).unwrap(), [0x4d, 7]);
        for error in [2, 4, 8, 0x10, 0x80] {
            assert!(uart_payload(&[1, 0x60 | error]).is_err());
        }
        assert!(uart_payload(&[1]).is_err());
        assert!(uart_payload(&[0; 65]).is_err());
    }
}

#[cfg(test)]
mod completion_tests {
    use super::completion_payload;
    use nusb::transfer::TransferError;

    #[test]
    fn cancelled_status_only_packet_is_a_read_timeout_not_a_transport_failure() {
        let cancelled = Err(TransferError::Cancelled);
        assert!(completion_payload(cancelled, 0, &[]).unwrap().is_empty());
        // Exact completion observed before gateway flow control and transmission DID.
        assert!(
            completion_payload(cancelled, 2, &[0x01, 0x60])
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn cancelled_read_preserves_uart_prefix_for_incremental_hc_decoder() {
        let mut decoder = crate::hc::ResponseDecoder::default();
        let mut result = None;
        for (status, packet) in [
            (Err(TransferError::Cancelled), vec![1, 0x60, 0x4d, 4]),
            (Ok(()), vec![1, 0x60, 0xfe, 0xb7]),
        ] {
            for &byte in completion_payload(status, packet.len(), &packet).unwrap() {
                if let Some(reply) = decoder.push(byte).unwrap() {
                    result = Some(reply);
                }
            }
        }
        assert_eq!(result.unwrap(), [0xfe]);
    }
    #[test]
    fn cancellation_does_not_hide_bad_framing_line_errors_or_other_usb_errors() {
        let cancelled = Err(TransferError::Cancelled);
        assert!(completion_payload(cancelled, 1, &[1]).is_err());
        assert!(completion_payload(cancelled, 2, &[1, 0x62]).is_err());
        assert!(completion_payload(cancelled, 0, &[1, 0x60]).is_err());
        assert!(completion_payload(cancelled, 65, &[0; 65]).is_err());
        for error in [
            TransferError::Stall,
            TransferError::Disconnected,
            TransferError::Fault,
        ] {
            assert!(completion_payload(Err(error), 2, &[1, 0x60]).is_err());
            assert!(completion_payload(Err(error), 0, &[]).is_err());
        }
    }
}
