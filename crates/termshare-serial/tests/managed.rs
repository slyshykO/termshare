//! Exercise the real helper over inherited pipes. No hardware is required.
use std::{process::Stdio, time::Duration};
use termshare_serial_protocol::*;
use tokio::{
    io::AsyncWriteExt,
    process::{Child, Command},
    time::timeout,
};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(6);
const EXE: &str = env!("CARGO_BIN_EXE_termshare-serial");

struct Helper(Child);

impl Helper {
    fn new() -> Self {
        Self(
            Command::new(EXE)
                .arg("--managed")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
        )
    }

    async fn send(&mut self, frame: impl Into<Frame<Request>>) {
        timeout(WAIT, frame.into().send(self.0.stdin.as_mut().unwrap()))
            .await
            .unwrap()
            .unwrap();
    }

    async fn receive(&mut self) -> Frame<Event> {
        timeout(
            WAIT,
            Frame::<Event>::receive(self.0.stdout.as_mut().unwrap()),
        )
        .await
        .expect("helper failed to reply")
        .unwrap()
        .expect("unexpected helper EOF")
    }

    async fn call(&mut self, frame: impl Into<Frame<Request>>) -> Event {
        self.send(frame).await;
        self.receive().await.header
    }

    async fn ready(target: &str, settings: Settings) -> Self {
        let mut helper = Self::new();
        let launch_id = Uuid::new_v4();
        let hello = Frame::from(Request::Hello {
            version: VERSION,
            launch_id,
            target: target.into(),
            settings,
        });
        let input = helper.0.stdin.as_mut().unwrap();
        for chunk in hello.encode().unwrap().chunks(3) {
            input.write_all(chunk).await.unwrap();
            tokio::task::yield_now().await;
        }
        assert_eq!(
            helper.receive().await.header,
            Event::Ready {
                version: VERSION,
                launch_id,
                managed_serial: true,
                warning: LINE_WARNING.into()
            }
        );
        assert_eq!(
            helper.call(Request::Status {}).await,
            Event::State {
                epoch: 0,
                state: State::Closed
            }
        );
        helper
    }

    async fn exit(&mut self, success: bool) {
        // Child::wait closes stdin unless we keep the handle ourselves.
        let _input = self.0.stdin.take();
        let status = timeout(WAIT, self.0.wait())
            .await
            .expect("helper failed to stop")
            .unwrap();
        assert_eq!(status.success(), success);
    }
}

#[tokio::test]
async fn handshake_is_mandatory_and_fails_closed() {
    let target = if cfg!(windows) {
        "COM99999"
    } else {
        "/dev/termshare-nonexistent"
    };
    for (version, port, baud, code) in [
        (0, target, 115200, Code::VersionMismatch),
        (VERSION, "*", 115200, Code::InvalidTarget),
        (VERSION, target, 0, Code::InvalidSettings),
    ] {
        let mut helper = Helper::new();
        let result = helper
            .call(Request::Hello {
                version,
                launch_id: Uuid::new_v4(),
                target: port.into(),
                settings: Settings {
                    baud,
                    ..Default::default()
                },
            })
            .await;
        assert_eq!(
            result,
            Event::Error {
                failed: Failed::Hello,
                code,
                state: State::Closed,
                epoch: 0
            }
        );
        helper.exit(false).await;
    }
    let mut helper = Helper::new();
    helper.send(Request::Open { op_id: 1, epoch: 1 }).await;
    helper.exit(false).await;
    let mut helper = Helper::ready(target, Settings::default()).await;
    helper.send(Request::Shutdown {}).await;
    helper.exit(true).await;
}

#[cfg(target_os = "linux")]
mod common;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use common::{expect, pair};
    use std::io::Write;
    use tokio::io::{AsyncBufReadExt, BufReader};

    fn write(epoch: u64, write_id: u64, bytes: &[u8]) -> Frame<Request> {
        Frame {
            header: Request::Write {
                epoch,
                write_id,
                part: 0,
                last: true,
                len: bytes.len(),
            },
            data: bytes.into(),
        }
    }

    impl Helper {
        async fn open(&mut self, target: &str, epoch: u64) {
            assert_eq!(
                self.call(Request::Open {
                    op_id: epoch,
                    epoch
                })
                .await,
                Event::Opened {
                    op_id: epoch,
                    epoch,
                    identity: Identity {
                        endpoint: target.into(),
                        usb: None
                    }
                }
            );
        }
        async fn rx(&mut self, epoch: u64, mut expected: &[u8]) {
            while !expected.is_empty() {
                let frame = self.receive().await;
                assert_eq!(
                    frame.header,
                    Event::Rx {
                        epoch,
                        len: frame.data.len()
                    }
                );
                expected = expected
                    .strip_prefix(frame.data.as_slice())
                    .expect("wrong serial payload");
            }
        }
    }

    #[tokio::test]
    async fn binary_round_trip_release_busy_reopen_and_parent_eof() {
        let (mut device, target) = pair();
        let mut helper = Helper::ready(&target, Settings::default()).await;
        let pid = helper.0.id().unwrap();
        helper.open(&target, 1).await;
        helper.open(&target, 1).await;
        let bytes: Vec<_> = (0..=255).collect();
        device.write_all(&bytes).unwrap();
        helper.rx(1, &bytes).await;
        let frame = write(1, 1, &bytes).encode().unwrap();
        for byte in frame {
            helper
                .0
                .stdin
                .as_mut()
                .unwrap()
                .write_u8(byte)
                .await
                .unwrap();
        }
        assert_eq!(
            helper.receive().await.header,
            Event::Written {
                write_id: 1,
                epoch: 1,
                part: 0,
                count: bytes.len()
            }
        );
        expect(&mut device, &bytes);

        for op_id in [2, 3] {
            assert_eq!(
                helper.call(Request::Close { op_id, epoch: 1 }).await,
                Event::Closed { op_id, epoch: 1 }
            );
        }
        assert!(matches!(
            helper.call(write(1, 2, b"closed")).await,
            Event::Error {
                code: Code::PortClosed,
                ..
            }
        ));

        // A second process can actually acquire the port. It keeps working
        // through the managed helper's failed attempt to reacquire it.
        let mut other = Command::new(EXE)
            .args(["--port", &target])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut banner = String::new();
        timeout(
            WAIT,
            BufReader::new(other.stderr.take().unwrap()).read_line(&mut banner),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(banner.starts_with("Connected to"), "{banner}");
        assert_eq!(
            helper.call(Request::Open { op_id: 4, epoch: 2 }).await,
            Event::Error {
                failed: Failed::Operation { op_id: 4 },
                code: Code::PortBusy,
                state: State::Closed,
                epoch: 2
            }
        );
        other
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"tool\x18")
            .await
            .unwrap();
        expect(&mut device, b"tool");
        assert!(
            timeout(WAIT, other.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );

        helper.open(&target, 3).await;
        assert_eq!(helper.0.id(), Some(pid));
        assert!(matches!(
            helper.call(Request::Close { op_id: 5, epoch: 1 }).await,
            Event::Error {
                code: Code::PortChanged,
                state: State::Open,
                ..
            }
        ));
        assert!(matches!(
            helper.call(write(1, 2, b"stale")).await,
            Event::Error {
                failed: Failed::Write {
                    write_id: 2,
                    part: 0
                },
                code: Code::PortChanged,
                ..
            }
        ));
        device.write_all(b"boot").unwrap();
        helper.rx(3, b"boot").await;
        assert!(matches!(
            helper.call(write(3, 1, b"!")).await,
            Event::Written { count: 1, .. }
        ));
        expect(&mut device, b"!");
        drop(helper.0.stdin.take());
        helper.exit(true).await;
        let _released =
            tokio_serial::SerialStream::open(&tokio_serial::new(target, 115200)).unwrap();
    }

    #[tokio::test]
    async fn every_close_ack_releases_all_device_descriptors() {
        let (_device, target) = pair();
        let mut helper = Helper::ready(&target, Settings::default()).await;
        let directory = format!("/proc/{}/fd", helper.0.id().unwrap());
        let handles = || {
            std::fs::read_dir(&directory)
                .unwrap()
                .filter_map(|entry| std::fs::read_link(entry.unwrap().path()).ok())
                .filter(|path| path == std::path::Path::new(&target))
                .count()
        };
        assert_eq!(handles(), 0);
        for epoch in 1..=8 {
            helper.open(&target, epoch).await;
            assert_eq!(handles(), 1);
            let op_id = 100 + epoch;
            assert_eq!(
                helper.call(Request::Close { op_id, epoch }).await,
                Event::Closed { op_id, epoch }
            );
            assert_eq!(handles(), 0);
            let _external =
                tokio_serial::SerialStream::open(&tokio_serial::new(&target, 115200)).unwrap();
        }
        helper.send(Request::Shutdown {}).await;
        helper.exit(true).await;
    }

    #[tokio::test]
    async fn a_failed_first_open_still_pins_the_selected_adapter() {
        use std::os::unix::fs::symlink;

        let (_original, first) = pair();
        let (_replacement, second) = pair();
        let dir = tempfile::tempdir().unwrap();
        let alias = dir.path().join("uart");
        symlink(&first, &alias).unwrap();
        let mut helper = Helper::ready(alias.to_str().unwrap(), Settings::default()).await;
        let busy = tokio_serial::SerialStream::open(&tokio_serial::new(first, 115200)).unwrap();
        assert!(matches!(
            helper.call(Request::Open { op_id: 1, epoch: 1 }).await,
            Event::Error {
                code: Code::PortBusy,
                state: State::Closed,
                ..
            }
        ));
        drop(busy);
        let new_alias = dir.path().join("other");
        symlink(&second, &new_alias).unwrap();
        std::fs::rename(new_alias, &alias).unwrap();
        assert_eq!(
            helper.call(Request::Open { op_id: 2, epoch: 2 }).await,
            Event::Error {
                failed: Failed::Operation { op_id: 2 },
                code: Code::IdentityMismatch,
                state: State::Closed,
                epoch: 2
            }
        );
        let _available =
            tokio_serial::SerialStream::open(&tokio_serial::new(second, 115200)).unwrap();
        helper.send(Request::Shutdown {}).await;
        helper.exit(true).await;
    }

    #[tokio::test]
    async fn translated_echo_and_disconnect_preserve_the_helper() {
        let (mut device, target) = pair();
        let mut helper = Helper::ready(
            &target,
            Settings {
                enter: Ending::Crlf,
                echo: true,
                ..Settings::default()
            },
        )
        .await;
        helper.open(&target, 1).await;
        assert!(matches!(
            helper.call(write(1, 1, b"\x18\r")).await,
            Event::Written { count: 3, .. }
        ));
        helper.rx(1, b"\x18\r\n").await;
        expect(&mut device, b"\x18\r\n");
        drop(device);
        assert_eq!(
            helper.receive().await.header,
            Event::Disconnected {
                epoch: 1,
                reason: Code::Disconnected
            }
        );
        assert_eq!(
            helper.call(Request::Status {}).await,
            Event::State {
                epoch: 1,
                state: State::Disconnected
            }
        );
        helper.send(Request::Shutdown {}).await;
        helper.exit(true).await;
    }
}

#[tokio::test]
async fn blocked_output_has_a_deadline_even_with_parent_alive() {
    let target = if cfg!(windows) {
        "COM99999"
    } else {
        "/dev/termshare-nonexistent"
    };
    let mut helper = Helper::ready(target, Settings::default()).await;
    let mut input = helper.0.stdin.take().unwrap();
    let frame = Frame::from(Request::Status {})
        .encode()
        .unwrap()
        .repeat(256);
    let flood = async {
        while input.write_all(&frame).await.is_ok() {}
        std::future::pending::<()>().await
    };
    tokio::select! {
        () = helper.exit(false) => (),
        () = flood => unreachable!(),
    }
}
