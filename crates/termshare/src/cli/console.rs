//! The client owns the physical terminal. Never send its status row to the PTY.
use anyhow::{Result, ensure};
use crossterm::{
    cursor::{MoveTo, Show},
    event::{self, DisableBracketedPaste, EnableBracketedPaste, Event},
    execute,
    style::{Attribute, SetAttribute},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    io::{self, IsTerminal, Write},
    thread,
    time::Duration,
};
use tokio::sync::mpsc;

pub fn viewport(cols: u16, rows: u16) -> Result<(u16, u16)> {
    ensure!(cols >= 2 && rows >= 3, "terminal too small for attachment");
    Ok((cols.min(300), (rows - 1).min(120)))
}

pub fn size() -> Result<(u16, u16)> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "attach needs an interactive terminal, use 'attach SESSION' from a terminal or 'run --detached'"
    );
    let (cols, rows) = terminal::size()?;
    viewport(cols, rows)
}

#[cfg(unix)]
pub fn interrupt() -> Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut hup = signal(SignalKind::hangup())?;
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = hup.recv() => (),
            _ = term.recv() => (),
            _ = int.recv() => (),
        }
    })
}

#[cfg(windows)]
pub fn interrupt() -> Result<impl Future<Output = ()>> {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};
    let mut brk = ctrl_break()?;
    let mut close = ctrl_close()?;
    let mut int = ctrl_c()?;
    Ok(async move {
        tokio::select! {
            _ = brk.recv() => (),
            _ = close.recv() => (),
            _ = int.recv() => (),
        }
    })
}

pub struct Console {
    pub events: mpsc::Receiver<(std::time::Instant, io::Result<Event>)>,
    #[cfg(windows)]
    original: windows::Modes,
    raw: bool,
    alternate: bool,
}

impl Console {
    pub fn enter() -> Result<Self> {
        let (tx, events) = mpsc::channel(32);
        let mut console = Self {
            events,
            #[cfg(windows)]
            original: windows::Modes::read()?,
            raw: false,
            alternate: false,
        };
        #[cfg(windows)]
        console.original.prepare()?;
        terminal::enable_raw_mode()?;
        console.raw = true;
        console.alternate = true;
        execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;

        // Crossterm requires poll and read on the same thread. A detached
        // client closes its receiver even when an OS read cannot be woken.
        thread::Builder::new()
            .name("terminal-events".into())
            .spawn(move || {
                while !tx.is_closed() {
                    let event = match event::poll(Duration::from_millis(30)) {
                        Ok(false) => continue,
                        Ok(true) => event::read(),
                        Err(error) => Err(error),
                    };
                    let failed = event.is_err();
                    // Mark acquisition time before a full queue can block the reader.
                    if tx
                        .blocking_send((std::time::Instant::now(), event))
                        .is_err()
                        || failed
                    {
                        return;
                    }
                }
            })?;
        Ok(console)
    }

    // Switch renderers without touching raw mode, paste or the alternate screen.
    pub fn reset_display() -> io::Result<()> {
        execute!(
            io::stdout(),
            SetAttribute(Attribute::Reset),
            Show,
            Clear(ClearType::All),
            MoveTo(0, 0)
        )
    }

    pub fn draw(data: &str, size: (u16, u16), status: &str) -> io::Result<()> {
        let mut out = io::stdout().lock();
        out.write_all(data.as_bytes())?;
        // Save the application's cursor and attributes around the status.
        // Status text is generated locally and is always ASCII.
        let (cols, rows) = size;
        let width = usize::from(cols - 1).min(status.len());
        write!(
            out,
            "\x1b7\x1b[{};1H\x1b[0;7m\x1b[2K{}\x1b[0m\x1b8",
            rows + 1,
            &status[..width]
        )?;
        out.flush()
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.events.close();
        if self.alternate {
            let _ = execute!(
                io::stdout(),
                DisableBracketedPaste,
                SetAttribute(Attribute::Reset),
                Show,
                LeaveAlternateScreen
            );
        }
        if self.raw {
            let _ = terminal::disable_raw_mode();
        }
        #[cfg(windows)]
        self.original.restore();
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        io::{self, stdin, stdout},
        os::windows::io::AsRawHandle,
    };
    use windows_sys::Win32::System::Console::*;

    pub struct Modes {
        input: u32,
        output: u32,
    }

    fn check(ok: i32) -> io::Result<()> {
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    impl Modes {
        pub fn read() -> io::Result<Self> {
            let mut modes = Self {
                input: 0,
                output: 0,
            };
            // SAFETY: standard handles are borrowed, and both buffers are live.
            unsafe {
                check(GetConsoleMode(stdin().as_raw_handle(), &mut modes.input))?;
                check(GetConsoleMode(stdout().as_raw_handle(), &mut modes.output))?;
            }
            Ok(modes)
        }
        pub fn prepare(&self) -> io::Result<()> {
            // SAFETY: standard handles remain open until the CLI exits.
            unsafe {
                check(SetConsoleMode(
                    stdout().as_raw_handle(),
                    self.output | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
                ))?;
                check(SetConsoleMode(
                    stdin().as_raw_handle(),
                    self.input | ENABLE_WINDOW_INPUT,
                ))
            }
        }
        pub fn restore(&self) {
            // SAFETY: restore the flags captured from these same handles.
            unsafe {
                SetConsoleMode(stdin().as_raw_handle(), self.input);
                SetConsoleMode(stdout().as_raw_handle(), self.output);
            }
        }
    }
}
