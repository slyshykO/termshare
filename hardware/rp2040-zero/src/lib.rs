//! Host-testable, bounded serial protocol. Commands never touch board state
//! other than a volatile count of complete pings.
#![no_std]

use core::fmt::Write;
use heapless::{String, Vec};

pub type Reply = String<96>;

#[derive(Default)]
pub struct Protocol {
    line: Vec<u8, 64>,
    invalid: bool,
    key: bool,
    after_cr: bool,
    count: u32,
}

impl Protocol {
    pub fn disconnect(&mut self) {
        self.line.clear();
        self.invalid = false;
        self.key = false;
        self.after_cr = false;
    }

    /// The caller drains and clears each reply before the next byte.
    pub fn feed(&mut self, byte: u8, reply: &mut Reply) {
        if core::mem::take(&mut self.after_cr) && byte == b'\n' {
            return;
        }
        if core::mem::take(&mut self.key) {
            write!(reply, "byte={byte:02x}\r\n").unwrap();
            return;
        }
        if !matches!(byte, b'\r' | b'\n') {
            if !(32..=126).contains(&byte) || self.line.push(byte).is_err() {
                self.invalid = true;
            }
            return;
        }
        self.after_cr = byte == b'\r';
        if self.invalid {
            reply.push_str("error\r\n").unwrap();
        } else {
            // The input filter above accepts only printable ASCII.
            let line = core::str::from_utf8(&self.line).unwrap();
            match line {
                "" => (),
                "count" => write!(reply, "count={}\r\n", self.count).unwrap(),
                "key" => {
                    self.key = true;
                    reply.push_str("key> ").unwrap();
                }
                line if line == "ping" || line.starts_with("ping ") => {
                    self.count = self.count.saturating_add(1);
                    write!(reply, "pong{} count={}\r\n", &line[4..], self.count).unwrap();
                }
                _ => reply.push_str("error\r\n").unwrap(),
            }
        }
        self.line.clear();
        self.invalid = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(p: &mut Protocol, bytes: &[u8]) -> Reply {
        let mut output = Reply::new();
        for &byte in bytes {
            let mut reply = Reply::new();
            p.feed(byte, &mut reply);
            output.push_str(&reply).unwrap();
        }
        output
    }

    #[test]
    fn only_a_complete_line_increments_the_counter() {
        let mut p = Protocol::default();
        assert_eq!(send(&mut p, b"pi"), "");
        assert_eq!(send(&mut p, b"ng board-7"), "");
        assert_eq!(
            send(&mut p, b"\r\ncount\n"),
            "pong board-7 count=1\r\ncount=1\r\n"
        );
        assert_eq!(
            send(&mut p, b"ping\nping\r"),
            "pong count=2\r\npong count=3\r\n"
        );
    }

    #[test]
    fn space_and_ctrl_c_need_no_ending() {
        let mut p = Protocol::default();
        assert_eq!(send(&mut p, b"key\r\n "), "key> byte=20\r\n");
        assert_eq!(send(&mut p, b"key\r\x03"), "key> byte=03\r\n");
    }

    #[test]
    fn malformed_lines_cannot_invoke_a_suffix_command() {
        let mut p = Protocol::default();
        send(&mut p, &[b'x'; 65]);
        assert_eq!(
            send(&mut p, b"ping\rping\0\ncount\r"),
            "error\r\nerror\r\ncount=0\r\n"
        );
        send(&mut p, b"pin");
        p.disconnect();
        assert_eq!(send(&mut p, b"g\ncount\r"), "error\r\ncount=0\r\n");
    }
}
