use std::future::Future;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    time::Sleep,
};

pub struct WriteDeadline<T> {
    inner: T,
    deadline: Option<Pin<Box<Sleep>>>,
}
impl<T> WriteDeadline<T> {
    pub fn new(inner: T) -> Self {
        Self {
            inner,
            deadline: None,
        }
    }
    fn expired(&mut self, cx: &mut Context<'_>) -> bool {
        self.deadline
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(Duration::from_secs(30))))
            .as_mut()
            .poll(cx)
            .is_ready()
    }
}
impl<T: AsyncRead + Unpin> AsyncRead for WriteDeadline<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for WriteDeadline<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.expired(cx) {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "response write timeout",
            )));
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.deadline.is_some() && self.expired(cx) {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "response write timeout",
            )));
        }
        let result = Pin::new(&mut self.inner).poll_flush(cx);
        if result.is_ready() {
            self.deadline = None;
        }
        result
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    #[tokio::test(start_paused = true)]
    async fn stalled_client_times_out() {
        let (writer, _reader) = tokio::io::duplex(8);
        let mut writer = WriteDeadline::new(writer);
        let error = writer.write_all(&[0; 16]).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
    #[tokio::test(start_paused = true)]
    async fn flush_resets_deadline() {
        let (writer, _reader) = tokio::io::duplex(8);
        let mut writer = WriteDeadline::new(writer);
        writer.write_all(&[0]).await.unwrap();
        writer.flush().await.unwrap();
        tokio::time::advance(Duration::from_secs(60)).await;
        writer.write_all(&[0]).await.unwrap();
        writer.flush().await.unwrap();
    }
}
