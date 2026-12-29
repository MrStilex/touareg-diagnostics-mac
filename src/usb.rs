use std::{fmt, str::FromStr};

use anyhow::{Context, Result, bail};
use nusb::MaybeFuture;

const SUPPORTED_DEVICES: &[(UsbId, &str)] = &[(UsbId::new(0x0403, 0xfa24), "Ross-Tech HEX-USB")];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsbId {
    vendor_id: u16,
    product_id: u16,
}

impl UsbId {
    pub const fn new(vendor_id: u16, product_id: u16) -> Self {
        Self {
            vendor_id,
            product_id,
        }
    }
}

impl fmt::Display for UsbId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:04x}:{:04x}", self.vendor_id, self.product_id)
    }
}

impl FromStr for UsbId {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (vendor, product) = value
            .split_once(':')
            .ok_or_else(|| "expected VID:PID, for example 0403:fa24".to_owned())?;

        if vendor.is_empty() || product.is_empty() || product.contains(':') {
            return Err("expected exactly one VID:PID pair".to_owned());
        }

        let vendor_id = parse_hex_id(vendor, "VID")?;
        let product_id = parse_hex_id(product, "PID")?;
        Ok(Self::new(vendor_id, product_id))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsbSelector {
    id: UsbId,
    location: Option<(String, u8)>,
}

impl UsbSelector {
    fn matches(&self, device: &UsbDevice) -> bool {
        self.id == device.id
            && self
                .location
                .as_ref()
                .is_none_or(|(bus, address)| bus == &device.bus && *address == device.address)
    }
}

impl fmt::Display for UsbSelector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.id)?;
        if let Some((bus, address)) = &self.location {
            write!(formatter, "@{bus}:{address}")?;
        }
        Ok(())
    }
}

impl FromStr for UsbSelector {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (id, location) = value
            .split_once('@')
            .map_or((value, None), |(id, location)| (id, Some(location)));
        let id = id.parse()?;
        let location = location.map(parse_location).transpose()?;

        Ok(Self { id, location })
    }
}

fn parse_location(value: &str) -> Result<(String, u8), String> {
    let (bus, address) = value
        .split_once(':')
        .ok_or_else(|| "expected BUS:ADDRESS after @, for example @002:7".to_owned())?;
    if bus.is_empty() || address.is_empty() || address.contains(':') {
        return Err("expected exactly one BUS:ADDRESS pair after @".to_owned());
    }
    let address = address
        .parse()
        .map_err(|_| "ADDRESS must be a decimal number from 0 to 255".to_owned())?;

    Ok((bus.to_owned(), address))
}

fn parse_hex_id(value: &str, label: &str) -> Result<u16, String> {
    let value = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);

    if value.is_empty() || value.len() > 4 {
        return Err(format!("{label} must contain 1 to 4 hexadecimal digits"));
    }

    u16::from_str_radix(value, 16).map_err(|_| format!("invalid hexadecimal {label}"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsbDevice {
    id: UsbId,
    bus: String,
    address: u8,
    manufacturer: Option<String>,
    product: Option<String>,
    serial_number: Option<String>,
}

impl UsbDevice {
    /// Re-enumerate immediately before opening, matching location and metadata.
    /// Bus/address is only valid for the current connection.
    pub fn open(&self) -> Result<nusb::Device> {
        let info = nusb::list_devices()
            .wait()
            .context("failed to re-enumerate USB devices before opening")?
            .find(|info| Self::from_info(info) == *self)
            .with_context(|| {
                format!("selected USB device {self} disappeared or changed; run selection again")
            })?;

        info.open().wait().map_err(|error| {
            let context = if error.kind() == nusb::ErrorKind::PermissionDenied {
                let hint = if cfg!(target_os = "macos") {
                    "unlock the Mac and allow the USB accessory if macOS asks"
                } else {
                    "check USB access permissions and udev rules"
                };
                format!("permission denied opening USB device {self}; {hint}")
            } else {
                format!("failed to open USB device {self}")
            };
            anyhow::Error::new(error).context(context)
        })
    }

    fn from_info(device: &nusb::DeviceInfo) -> Self {
        Self {
            id: UsbId::new(device.vendor_id(), device.product_id()),
            bus: device.bus_id().to_owned(),
            address: device.device_address(),
            manufacturer: device.manufacturer_string().map(str::to_owned),
            product: device.product_string().map(str::to_owned),
            serial_number: device.serial_number().map(str::to_owned),
        }
    }

    fn is_supported(&self) -> bool {
        SUPPORTED_DEVICES.iter().any(|(id, _)| *id == self.id)
    }

    fn description(&self) -> String {
        let name = self
            .product
            .as_deref()
            .or_else(|| supported_name(self.id))
            .unwrap_or("Unknown USB device");
        let maker = self.manufacturer.as_deref().unwrap_or("Unknown vendor");
        let serial = self
            .serial_number
            .as_deref()
            .map_or(String::new(), |value| format!(", serial {value}"));

        let display_name = if name.starts_with(maker) {
            name.to_owned()
        } else {
            format!("{maker} {name}")
        };

        format!("{display_name}{serial}")
    }
}

impl fmt::Display for UsbDevice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} on bus {}, address {} ({})",
            self.id,
            self.bus,
            self.address,
            self.description()
        )
    }
}

fn supported_name(id: UsbId) -> Option<&'static str> {
    SUPPORTED_DEVICES
        .iter()
        .find_map(|(candidate, name)| (*candidate == id).then_some(*name))
}

pub fn list_devices() -> Result<Vec<UsbDevice>> {
    let devices = nusb::list_devices()
        .wait()
        .context("failed to enumerate USB devices")?
        .map(|device| UsbDevice::from_info(&device))
        .collect();

    Ok(devices)
}

pub fn print_devices(devices: &[UsbDevice]) {
    if devices.is_empty() {
        println!("No USB devices found.");
        return;
    }

    for device in devices {
        let marker = if device.is_supported() {
            "supported"
        } else {
            "         "
        };
        println!("[{marker}] {device}");
    }
}

pub fn select_device(devices: &[UsbDevice], requested: Option<UsbSelector>) -> Result<&UsbDevice> {
    let matches = devices
        .iter()
        .filter(|device| {
            requested.as_ref().map_or_else(
                || device.is_supported(),
                |selector| selector.matches(device),
            )
        })
        .collect::<Vec<_>>();

    match matches.as_slice() {
        [] => match requested {
            Some(selector) => bail!(
                "USB device {selector} was not found; run with --list-devices to see connected devices"
            ),
            None => bail!(
                "no supported USB adapter found; connect one or select it with --device VID:PID"
            ),
        },
        [device] => Ok(device),
        _ => match requested {
            Some(selector) => {
                bail!(
                    "more than one USB device matches {selector}; use --device VID:PID@BUS:ADDRESS"
                )
            }
            None => {
                bail!("more than one supported USB adapter found; use --device VID:PID@BUS:ADDRESS")
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: UsbId) -> UsbDevice {
        UsbDevice {
            id,
            bus: "2".to_owned(),
            address: 7,
            manufacturer: None,
            product: None,
            serial_number: None,
        }
    }

    #[test]
    fn parses_usb_id() {
        assert_eq!("0403:fa24".parse(), Ok(UsbId::new(0x0403, 0xfa24)));
        assert_eq!("0x403:0xFA24".parse(), Ok(UsbId::new(0x0403, 0xfa24)));
    }

    #[test]
    fn parses_usb_selector_with_location() {
        assert_eq!(
            "0403:fa24@002:7".parse(),
            Ok(UsbSelector {
                id: UsbId::new(0x0403, 0xfa24),
                location: Some(("002".to_owned(), 7)),
            })
        );
    }

    #[test]
    fn rejects_invalid_usb_id() {
        assert!("0403".parse::<UsbId>().is_err());
        assert!("0403:fa24:1".parse::<UsbId>().is_err());
        assert!("zzzz:fa24".parse::<UsbId>().is_err());
    }

    #[test]
    fn automatically_selects_supported_device() {
        let devices = [
            device(UsbId::new(0x1234, 0x5678)),
            device(UsbId::new(0x0403, 0xfa24)),
        ];

        let selected = select_device(&devices, None).unwrap();
        assert_eq!(selected.id, UsbId::new(0x0403, 0xfa24));
    }

    #[test]
    fn explicitly_selects_unknown_device_type() {
        let requested = UsbId::new(0x1234, 0x5678);
        let devices = [device(requested)];

        let selected = select_device(
            &devices,
            Some(UsbSelector {
                id: requested,
                location: None,
            }),
        )
        .unwrap();
        assert_eq!(selected.id, requested);
    }

    #[test]
    fn location_disambiguates_identical_devices() {
        let id = UsbId::new(0x0403, 0xfa24);
        let mut second = device(id);
        second.address = 8;
        let devices = [device(id), second];

        let selected = select_device(
            &devices,
            Some(UsbSelector {
                id,
                location: Some(("2".to_owned(), 8)),
            }),
        );

        assert_eq!(selected.unwrap().address, 8);
    }
}
