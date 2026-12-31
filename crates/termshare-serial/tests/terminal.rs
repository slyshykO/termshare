//! Two private PTYs stand in for the terminal and the device. No hardware discovery.
#![cfg(target_os = "linux")]

mod common;
use common::{expect, pair};
use rustix::termios::tcgetattr;
use std::{
    fs::File,
    io::Write,
    process::Command,
    time::{Duration, Instant},
};

#[test]
fn raw_terminal_round_trip_exit_reopen_and_unplug() {
    let (mut device, port) = pair();
    let (mut terminal, path) = pair();
    let slave = File::options().read(true).write(true).open(path).unwrap();
    let original = tcgetattr(&slave).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_termshare-serial"));
    command
        .args(["--port", &port, "--enter", "crlf"])
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave.try_clone().unwrap());

    let mut keys = terminal.try_clone().unwrap();
    let mut run = |device: &mut File| {
        let child = command.spawn().unwrap();
        let banner = format!("Connected to {port} at 115200 baud. Press Ctrl+X to exit.\r\n");
        expect(&mut terminal, banner.as_bytes());
        device.write_all(b"boot\xff\r\n> ").unwrap();
        expect(&mut terminal, b"boot\xff\r\n> ");
        terminal.write_all(b" \x03\x04\x1b[A\r").unwrap();
        expect(device, b" \x03\x04\x1b[A\r\n");
        child
    };
    let finish = |mut child: std::process::Child, success| {
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert_eq!(status.success(), success);
                assert_eq!(tcgetattr(&slave).unwrap().local_modes, original.local_modes);
                return;
            }
            if start.elapsed() > Duration::from_secs(5) {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("monitor failed to exit");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let child = run(&mut device);
    keys.write_all(b"\x18").unwrap();
    finish(child, true);
    let child = run(&mut device);
    drop(device);
    finish(child, false);
}
