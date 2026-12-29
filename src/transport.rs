//! Descriptor inspection only: no interface claims or protocol transfers.

use std::io::{self, Write};

use nusb::{Device, descriptors::ConfigurationDescriptor};

pub fn print_descriptors(device: &Device) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let descriptor = device.device_descriptor();
    writeln!(out, "USB device opened; inspecting cached descriptors.")?;
    writeln!(
        out,
        "Device: USB BCD 0x{:04x}, device BCD 0x{:04x}, class/subclass/protocol {:02x}/{:02x}/{:02x}",
        descriptor.usb_version(),
        descriptor.device_version(),
        descriptor.class(),
        descriptor.subclass(),
        descriptor.protocol(),
    )?;
    writeln!(out, "Speed: {:?}", device.speed())?;
    writeln!(
        out,
        "Declared configurations: {}",
        descriptor.num_configurations()
    )?;
    match device.active_configuration() {
        Ok(configuration) => writeln!(
            out,
            "Active configuration: {}",
            configuration.configuration_value()
        )?,
        Err(error) => writeln!(out, "Active configuration unavailable: {error}")?,
    }
    for configuration in device.configurations() {
        write_configuration(&mut out, &configuration)?;
    }
    Ok(())
}

fn write_configuration(
    out: &mut impl Write,
    config: &ConfigurationDescriptor<'_>,
) -> io::Result<()> {
    writeln!(
        out,
        "Configuration {}: {} interfaces, attributes 0x{:02x}, bMaxPower {} (raw)",
        config.configuration_value(),
        config.num_interfaces(),
        config.attributes(),
        config.max_power()
    )?;
    for interface in config.interface_alt_settings() {
        writeln!(
            out,
            "  Interface {}, alternate setting {}: class/subclass/protocol {:02x}/{:02x}/{:02x}, {} endpoints",
            interface.interface_number(),
            interface.alternate_setting(),
            interface.class(),
            interface.subclass(),
            interface.protocol(),
            interface.num_endpoints()
        )?;
        for endpoint in interface.endpoints() {
            writeln!(
                out,
                "    Endpoint 0x{:02x}: {:?} {:?}, max packet {} bytes, interval {} (raw)",
                endpoint.address(),
                endpoint.direction(),
                endpoint.transfer_type(),
                endpoint.max_packet_size(),
                endpoint.interval()
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_alternate_settings_and_endpoint_directions() {
        let bytes = [
            9, 2, 41, 0, 1, 3, 0, 0x80, 50, 9, 4, 0, 0, 0, 0xff, 0, 0, 0, 9, 4, 0, 1, 2, 0xff, 0,
            0, 0, 7, 5, 0x81, 2, 64, 0, 0, 7, 5, 0x02, 2, 64, 0, 0,
        ];
        let config = ConfigurationDescriptor::new(&bytes).unwrap();
        let mut out = Vec::new();
        write_configuration(&mut out, &config).unwrap();
        let output = String::from_utf8(out).unwrap();
        assert!(output.contains("Configuration 3:"));
        assert!(output.contains("Interface 0, alternate setting 0:"));
        assert!(output.contains("Interface 0, alternate setting 1:"));
        assert!(output.contains("Endpoint 0x81: In Bulk, max packet 64 bytes"));
        assert!(output.contains("Endpoint 0x02: Out Bulk, max packet 64 bytes"));
    }
}
