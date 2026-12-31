//! All discovery, open and identity checks run on a blocking worker.
//! The daemon supplies one literal endpoint, never a search expression.
use std::io;
use termshare_serial_protocol::{Code, Identity, Usb};
use tokio_serial::{ErrorKind, SerialPortBuilder, SerialPortType, SerialStream};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Pin {
    pub identity: Identity,
    #[cfg(unix)]
    node: (u64, u64, u64),
}

pub(super) fn valid_target(name: &str) -> bool {
    if name.is_empty() || name.contains(['*', '?']) || name.chars().any(char::is_control) {
        return false;
    }
    #[cfg(unix)]
    {
        std::path::Path::new(name).is_absolute()
    }
    #[cfg(windows)]
    {
        name.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("COM"))
            && name[3..].parse::<u32>().is_ok_and(|n| n != 0)
            && name[3..].bytes().all(|b| b.is_ascii_digit())
    }
}

fn file_error(error: io::ErrorKind) -> Code {
    match error {
        io::ErrorKind::NotFound => Code::DeviceMissing,
        io::ErrorKind::PermissionDenied => Code::PermissionDenied,
        io::ErrorKind::WouldBlock | io::ErrorKind::ResourceBusy => Code::PortBusy,
        _ => Code::OpenFailed,
    }
}

fn identify(target: &str) -> Result<Pin, Code> {
    #[cfg(unix)]
    let (endpoint, node) = {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let path = std::fs::canonicalize(target).map_err(|e| file_error(e.kind()))?;
        let meta = path.metadata().map_err(|e| file_error(e.kind()))?;
        if !meta.file_type().is_char_device() {
            return Err(Code::InvalidTarget);
        }
        (
            path.into_os_string()
                .into_string()
                .map_err(|_| Code::InvalidTarget)?,
            (meta.dev(), meta.ino(), meta.rdev()),
        )
    };
    #[cfg(windows)]
    let endpoint = target.to_ascii_uppercase();
    let usb = if endpoint.starts_with("/dev/pts/") {
        None
    } else {
        tokio_serial::available_ports()
            .map_err(|_| Code::OpenFailed)?
            .into_iter()
            .find_map(|port| {
                if port.port_name != endpoint {
                    return None;
                }
                match port.port_type {
                    SerialPortType::UsbPort(info) => Some(Usb {
                        vid: info.vid,
                        pid: info.pid,
                        serial: info.serial_number,
                        interface: info.interface,
                    }),
                    _ => None,
                }
            })
    };
    Ok(Pin {
        identity: Identity { endpoint, usb },
        #[cfg(unix)]
        node,
    })
}

pub(super) fn open(
    target: &str,
    line: SerialPortBuilder,
    pinned: &mut Option<Pin>,
    require_serial: bool,
) -> Result<SerialStream, Code> {
    let pin = identify(target)?;
    // Remember even a busy adapter. A later retry must not follow a
    // replacement symlink or silently choose a different USB endpoint.
    let original = pinned.get_or_insert_with(|| pin.clone());
    if *original != pin
        || (require_serial
            && pin
                .identity
                .usb
                .as_ref()
                .and_then(|u| u.serial.as_deref())
                .is_none_or(str::is_empty))
    {
        return Err(Code::IdentityMismatch);
    }
    // Use the resolved path so a symlink cannot redirect this open.
    // Keep the driver's exclusive default. Never explicitly toggle DTR or RTS.
    let port =
        SerialStream::open(&line.path(&pin.identity.endpoint)).map_err(|err| match err.kind() {
            ErrorKind::Io(kind) => file_error(kind),
            #[cfg(unix)]
            ErrorKind::NoDevice => Code::PortBusy,
            ErrorKind::InvalidInput => Code::InvalidSettings,
            _ => Code::OpenFailed,
        })?;
    if identify(target)? != pin {
        return Err(Code::IdentityMismatch);
    }
    Ok(port)
}
