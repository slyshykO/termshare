//! Private v1 pipe protocol. The kind byte selects the direction. A strict
//! tagged JSON header describes the operation. Only Write and Rx carry data.
mod codec;
pub use codec::{Frame, MAX_BODY, MAX_DATA, MAX_HEADER};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const VERSION: u8 = 1;
pub const LINE_WARNING: &str =
    "Opening or closing a serial port can change DTR/RTS and reset the board.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    #[default]
    Cr,
    Lf,
    Crlf,
}

impl Ending {
    /// Expected device byte count. Only the helper transforms the payload.
    pub fn device_len(self, bytes: &[u8]) -> usize {
        if self == Self::Crlf {
            bytes.len() + bytes.iter().filter(|&&b| b == b'\r').count()
        } else {
            bytes.len()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Parity {
    #[default]
    None,
    Odd,
    Even,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flow {
    #[default]
    None,
    Software,
    Hardware,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub baud: u32,
    pub databits: u8,
    pub stopbits: u8,
    pub parity: Parity,
    pub flow: Flow,
    pub enter: Ending,
    pub echo: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            baud: 115200,
            databits: 8,
            stopbits: 1,
            parity: Parity::None,
            flow: Flow::None,
            enter: Ending::Cr,
            echo: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub endpoint: String,
    pub usb: Option<Usb>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usb {
    pub vid: u16,
    pub pid: u16,
    pub serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Closed,
    Opening,
    Open,
    Closing,
    Disconnected,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    VersionMismatch,
    InvalidSettings,
    InvalidTarget,
    DeviceMissing,
    PermissionDenied,
    PortBusy,
    OpenFailed,
    IdentityMismatch,
    PortClosed,
    PortChanged,
    Busy,
    InvalidPart,
    Disconnected,
    OutcomeUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case", deny_unknown_fields)]
pub enum Failed {
    Hello,
    Operation {
        #[serde(with = "decimal")]
        op_id: u64,
    },
    Write {
        #[serde(with = "decimal")]
        write_id: u64,
        part: u32,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Hello {
        version: u8,
        launch_id: Uuid,
        target: String,
        settings: Settings,
    },
    Open {
        #[serde(with = "decimal")]
        op_id: u64,
        #[serde(with = "decimal")]
        epoch: u64,
    },
    Close {
        #[serde(with = "decimal")]
        op_id: u64,
        #[serde(with = "decimal")]
        epoch: u64,
    },
    Status {},
    Write {
        #[serde(with = "decimal")]
        write_id: u64,
        #[serde(with = "decimal")]
        epoch: u64,
        part: u32,
        #[serde(rename = "final")]
        last: bool,
        len: usize,
    },
    Shutdown {},
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Ready {
        version: u8,
        launch_id: Uuid,
        managed_serial: bool,
        warning: String,
    },
    Opened {
        #[serde(with = "decimal")]
        op_id: u64,
        #[serde(with = "decimal")]
        epoch: u64,
        identity: Identity,
    },
    Closed {
        #[serde(with = "decimal")]
        op_id: u64,
        #[serde(with = "decimal")]
        epoch: u64,
    },
    State {
        state: State,
        #[serde(with = "decimal")]
        epoch: u64,
    },
    Written {
        #[serde(with = "decimal")]
        write_id: u64,
        #[serde(with = "decimal")]
        epoch: u64,
        part: u32,
        count: usize,
    },
    Rx {
        #[serde(with = "decimal")]
        epoch: u64,
        len: usize,
    },
    Disconnected {
        #[serde(with = "decimal")]
        epoch: u64,
        reason: Code,
    },
    Error {
        failed: Failed,
        code: Code,
        state: State,
        #[serde(with = "decimal")]
        epoch: u64,
    },
}

// Never round a 64-bit counter through a JSON floating-point number.
pub mod decimal {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(n: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(n)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let value = raw.parse::<u64>().map_err(D::Error::custom)?;
        if value.to_string() != raw {
            return Err(D::Error::custom("noncanonical counter"));
        }
        Ok(value)
    }
}
