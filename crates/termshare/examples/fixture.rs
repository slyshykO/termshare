//! Native PTY check. Run with --child for the interactive side alone.

use std::io::{self, Read, Write};

use crossterm::terminal;

mod probe;

const BURST_LINES: usize = 2048;

fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--child") {
        interactive()?;
        Ok(())
    } else {
        probe::run()
    }
}

struct RawMode;

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

fn interactive() -> io::Result<()> {
    terminal::enable_raw_mode()?;
    let _guard = RawMode;
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    // Number bytes in the child. ConPTY can redraw old reports on resize.
    for sequence in 1_u64.. {
        let (cols, rows) = terminal::size()?;
        write!(out, "size={cols}x{rows}\r\nready> ")?;
        out.flush()?;

        let mut byte = [0];
        input.read_exact(&mut byte)?;
        write!(out, "\r\ninput[{sequence}]={:02x}\r\n", byte[0])?;
        if byte[0] == b'q' {
            break;
        }
    }

    for i in 0..BURST_LINES {
        write!(
            out,
            "line-{i:04} abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\r\n"
        )?;
    }
    write!(out, "done-{BURST_LINES}\r\n")?;
    out.flush()
}
