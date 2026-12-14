//! Bounds PostgreSQL backend frames before the client codec buffers their bodies.

use std::io;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::{ChannelBinding, TlsStream};

const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const HEADER_BYTES: usize = 5;

/// On the TLS path the socket bypasses framing during negotiation and the
/// decrypted stream applies the limit. Plain connections apply it at the socket.
pub(crate) struct Wire<S> {
    inner: S,
    exceeded: Option<Arc<AtomicBool>>,
    header: [u8; HEADER_BYTES],
    read: usize,
    emitted: usize,
    remaining: usize,
}

impl<S> Wire<S> {
    pub(crate) fn new(inner: S, exceeded: Option<Arc<AtomicBool>>) -> Self {
        Self {
            inner,
            exceeded,
            header: [0; HEADER_BYTES],
            read: 0,
            emitted: 0,
            remaining: 0,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Wire<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        dst: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let Some(exceeded) = &this.exceeded else {
            return Pin::new(&mut this.inner).poll_read(cx, dst);
        };
        if exceeded.load(Ordering::Acquire) {
            return Poll::Ready(Err(large_frame()));
        }
        if dst.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        while this.read < HEADER_BYTES {
            let mut header = ReadBuf::new(&mut this.header[this.read..]);
            std::task::ready!(Pin::new(&mut this.inner).poll_read(cx, &mut header))?;
            if header.filled().is_empty() {
                return Poll::Ready(if this.read == 0 {
                    Ok(())
                } else {
                    Err(short_frame())
                });
            }
            this.read += header.filled().len();
            if this.read == HEADER_BYTES {
                let [_, a, b, c, d] = this.header;
                let length = u32::from_be_bytes([a, b, c, d]) as usize;
                if length < 4 {
                    return Poll::Ready(Err(short_frame()));
                }
                if length >= MAX_FRAME_BYTES {
                    exceeded.store(true, Ordering::Release);
                    return Poll::Ready(Err(large_frame()));
                }
                this.remaining = length - 4;
            }
        }
        if this.emitted < HEADER_BYTES {
            let end = HEADER_BYTES.min(this.emitted + dst.remaining());
            dst.put_slice(&this.header[this.emitted..end]);
            this.emitted = end;
        } else {
            let limit = this.remaining.min(dst.remaining());
            let mut body = ReadBuf::new(dst.initialize_unfilled_to(limit));
            std::task::ready!(Pin::new(&mut this.inner).poll_read(cx, &mut body))?;
            let n = body.filled().len();
            if n == 0 {
                return Poll::Ready(Err(short_frame()));
            }
            this.remaining -= n;
            dst.advance(n);
        }
        if this.emitted == HEADER_BYTES && this.remaining == 0 {
            this.read = 0;
            this.emitted = 0;
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Wire<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        src: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, src)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

impl<S: TlsStream + Unpin> TlsStream for Wire<S> {
    fn channel_binding(&self) -> ChannelBinding {
        self.inner.channel_binding()
    }
}

fn large_frame() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "PostgreSQL frame exceeds the receive limit",
    )
}

fn short_frame() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid PostgreSQL frame length",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn oversized_frame_is_rejected_on_header_alone() {
        let (mut sender, receiver) = tokio::io::duplex(16);
        let limited = Arc::new(AtomicBool::new(false));
        let mut wire = Wire::new(receiver, Some(limited.clone()));
        sender.write_all(&[b'D', 0, 64, 0, 0]).await.unwrap();
        let error = wire.read_u8().await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(limited.load(Ordering::Acquire));
        assert!(wire.read_u8().await.is_err());
    }

    #[tokio::test]
    async fn adjacent_empty_and_nonempty_frames_are_preserved() {
        let (mut sender, receiver) = tokio::io::duplex(16);
        let mut wire = Wire::new(receiver, Some(Arc::default()));
        let frames = [b'1', 0, 0, 0, 4, b'Z', 0, 0, 0, 5, b'I'];
        sender.write_all(&frames).await.unwrap();
        drop(sender);
        let mut decoded = Vec::new();
        wire.read_to_end(&mut decoded).await.unwrap();
        assert_eq!(decoded, frames);
    }
}
