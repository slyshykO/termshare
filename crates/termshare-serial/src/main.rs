//! A standalone PTY child based on https://github.com/dhylands/serial-monitor.
#[cfg(test)]
mod fake;
mod monitor;
mod ports;

use anyhow::{Context, Result};
use clap::{
    Parser, ValueEnum,
    builder::{PossibleValuesParser, TypedValueParser},
};
use tokio_serial::{DataBits, FlowControl, Parity, SerialStream, StopBits};

#[derive(Parser)]
#[command(
    version,
    about,
    arg_required_else_help = true,
    after_help = "USB filters match substrings or quoted wildcard patterns (* and ?).\nPress Ctrl+X to close the port. Ctrl+C and Ctrl+D go to the device."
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
    #[arg(long, default_value = "8", value_parser = clap::value_parser!(u8).range(5..=8)
        .map(|n| DataBits::try_from(n).unwrap()))]
    databits: DataBits,

    /// Stop bits per character (1 or 2).
    #[arg(long, default_value = "1", value_parser = clap::value_parser!(u8).range(1..=2)
        .map(|n| StopBits::try_from(n).unwrap()))]
    stopbits: StopBits,

    /// Parity checking.
    #[arg(long, default_value = "none", value_parser = PossibleValuesParser::new(["none", "odd", "even"])
        .map(|s| match s.as_str() { "odd" => Parity::Odd, "even" => Parity::Even, _ => Parity::None }))]
    parity: Parity,

    /// Flow control (software uses XON/XOFF, hardware uses RTS/CTS).
    #[arg(long, default_value = "none", value_parser = PossibleValuesParser::new(["none", "software", "hardware"])
        .map(|s| s.parse::<FlowControl>().unwrap()))]
    flow: FlowControl,

    /// Bytes to send for Enter (CR).
    #[arg(long, value_enum, default_value = "cr")]
    enter: Ending,

    /// Echo transmitted bytes locally.
    #[arg(short, long)]
    echo: bool,

    /// Exit with Ctrl+Y instead of Ctrl+X.
    #[arg(short = 'y')]
    ctrl_y_exit: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum Ending {
    Cr,
    Lf,
    Crlf,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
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

    let builder = tokio_serial::new(&name, options.baud)
        .data_bits(options.databits)
        .stop_bits(options.stopbits)
        .parity(options.parity)
        .flow_control(options.flow);
    let port = SerialStream::open(&builder).with_context(|| format!("opening {name}"))?;
    monitor::run(port, &name, &options).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_settings_and_conflicting_modes() {
        let opts = Options::try_parse_from(["monitor", "-p", "COM1"]).unwrap();
        assert_eq!(opts.baud, 115200);
        assert_eq!(opts.databits, DataBits::Eight);
        assert_eq!(opts.parity, Parity::None);
        assert_eq!(opts.stopbits, StopBits::One);
        assert_eq!(opts.flow, FlowControl::None);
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
