use crate::{Ending, Options};
use anyhow::{Context, Result, bail};
use crossterm::terminal;
use std::io::{self, IsTerminal, Read, Write};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use tokio_serial::SerialStream;

struct RawMode;

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

// A blocked console read must not keep the runtime alive after an unplug.
// This thread owns only stdin. The main task owns and drops the serial handle.
fn keyboard(exit: u8, ending: Ending) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (send, receive) = mpsc::channel(1);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        let mut buf = [0; 1024];
        loop {
            match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let (bytes, quit) = encode(&buf[..n], exit, ending);
                    if send.blocking_send(Ok(bytes)).is_err() || quit {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = send.blocking_send(Err(e));
                    break;
                }
            }
        }
    });
    receive
}

fn encode(input: &[u8], exit: u8, ending: Ending) -> (Vec<u8>, bool) {
    let mut bytes = Vec::with_capacity(input.len());
    for &byte in input {
        if byte == exit {
            return (bytes, true);
        }
        match (byte, ending) {
            (b'\r', Ending::Crlf) => bytes.extend_from_slice(b"\r\n"),
            (b'\r', Ending::Lf) => bytes.push(b'\n'),
            _ => bytes.push(byte),
        }
    }
    (bytes, false)
}

pub async fn run(port: SerialStream, name: &str, options: &Options) -> Result<()> {
    let exit = if options.ctrl_y_exit { b'Y' } else { b'X' };
    let _raw = if io::stdin().is_terminal() {
        terminal::enable_raw_mode()?;
        Some(RawMode)
    } else {
        None
    };
    eprint!(
        "Connected to {name} at {} baud. Press Ctrl+{} to exit.\r\n",
        options.baud,
        char::from(exit)
    );

    let (mut reader, mut writer) = tokio::io::split(port);
    let receive = async {
        let mut buf = [0; 4096];
        loop {
            let n = reader.read(&mut buf).await.context("reading serial port")?;
            if n == 0 {
                bail!("serial port disconnected");
            }
            display(&buf[..n])?;
        }
    };
    let transmit = async {
        let mut keys = keyboard(exit & 0x1f, options.enter);
        while let Some(input) = keys.recv().await {
            let bytes = input?;
            writer
                .write_all(&bytes)
                .await
                .context("writing serial port")?;
            if options.echo {
                display(&bytes)?;
            }
        }
        Ok(())
    };
    tokio::select! {
        result = receive => result,
        result = transmit => result,
    }
}

fn display(bytes: &[u8]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(bytes)?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_translate_cr_and_stop_at_the_selected_exit_byte() {
        let input = b"\r\n\x18\x19extra";
        assert_eq!(encode(input, 0x18, Ending::Cr), (b"\r\n".to_vec(), true));
        assert_eq!(
            encode(input, 0x19, Ending::Lf),
            (b"\n\n\x18".to_vec(), true)
        );
        assert_eq!(encode(b"\r", 0x18, Ending::Crlf), (b"\r\n".to_vec(), false));
    }
}
