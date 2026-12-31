//! A standalone PTY child based on https://github.com/dhylands/serial-monitor.
#[cfg(test)]
mod fake;
mod line;
mod managed;
mod monitor;
mod ports;

use anyhow::{Context, Result};
use clap::{
    Parser,
    builder::{PossibleValuesParser, TypedValueParser},
};
use termshare_serial_protocol::{Ending, Flow, Parity, Settings};
use tokio_serial::SerialStream;

#[derive(Parser)]
#[command(
    version,
    about,
    arg_required_else_help = true,
    after_help = "USB filters match substrings or quoted wildcard patterns (* and ?).\nPress Ctrl+X to close the port. Ctrl+C and Ctrl+D go to the device.\nFor managed close and reopen, see termshare serial --help."
)]
struct Options {
    /// List matching ports without opening them.
    #[arg(short, long, conflicts_with = "find")]
    list: bool,

    /// Print the single matching port name and exit.
    #[arg(short, long)]
    find: bool,

    #[command(flatten)]
    selection: ports::Selection,

    /// Serial line speed.
    #[arg(short, long, default_value_t = 115200, value_parser = clap::value_parser!(u32).range(1..))]
    baud: u32,

    /// Data bits per character (5 to 8).
    #[arg(long, default_value = "8", value_parser = clap::value_parser!(u8).range(5..=8))]
    databits: u8,

    /// Stop bits per character (1 or 2).
    #[arg(long, default_value = "1", value_parser = clap::value_parser!(u8).range(1..=2))]
    stopbits: u8,

    /// Parity checking.
    #[arg(long, default_value = "none", value_parser = PossibleValuesParser::new(["none", "odd", "even"])
        .map(|s| match s.as_str() { "odd" => Parity::Odd, "even" => Parity::Even, _ => Parity::None }))]
    parity: Parity,

    /// Flow control (software uses XON/XOFF, hardware uses RTS/CTS).
    #[arg(long, default_value = "none", value_parser = PossibleValuesParser::new(["none", "software", "hardware"])
        .map(|s| match s.as_str() { "hardware" => Flow::Hardware, "software" => Flow::Software, _ => Flow::None }))]
    flow: Flow,

    /// Bytes to send for Enter (CR).
    #[arg(long, default_value = "cr", value_parser = PossibleValuesParser::new(["cr", "lf", "crlf"])
        .map(|s| match s.as_str() { "lf" => Ending::Lf, "crlf" => Ending::Crlf, _ => Ending::Cr }))]
    enter: Ending,

    /// Echo transmitted bytes locally.
    #[arg(short, long)]
    echo: bool,

    /// Exit with Ctrl+Y instead of Ctrl+X.
    #[arg(short = 'y')]
    ctrl_y_exit: bool,
}

impl Options {
    fn settings(&self) -> Settings {
        Settings {
            baud: self.baud,
            databits: self.databits,
            stopbits: self.stopbits,
            parity: self.parity,
            flow: self.flow,
            enter: self.enter,
            echo: self.echo,
        }
    }
}

fn main() -> Result<()> {
    if std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsStr::new("--managed")])
    {
        return managed::run();
    }
    standalone()
}

#[tokio::main(flavor = "current_thread")]
async fn standalone() -> Result<()> {
    let options = Options::parse();
    if options.list {
        for port in options.selection.list()? {
            println!("{}", ports::describe(port));
        }
        return Ok(());
    }
    let name = options.selection.select(options.find)?;
    if options.find {
        println!("{name}");
        return Ok(());
    }

    let builder = line::builder(&name, options.settings())?;
    let port = SerialStream::open(&builder).with_context(|| format!("opening {name}"))?;
    monitor::run(port, &name, &options).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_settings_and_conflicting_modes() {
        let opts = Options::try_parse_from(["monitor", "-p", "COM1"]).unwrap();
        assert_eq!(opts.settings(), Settings::default());
        for args in [
            ["--list", "--find"],
            ["--baud", "0"],
            ["--databits", "4"],
            ["--stopbits", "3"],
            ["--flow", "unknown"],
            ["--parity", "mark"],
            ["--enter", "invalid"],
        ] {
            assert!(Options::try_parse_from(["monitor", args[0], args[1]]).is_err());
        }
    }
}
