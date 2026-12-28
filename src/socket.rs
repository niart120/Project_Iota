use axum::serve::Listener;
use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    time::{Sleep, sleep},
};
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

pub struct Local {
    pub listener: TcpListener,
    pub limit: Duration,
    pub abort_io: CancellationToken,
}
pub struct Socket {
    tcp: TcpStream,
    limit: Duration,
    stall: Option<Pin<Box<Sleep>>>,
    abort_io: Pin<Box<WaitForCancellationFutureOwned>>,
}
impl Listener for Local {
    type Io = Socket;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Socket, SocketAddr) {
        let (tcp, addr) = Listener::accept(&mut self.listener).await;
        let _ = tcp.set_nodelay(true);
        (
            Socket {
                tcp,
                limit: self.limit,
                stall: None,
                abort_io: Box::pin(self.abort_io.clone().cancelled_owned()),
            },
            addr,
        )
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}
impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        b: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check_abort(cx)?;
        Pin::new(&mut self.tcp).poll_read(cx, b)
    }
}
impl Socket {
    fn check_abort(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if self.abort_io.as_mut().poll(cx).is_ready() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Ok(())
    }

    fn check_write(
        &mut self,
        cx: &mut Context<'_>,
        result: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        if result.is_ready() {
            self.stall = None;
            return result;
        }
        let stall = self
            .stall
            .get_or_insert_with(|| Box::pin(sleep(self.limit)));
        if stall.as_mut().poll(cx).is_ready() {
            Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
        } else {
            Poll::Pending
        }
    }
}
impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        b: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check_abort(cx)?;
        let result = Pin::new(&mut self.tcp).poll_write(cx, b);
        self.check_write(cx, result)
    }
    fn is_write_vectored(&self) -> bool {
        self.tcp.is_write_vectored()
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.check_abort(cx)?;
        let result = Pin::new(&mut self.tcp).poll_write_vectored(cx, bufs);
        self.check_write(cx, result)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn abort_prevents_writes_even_when_the_socket_is_writable() -> io::Result<()> {
        let mut local = Local {
            listener: TcpListener::bind("127.0.0.1:0").await?,
            limit: Duration::from_secs(5),
            abort_io: CancellationToken::new(),
        };
        let mut peer = TcpStream::connect(local.local_addr()?).await?;
        let (mut socket, _) = local.accept().await;
        socket.tcp.writable().await?;
        local.abort_io.cancel();
        let single = socket.write(b"a").await;
        let vectored = socket.write_vectored(&[io::IoSlice::new(b"b")]).await;
        for result in [single, vectored] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
        }
        socket.shutdown().await?;
        assert_eq!(peer.read(&mut [0; 1]).await?, 0);
        Ok(())
    }

    #[tokio::test]
    async fn accepted_socket_supports_vectored_writes() -> io::Result<()> {
        let mut local = Local {
            listener: TcpListener::bind("127.0.0.1:0").await?,
            limit: Duration::from_secs(5),
            abort_io: CancellationToken::new(),
        };
        let mut peer = TcpStream::connect(local.local_addr()?).await?;
        let (mut socket, _) = local.accept().await;
        assert!(socket.is_write_vectored());

        let expected = b"4\r\ndata\r\n!";
        let buffers = [b"4\r\n".as_slice(), b"data", b"\r\n"].map(io::IoSlice::new);
        // 小さな書き込みで先頭の領域しか渡さない既定実装への後退を検出する。
        let sent = socket.write_vectored(&buffers).await?;
        assert!(sent > buffers[0].len());
        socket.write_all(&expected[sent..]).await?;
        socket.shutdown().await?;
        let mut received = Vec::new();
        peer.read_to_end(&mut received).await?;
        assert_eq!(&received, expected);
        Ok(())
    }
}
