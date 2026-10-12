//! Reading and writing NQX records on an async byte stream.

use nqx_proto::consts::MESSAGE_HEADER_LEN;
use nqx_proto::message::msg_type;
use nqx_proto::{parse_header, Binding, ControlMessage, DecodeError};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// An owned record read from a stream.
#[derive(Debug)]
pub enum OwnedRecord {
    Control(ControlMessage),
    Datagram(Vec<u8>),
}

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("stream closed")]
    Closed,
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("decode: {0}")]
    Decode(#[from] DecodeError),
}

/// Reads exactly one record. Returns `Closed` on a clean EOF at a record boundary.
pub async fn read_record<R: AsyncRead + Unpin>(
    r: &mut R,
    binding: Binding,
) -> Result<OwnedRecord, ReadError> {
    let mut hdr = [0u8; MESSAGE_HEADER_LEN];
    match r.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(ReadError::Closed),
        Err(e) => return Err(e.into()),
    }
    let h = parse_header(&hdr, binding)?.expect("4 bytes present");
    let mut body = vec![0u8; h.len];
    r.read_exact(&mut body).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            ReadError::Decode(DecodeError::Truncated)
        } else {
            ReadError::Io(e)
        }
    })?;
    if h.msg_type == msg_type::DATAGRAM {
        if body.is_empty() {
            return Err(DecodeError::BadDatagram("empty").into());
        }
        Ok(OwnedRecord::Datagram(body))
    } else {
        Ok(OwnedRecord::Control(ControlMessage::decode_body(
            h.msg_type, &body,
        )?))
    }
}

pub async fn write_message<W: AsyncWrite + Unpin>(
    w: &mut W,
    m: &ControlMessage,
) -> std::io::Result<()> {
    let bytes = m
        .encode()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;
    w.write_all(&bytes).await
}
