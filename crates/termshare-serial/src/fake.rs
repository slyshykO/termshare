//! Hardware-free serial endpoint. Keep release and acknowledgement independently
//! controllable so tests can distinguish the lifetime of a handle from its reply.
use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf, duplex},
    sync::oneshot,
};

#[derive(Default, Debug, Clone)]
pub struct Counters {
    pub opens: usize,
    pub closes: usize,
    pub handles: usize,
    pub writes: usize,
    pub received: usize,
    pub sent: Vec<u8>,
}

#[derive(Default, Clone)]
pub struct Device(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    counts: Counters,
    identity: u64,
}

pub struct Port {
    device: Device,
    stream: DuplexStream,
    /// Fail after this many more bytes have been accepted.
    pub write_limit: Option<usize>,
}

impl Device {
    pub fn counts(&self) -> Counters {
        self.0.lock().unwrap().counts.clone()
    }

    pub fn replace(&self, identity: u64) {
        self.0.lock().unwrap().identity = identity;
    }

    pub fn open(&self, pinned: u64) -> io::Result<(Port, DuplexStream)> {
        let mut state = self.0.lock().unwrap();
        if pinned != state.identity {
            return Err(io::Error::other("identity mismatch"));
        }
        let counts = &mut state.counts;
        if counts.handles > 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        counts.opens += 1;
        counts.handles += 1;
        let (stream, peer) = duplex(1024);
        Ok((
            Port {
                device: self.clone(),
                stream,
                write_limit: None,
            },
            peer,
        ))
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        let counts = &mut self.device.0.lock().unwrap().counts;
        counts.handles -= 1;
        counts.closes += 1;
    }
}

impl AsyncRead for Port {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.stream).poll_read(cx, buf);
        self.device.0.lock().unwrap().counts.received += buf.filled().len() - before;
        result
    }
}

impl AsyncWrite for Port {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let n = bytes.len().min(self.write_limit.unwrap_or(usize::MAX));
        if n == 0 && !bytes.is_empty() {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        let result = Pin::new(&mut self.stream).poll_write(cx, &bytes[..n]);
        if let Poll::Ready(Ok(n)) = result {
            if let Some(left) = &mut self.write_limit {
                *left -= n;
            }
            let counts = &mut self.device.0.lock().unwrap().counts;
            counts.writes += 1;
            counts.sent.extend_from_slice(&bytes[..n]);
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

impl Port {
    pub async fn close(self, release: oneshot::Receiver<()>, ack: oneshot::Receiver<()>) {
        let _ = release.await;
        drop(self);
        let _ = ack.await;
    }
}

#[tokio::test]
async fn partial_io_exclusive_release_and_late_ack() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let device = Device::default();
    let (mut port, mut peer) = device.open(0).unwrap();
    peer.write_all(b"rx").await.unwrap();
    assert_eq!(port.read_u16().await.unwrap(), u16::from_be_bytes(*b"rx"));
    port.write_limit = Some(2);
    assert!(port.write_all(b"abcd").await.is_err());
    let counts = device.counts();
    assert_eq!((counts.writes, counts.received), (1, 2));
    assert_eq!(counts.sent, b"ab");

    let (release, wait_release) = oneshot::channel();
    let (ack, wait_ack) = oneshot::channel();
    let closing = tokio::spawn(port.close(wait_release, wait_ack));
    tokio::task::yield_now().await;
    assert_eq!(
        device.open(0).err().unwrap().kind(),
        io::ErrorKind::WouldBlock
    );
    release.send(()).unwrap();
    let mut bytes = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        peer.read_to_end(&mut bytes),
    )
    .await
    .expect("release should drop the stream before acknowledgement")
    .unwrap();
    assert_eq!(bytes, b"ab");
    assert_eq!(device.counts().handles, 0);
    assert!(!closing.is_finished());
    device.clone().replace(1);
    assert!(device.open(0).is_err());
    let next = device.open(1).unwrap();
    ack.send(()).unwrap();
    closing.await.unwrap();
    assert_eq!(device.counts().handles, 1);
    drop(next);
    let counts = device.counts();
    assert_eq!((counts.opens, counts.closes, counts.handles), (2, 2, 0));
}

#[tokio::test]
async fn either_split_half_keeps_the_device_busy() {
    let device = Device::default();
    for reader_first in [true, false] {
        let (port, _peer) = device.open(0).unwrap();
        let (reader, writer) = tokio::io::split(port);
        let check_busy = || {
            assert_eq!(device.counts().handles, 1);
            assert_eq!(
                device.open(0).err().unwrap().kind(),
                io::ErrorKind::WouldBlock
            );
        };
        if reader_first {
            drop(reader);
            check_busy();
            drop(writer);
        } else {
            drop(writer);
            check_busy();
            drop(reader);
        }
        assert_eq!(device.counts().handles, 0);
    }
    assert_eq!(device.counts().closes, 2);
}
