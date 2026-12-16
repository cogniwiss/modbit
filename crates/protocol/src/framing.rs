//! Length-prefixed framing for the local SurfaceProtocol (docs/30): a 4-byte
//! big-endian length followed by one encoded `SurfaceFrame`. Frames above
//! [`MAX_FRAME_BYTES`] are rejected before allocation on both sides
//! (REQ-EV-0108: no giant IPC body; large payloads go by OutputRef).

// PX-168 lint policy: this file baselined expect/unwrap sites; new ones need review.
#![allow(clippy::expect_used)]
use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::v1::SurfaceFrame;

/// Write any length-prefixed protobuf message (shared by the execd protocol).
pub async fn write_message<W: AsyncWrite + Unpin, M: Message>(
    w: &mut W,
    msg: &M,
) -> Result<(), FrameError> {
    let bytes = msg.encode_to_vec();
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            declared: bytes.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    let len = u32::try_from(bytes.len()).expect("bounded above");
    w.write_all(&len.to_be_bytes()).await?;
    w.write_all(&bytes).await?;
    w.flush().await?;
    Ok(())
}

/// Read any length-prefixed protobuf message; `Ok(None)` on clean EOF.
pub async fn read_message<R: AsyncRead + Unpin, M: Message + Default>(
    r: &mut R,
) -> Result<Option<M>, FrameError> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let declared = u32::from_be_bytes(len) as usize;
    if declared > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            declared,
            max: MAX_FRAME_BYTES,
        });
    }
    let mut buf = vec![0u8; declared];
    r.read_exact(&mut buf).await?;
    Ok(Some(M::decode(buf.as_slice())?))
}

/// A reader of length-prefixed protobuf messages that is cancel-safe: a
/// caller may drop [`MessageReader::read`] at any await (under a timeout or
/// in a `select!`) and the next call returns the same message, because the
/// bytes already received stay in this reader's buffer. [`read_message`]
/// keeps them in its own future, so dropping it after the length arrived and
/// before the body did loses the length, and the next read takes the body
/// for a length (a Windows named pipe hands the reader the four length bytes
/// on their own when the writer wrote them on their own).
pub struct MessageReader<R> {
    inner: R,
    buf: Vec<u8>,
}

impl<R> std::fmt::Debug for MessageReader<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageReader")
            .field("buffered", &self.buf.len())
            .finish_non_exhaustive()
    }
}

impl<R: AsyncRead + Unpin> MessageReader<R> {
    /// Read messages from `inner`, which must not have been read past a
    /// message boundary.
    pub fn new(inner: R) -> Self {
        Self::from_parts(inner, Vec::new())
    }

    /// Resume reading from `inner` with `buffered`, the bytes a previous
    /// reader had received and not yet returned ([`Self::into_parts`]).
    pub fn from_parts(inner: R, buffered: Vec<u8>) -> Self {
        Self {
            inner,
            buf: buffered,
        }
    }

    /// The underlying stream and the bytes received but not yet returned.
    pub fn into_parts(self) -> (R, Vec<u8>) {
        (self.inner, self.buf)
    }

    /// The underlying stream, for writing to a duplex one. Reading from it
    /// directly would bypass the buffer.
    pub fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// The next message; `Ok(None)` on a clean EOF before a whole length.
    /// Cancel-safe: the only await is a read whose bytes land in the buffer.
    pub async fn read<M: Message + Default>(&mut self) -> Result<Option<M>, FrameError> {
        loop {
            let mut need = 4usize;
            if let Some(len) = self.buf.first_chunk::<4>() {
                let declared = u32::from_be_bytes(*len) as usize;
                if declared > MAX_FRAME_BYTES {
                    return Err(FrameError::TooLarge {
                        declared,
                        max: MAX_FRAME_BYTES,
                    });
                }
                need = 4 + declared;
                if self.buf.len() >= need {
                    let decoded = M::decode(&self.buf[4..need]);
                    self.buf.drain(..need);
                    if self.buf.is_empty() && self.buf.capacity() > READ_CHUNK {
                        self.buf = Vec::new();
                    }
                    return Ok(Some(decoded?));
                }
            }
            self.buf.reserve((need - self.buf.len()).max(READ_CHUNK));
            if self.inner.read_buf(&mut self.buf).await? == 0 {
                if self.buf.len() < 4 {
                    return Ok(None);
                }
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
            }
        }
    }
}

/// The sending side's counterpart of [`MessageReader`]: a writer of
/// length-prefixed protobuf messages whose send is cancel-safe for the
/// stream. [`write_message`] writes a message with several writes, so a
/// caller that drops it part way (under a timeout, on a peer that is not
/// reading) leaves part of a message on the stream, and the peer reads the
/// next message's bytes as the rest of it. This writer keeps the encoded
/// message and how much of it went out; a send dropped part way is finished
/// by the next [`MessageWriter::send`] (or [`MessageWriter::finish`]) before
/// anything else is written. A dropped send's message is therefore delivered
/// late rather than lost or cut, since its first bytes may already be out.
/// It holds no stream, so one value serves either half of a split
/// connection or the whole of a duplex one.
#[derive(Debug, Default)]
pub struct MessageWriter {
    pending: Vec<u8>,
    written: usize,
}

impl MessageWriter {
    /// A writer with nothing pending.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Write `msg` whole to `w`, after whatever a dropped send left.
    pub async fn send<W: AsyncWrite + Unpin, M: Message>(
        &mut self,
        w: &mut W,
        msg: &M,
    ) -> Result<(), FrameError> {
        self.finish(w).await?;
        let len = msg.encoded_len();
        if len > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge {
                declared: len,
                max: MAX_FRAME_BYTES,
            });
        }
        let prefix = u32::try_from(len).expect("bounded above");
        self.pending.clear();
        self.pending.reserve(4 + len);
        self.pending.extend_from_slice(&prefix.to_be_bytes());
        msg.encode(&mut self.pending)
            .expect("the buffer was reserved for the encoded length");
        self.written = 0;
        self.finish(w).await
    }

    /// Write out what a dropped send left, then flush. Cancel-safe: the
    /// only awaits are a single write, whose count is recorded as soon as
    /// it completes, and a flush.
    pub async fn finish<W: AsyncWrite + Unpin>(&mut self, w: &mut W) -> Result<(), FrameError> {
        while self.written < self.pending.len() {
            let n = w.write(&self.pending[self.written..]).await?;
            if n == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into());
            }
            self.written += n;
        }
        if !self.pending.is_empty() {
            w.flush().await?;
            if self.pending.capacity() > READ_CHUNK {
                self.pending = Vec::new();
            } else {
                self.pending.clear();
            }
            self.written = 0;
        }
        Ok(())
    }
}

/// How much a [`MessageReader`] asks the stream for at least.
const READ_CHUNK: usize = 16 * 1024;

/// Hard ceiling for one frame.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Framing errors.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// I/O failure or peer closed.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// Declared length exceeds the ceiling.
    #[error("frame of {declared} bytes exceeds the {max}-byte ceiling")]
    TooLarge {
        /// Declared length.
        declared: usize,
        /// Ceiling.
        max: usize,
    },
    /// Bytes do not decode as a `SurfaceFrame`.
    #[error("malformed frame: {0}")]
    Malformed(#[from] prost::DecodeError),
    /// A frame with no body.
    #[error("empty frame body")]
    EmptyBody,
}

/// Write one frame.
pub async fn write_frame<W: AsyncWrite + Unpin>(
    w: &mut W,
    frame: &SurfaceFrame,
) -> Result<(), FrameError> {
    let bytes = frame.encode_to_vec();
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            declared: bytes.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    let len = u32::try_from(bytes.len()).expect("bounded above");
    w.write_all(&len.to_be_bytes()).await?;
    w.write_all(&bytes).await?;
    w.flush().await?;
    Ok(())
}

/// Read one frame; `Ok(None)` on a clean EOF before any length byte.
pub async fn read_frame<R: AsyncRead + Unpin>(
    r: &mut R,
) -> Result<Option<SurfaceFrame>, FrameError> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let declared = u32::from_be_bytes(len) as usize;
    if declared > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            declared,
            max: MAX_FRAME_BYTES,
        });
    }
    let mut buf = vec![0u8; declared];
    r.read_exact(&mut buf).await?;
    let frame = SurfaceFrame::decode(buf.as_slice())?;
    if frame.body.is_none() {
        return Err(FrameError::EmptyBody);
    }
    Ok(Some(frame))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v1::{ProtocolError, surface_frame::Body};

    #[tokio::test]
    async fn round_trips_and_rejects_oversized_or_malformed_frames() {
        let frame = SurfaceFrame {
            body: Some(Body::Error(ProtocolError {
                code: "X".into(),
                message: "y".into(),
            })),
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &frame).await.unwrap();
        let mut cursor = std::io::Cursor::new(buf.clone());
        assert_eq!(read_frame(&mut cursor).await.unwrap(), Some(frame));
        assert_eq!(read_frame(&mut cursor).await.unwrap(), None);

        let mut huge = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes().to_vec();
        huge.extend_from_slice(&[0; 8]);
        let err = read_frame(&mut std::io::Cursor::new(huge))
            .await
            .unwrap_err();
        assert!(matches!(err, FrameError::TooLarge { .. }), "{err}");

        let mut bad = 3u32.to_be_bytes().to_vec();
        bad.extend_from_slice(&[0xff, 0xff, 0xff]);
        let err = read_frame(&mut std::io::Cursor::new(bad))
            .await
            .unwrap_err();
        assert!(matches!(err, FrameError::Malformed(_)), "{err}");

        let empty = 0u32.to_be_bytes().to_vec();
        let err = read_frame(&mut std::io::Cursor::new(empty))
            .await
            .unwrap_err();
        assert!(matches!(err, FrameError::EmptyBody), "{err}");
    }

    /// A reader dropped mid-message keeps what it had: the next read returns
    /// the message whole, whatever the boundaries the bytes arrived in.
    #[tokio::test]
    async fn a_message_reader_survives_being_dropped_mid_message() {
        let frame = SurfaceFrame {
            body: Some(Body::Error(ProtocolError {
                code: "X".into(),
                message: "y".repeat(100),
            })),
        };
        let mut wire = Vec::new();
        write_frame(&mut wire, &frame).await.unwrap();
        write_frame(&mut wire, &frame).await.unwrap();
        let one = wire.len() / 2;
        // Cut inside the first message's length, at its end, inside its
        // body; and inside the second message's length and body.
        for split in [1, 3, 4, 5, 50, one - 1, one + 2, one + 4, one + 50] {
            let (mut tx, rx) = tokio::io::duplex(1 << 16);
            let mut r = MessageReader::new(rx);
            tx.write_all(&wire[..split]).await.unwrap();
            if split > one {
                assert_eq!(
                    r.read().await.unwrap(),
                    Some(frame.clone()),
                    "split {split}"
                );
            }
            let early = tokio::time::timeout(
                std::time::Duration::from_millis(20),
                r.read::<SurfaceFrame>(),
            )
            .await;
            assert!(early.is_err(), "split {split}: {early:?}");
            tx.write_all(&wire[split..]).await.unwrap();
            drop(tx);
            if split < one {
                assert_eq!(
                    r.read().await.unwrap(),
                    Some(frame.clone()),
                    "split {split}"
                );
            }
            assert_eq!(
                r.read().await.unwrap(),
                Some(frame.clone()),
                "split {split}"
            );
            assert_eq!(
                r.read::<SurfaceFrame>().await.unwrap(),
                None,
                "split {split}"
            );
        }

        let mut huge = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes().to_vec();
        huge.extend_from_slice(&[0; 8]);
        let err = MessageReader::new(std::io::Cursor::new(huge))
            .read::<SurfaceFrame>()
            .await
            .unwrap_err();
        assert!(matches!(err, FrameError::TooLarge { .. }), "{err}");

        let mut cut = Vec::new();
        write_frame(&mut cut, &frame).await.unwrap();
        cut.truncate(10);
        let err = MessageReader::new(std::io::Cursor::new(cut))
            .read::<SurfaceFrame>()
            .await
            .unwrap_err();
        assert!(matches!(err, FrameError::Io(_)), "{err}");
    }

    /// A send dropped part way is finished by the next one: the reader sees
    /// both messages whole, in order.
    #[tokio::test]
    async fn a_message_writer_finishes_a_dropped_send_first() {
        let big = SurfaceFrame {
            body: Some(Body::Error(ProtocolError {
                code: "BIG".into(),
                message: "z".repeat(200_000),
            })),
        };
        let small = SurfaceFrame {
            body: Some(Body::Error(ProtocolError {
                code: "S".into(),
                message: "s".into(),
            })),
        };
        let (mut tx, rx) = tokio::io::duplex(4096);
        let mut w = MessageWriter::new();
        let stalled =
            tokio::time::timeout(std::time::Duration::from_millis(20), w.send(&mut tx, &big)).await;
        assert!(stalled.is_err(), "{stalled:?}");
        let reader = tokio::spawn(async move {
            let mut r = MessageReader::new(rx);
            let a = r.read::<SurfaceFrame>().await.unwrap();
            let b = r.read::<SurfaceFrame>().await.unwrap();
            (a, b)
        });
        w.send(&mut tx, &small).await.unwrap();
        drop(tx);
        assert_eq!(reader.await.unwrap(), (Some(big), Some(small)));
    }
}
