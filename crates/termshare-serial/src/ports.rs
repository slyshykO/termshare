//! Discovery and USB matching adapted from Dave Hylands' serial-monitor (see LICENSE).
use anyhow::{Context, Result, ensure};
use clap::Args;
use glob::Pattern;
use tokio_serial::{SerialPortInfo, SerialPortType};

#[derive(Args, Default)]
pub struct Selection {
    /// Exact port name or device path, or a quoted * or ? pattern.
    #[arg(short, long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
    port: Option<String>,

    /// USB vendor ID (hex).
    #[arg(long, value_parser = hex_pattern)]
    vid: Option<Pattern>,

    /// USB product ID (hex).
    #[arg(long, value_parser = hex_pattern)]
    pid: Option<Pattern>,

    /// USB manufacturer.
    #[arg(short, long, value_parser = usb_pattern)]
    manufacturer: Option<Pattern>,

    /// USB product name.
    #[arg(long, value_parser = usb_pattern)]
    product: Option<Pattern>,

    /// USB serial number.
    #[arg(short, long, value_parser = usb_pattern)]
    serial: Option<Pattern>,

    /// Select a zero-based index after filtering and sorting by port name.
    #[arg(long)]
    index: Option<usize>,
}

fn usb_pattern(value: &str) -> Result<Pattern> {
    ensure!(!value.is_empty(), "empty USB filter");
    if value.contains(['*', '?']) {
        Ok(Pattern::new(value)?)
    } else {
        Ok(Pattern::new(&format!("*{}*", Pattern::escape(value)))?)
    }
}

fn hex_pattern(value: &str) -> Result<Pattern> {
    usb_pattern(&value.to_ascii_lowercase())
}

fn matches(filter: &Option<Pattern>, value: Option<&str>) -> bool {
    filter
        .as_ref()
        .is_none_or(|pattern| value.is_some_and(|s| pattern.matches(s)))
}

impl Selection {
    fn usb_filter(&self) -> bool {
        self.vid.is_some()
            || self.pid.is_some()
            || self.manufacturer.is_some()
            || self.product.is_some()
            || self.serial.is_some()
    }

    fn matches_usb(&self, port: &SerialPortInfo) -> bool {
        let SerialPortType::UsbPort(usb) = &port.port_type else {
            return !self.usb_filter();
        };
        matches(&self.vid, Some(&format!("{:04x}", usb.vid)))
            && matches(&self.pid, Some(&format!("{:04x}", usb.pid)))
            && matches(&self.manufacturer, usb.manufacturer.as_deref())
            && matches(&self.product, usb.product.as_deref())
            && matches(&self.serial, usb.serial_number.as_deref())
    }

    fn filter(&self, mut ports: Vec<SerialPortInfo>) -> Result<Vec<SerialPortInfo>> {
        // macOS reports both dial-in and callout devices for one adapter.
        #[cfg(target_os = "macos")]
        for port in &mut ports {
            port.port_name = port.port_name.replacen("/dev/tty.", "/dev/cu.", 1);
        }
        let pattern = self
            .port
            .as_deref()
            .filter(|p| p.contains(['*', '?']))
            .map(Pattern::new)
            .transpose()?;
        ports.retain(|port| {
            let name = &port.port_name;
            let selected = match &pattern {
                Some(pattern) => pattern.matches(name),
                None => self.port.as_ref().is_none_or(|p| p == name),
            };
            selected && self.matches_usb(port)
        });
        ports.sort_by(|a, b| a.port_name.cmp(&b.port_name));
        ports.dedup_by(|a, b| a.port_name == b.port_name);
        if let Some(index) = self.index {
            ensure!(
                index < ports.len(),
                "no port at index {index} ({} matches)",
                ports.len()
            );
            return Ok(vec![ports.remove(index)]);
        }
        Ok(ports)
    }

    pub fn list(&self) -> Result<Vec<SerialPortInfo>> {
        self.filter(tokio_serial::available_ports().context("listing serial ports")?)
    }

    pub fn select(&self, find: bool) -> Result<String> {
        // An explicit path can be a stable symlink or a PTY absent from enumeration.
        // Never bypass identity checks or claim an unverified path exists for --find.
        if !find
            && !self.usb_filter()
            && self.index.is_none()
            && let Some(name) = &self.port
            && !name.contains(['*', '?'])
        {
            return Ok(name.clone());
        }
        ensure!(
            find || self.port.is_some() || self.usb_filter() || self.index.is_some(),
            "specify --port or a USB filter (use --list to see ports)"
        );
        unique(self.list()?)
    }
}

fn unique(mut ports: Vec<SerialPortInfo>) -> Result<String> {
    ensure!(
        ports.len() <= 1,
        "{} matching serial ports, narrow the filters or use --list and --index",
        ports.len()
    );
    Ok(ports.pop().context("no matching serial port")?.port_name)
}

pub fn describe(port: SerialPortInfo) -> String {
    use std::fmt::Write;
    let mut line = port.port_name;
    if let SerialPortType::UsbPort(usb) = port.port_type {
        write!(line, "  {:04x}:{:04x}", usb.vid, usb.pid).unwrap();
        for (key, value) in [
            ("manufacturer", usb.manufacturer),
            ("product", usb.product),
            ("serial", usb.serial_number),
        ] {
            if let Some(value) = value {
                write!(line, "  {key}={value:?}").unwrap();
            }
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Options;
    use clap::Parser;
    use tokio_serial::UsbPortInfo;

    fn ports() -> Vec<SerialPortInfo> {
        let usb = SerialPortType::UsbPort(UsbPortInfo {
            interface: None,
            vid: 0x2e8a,
            pid: 0x000a,
            manufacturer: None,
            serial_number: Some("board-42".into()),
            product: Some("USB Serial".into()),
        });
        vec![
            SerialPortInfo {
                port_name: "COM30".into(),
                port_type: usb.clone(),
            },
            SerialPortInfo {
                port_name: "COM3".into(),
                port_type: usb,
            },
            SerialPortInfo {
                port_name: "COM1".into(),
                port_type: SerialPortType::Unknown,
            },
        ]
    }

    #[test]
    fn usb_filters_combine_and_require_present_fields() {
        let mut selection = Options::parse_from([
            "monitor",
            "--vid",
            "2E8A",
            "--pid",
            "000a",
            "--product",
            "Ser",
            "--serial",
            "board-4?",
            "--port",
            "COM*",
        ])
        .selection;
        let found = selection.filter(ports()).unwrap();
        assert_eq!(found.len(), 2);
        assert!(unique(found).is_err());
        selection.index = Some(0);
        assert_eq!(unique(selection.filter(ports()).unwrap()).unwrap(), "COM3");
        selection.index = Some(2);
        assert!(selection.filter(ports()).is_err());
        selection.index = None;
        selection.manufacturer = Some(usb_pattern("*").unwrap());
        assert!(selection.filter(ports()).unwrap().is_empty());
    }

    #[test]
    fn literal_ports_are_exact_and_direct_paths_need_no_enumeration() {
        let mut selection = Options::parse_from(["monitor", "-p", "COM3"]).selection;
        assert_eq!(unique(selection.filter(ports()).unwrap()).unwrap(), "COM3");
        selection.port = Some("/dev/serial/by-id/board".into());
        assert_eq!(selection.select(false).unwrap(), "/dev/serial/by-id/board");
        assert!(unique(selection.filter(ports()).unwrap()).is_err());
        assert!(Selection::default().select(false).is_err());
    }
}
