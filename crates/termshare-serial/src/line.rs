//! Device configuration and CR translation shared by both modes.
use anyhow::{Context, Result};
use termshare_serial_protocol::{Ending, Flow, Parity, Settings};
use tokio_serial::{DataBits, FlowControl, StopBits};

pub fn builder(name: &str, line: Settings) -> Result<tokio_serial::SerialPortBuilder> {
    anyhow::ensure!(line.baud > 0, "invalid baud rate");
    Ok(tokio_serial::new(name, line.baud)
        .data_bits(
            DataBits::try_from(line.databits)
                .ok()
                .context("invalid data bits")?,
        )
        .stop_bits(
            StopBits::try_from(line.stopbits)
                .ok()
                .context("invalid stop bits")?,
        )
        .parity(match line.parity {
            Parity::None => tokio_serial::Parity::None,
            Parity::Odd => tokio_serial::Parity::Odd,
            Parity::Even => tokio_serial::Parity::Even,
        })
        .flow_control(match line.flow {
            Flow::None => FlowControl::None,
            Flow::Software => FlowControl::Software,
            Flow::Hardware => FlowControl::Hardware,
        }))
}

pub fn translate(input: &[u8], ending: Ending) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(ending.device_len(input));
    for &byte in input {
        match (byte, ending) {
            (b'\r', Ending::Crlf) => bytes.extend_from_slice(b"\r\n"),
            (b'\r', Ending::Lf) => bytes.push(b'\n'),
            _ => bytes.push(byte),
        }
    }
    bytes
}
