use crate::{Event, Request};
use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, ErrorKind};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_BODY: usize = 128 * 1024;
pub const MAX_HEADER: usize = 8 * 1024;
pub const MAX_DATA: usize = 16 * 1024;
const PREFIX: usize = 5; // kind + header length

pub trait Header: Serialize + DeserializeOwned {
    const KIND: u8;
    fn data_len(&self) -> Option<usize>;
}

impl Header for Request {
    const KIND: u8 = 1;
    fn data_len(&self) -> Option<usize> {
        match self {
            Self::Write { len, .. } => Some(*len),
            _ => None,
        }
    }
}

impl Header for Event {
    const KIND: u8 = 2;
    fn data_len(&self) -> Option<usize> {
        match self {
            Self::Rx { len, .. } => Some(*len),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Frame<H> {
    pub header: H,
    pub data: Vec<u8>,
}

impl<H> From<H> for Frame<H> {
    fn from(header: H) -> Self {
        Self {
            header,
            data: Vec::new(),
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "invalid managed serial frame")
}

fn validate(header: &impl Header, data: usize) -> io::Result<()> {
    match header.data_len() {
        None if data == 0 => Ok(()),
        Some(n) if (1..=MAX_DATA).contains(&n) && n == data => Ok(()),
        _ => Err(invalid()),
    }
}

impl<H: Header> Frame<H> {
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        validate(&self.header, self.data.len())?;
        let mut buffer = [0; MAX_HEADER];
        let mut space = &mut buffer[..];
        serde_json::to_writer(&mut space, &self.header).map_err(|_| invalid())?;
        let used = MAX_HEADER - space.len();
        let json = &buffer[..used];
        let len = PREFIX
            .checked_add(json.len())
            .and_then(|n| n.checked_add(self.data.len()))
            .ok_or_else(invalid)?;
        if len > MAX_BODY {
            return Err(invalid());
        }
        let mut out = Vec::with_capacity(4 + len);
        out.extend_from_slice(&(len as u32).to_be_bytes());
        out.push(H::KIND);
        out.extend_from_slice(&(json.len() as u32).to_be_bytes());
        out.extend_from_slice(json);
        out.extend_from_slice(&self.data);
        Ok(out)
    }

    pub async fn send(&self, out: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        out.write_all(&self.encode()?).await?;
        out.flush().await
    }

    /// EOF between frames is orderly shutdown. A truncated frame is an error.
    /// Keep this future alive across serial reads, or discard the entire pipe.
    pub async fn receive(input: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<Self>> {
        let mut length = [0; 4];
        if input.read(&mut length[..1]).await? == 0 {
            return Ok(None);
        }
        input.read_exact(&mut length[1..]).await?;
        let body = u32::from_be_bytes(length) as usize;
        if !(PREFIX + 1..=MAX_BODY).contains(&body) || input.read_u8().await? != H::KIND {
            return Err(invalid());
        }
        let header_len = input.read_u32().await? as usize;
        let data_len = (body - PREFIX)
            .checked_sub(header_len)
            .ok_or_else(invalid)?;
        if !(1..=MAX_HEADER).contains(&header_len) || data_len > MAX_DATA {
            return Err(invalid());
        }
        let mut json = vec![0; header_len];
        input.read_exact(&mut json).await?;
        let header: H = serde_json::from_slice(&json).map_err(|_| invalid())?;
        validate(&header, data_len)?;
        let mut data = vec![0; data_len];
        input.read_exact(&mut data).await?;
        Ok(Some(Self { header, data }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fragmented_max_payload_and_adjacent_control_are_distinct() {
        let frame = Frame {
            header: Request::Write {
                write_id: u64::MAX,
                epoch: 7,
                part: 0,
                last: true,
                len: MAX_DATA,
            },
            data: (0..MAX_DATA).map(|n| n as u8).collect(),
        };
        let control = Frame::from(Request::Shutdown {});
        let (mut input, mut output) = tokio::io::duplex(7);
        let send = async {
            frame.send(&mut output).await.unwrap();
            control.send(&mut output).await.unwrap();
            output.shutdown().await.unwrap();
        };
        let receive = async {
            for expected in [&frame, &control] {
                assert_eq!(
                    &Frame::<Request>::receive(&mut input)
                        .await
                        .unwrap()
                        .unwrap(),
                    expected
                );
            }
            assert!(
                Frame::<Request>::receive(&mut input)
                    .await
                    .unwrap()
                    .is_none()
            );
        };
        tokio::join!(send, receive);
    }

    #[tokio::test]
    async fn rejects_truncation_in_every_field() {
        let bytes = Frame {
            header: Event::Rx { epoch: 8, len: 3 },
            data: vec![0, 255, 2],
        }
        .encode()
        .unwrap();
        for n in 1..bytes.len() {
            assert_eq!(
                Frame::<Event>::receive(&mut &bytes[..n])
                    .await
                    .unwrap_err()
                    .kind(),
                ErrorKind::UnexpectedEof
            );
        }
        assert!(
            Frame::<Request>::receive(&mut bytes.as_slice())
                .await
                .is_err()
        );
    }

    async fn invalid_event(bytes: &[u8]) {
        assert_eq!(
            Frame::<Event>::receive(&mut &bytes[..])
                .await
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData
        );
    }

    #[tokio::test]
    async fn rejects_impossible_bounds_before_reading_the_body() {
        for (body, header) in [
            (0, 0),
            (MAX_BODY + 1, 1),
            (6, 0),
            (6, u32::MAX as usize),
            (MAX_HEADER + 6, MAX_HEADER + 1),
            (MAX_DATA + 7, 1),
        ] {
            let mut bytes = (body as u32).to_be_bytes().to_vec();
            bytes.push(Event::KIND);
            bytes.extend_from_slice(&(header as u32).to_be_bytes());
            invalid_event(&bytes).await;
        }
        let oversized = Frame::from(Event::Ready {
            version: crate::VERSION,
            launch_id: uuid::Uuid::new_v4(),
            managed_serial: true,
            warning: "x".repeat(MAX_HEADER),
        });
        assert!(oversized.encode().is_err());
        for n in [0, MAX_DATA + 1] {
            assert!(
                Frame {
                    header: Event::Rx { epoch: 1, len: n },
                    data: vec![0; n]
                }
                .encode()
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn rejects_extra_fields_and_payload_length_mismatches() {
        for header in [
            r#"{"type":"rx","epoch":"1","len":2}"#,
            r#"{"type":"rx","epoch":"1","len":1,"unexpected":0}"#,
            r#"{"type":"closed","op_id":"1","epoch":"1"}"#,
            r#"{"type":"rx","epoch":"01","len":1}"#,
            r#"{"type":"rx","epoch":1,"len":1}"#,
            r#"{"type":"shutdown"}"#,
        ] {
            let mut bytes = ((PREFIX + header.len() + 1) as u32).to_be_bytes().to_vec();
            bytes.push(Event::KIND);
            bytes.extend_from_slice(&(header.len() as u32).to_be_bytes());
            bytes.extend_from_slice(header.as_bytes());
            bytes.push(0);
            invalid_event(&bytes).await;
        }
        assert!(
            Frame {
                header: Request::Shutdown {},
                data: vec![0]
            }
            .encode()
            .is_err()
        );
    }
}
