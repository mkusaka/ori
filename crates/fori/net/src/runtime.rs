//! No second runtime. Hyper's cursor only permits safe advancement via put_slice.
use hyper::rt::{Executor, Read, ReadBufCursor, Write};
use smol::io::{AsyncRead, AsyncWrite};
use std::{
    io::{self, IoSlice},
    pin::Pin,
    task::{Context, Poll, ready},
};

#[derive(Clone, Copy)]
pub struct Spawn;
impl<F: Future<Output = ()> + Send + 'static> Executor<F> for Spawn {
    fn execute(&self, fut: F) {
        smol::spawn(fut).detach()
    }
}

pub struct Io<T> {
    inner: T,
    scratch: Vec<u8>,
}
impl<T> Io<T> {
    pub fn new(inner: T) -> Self {
        Self { inner, scratch: vec![0; 32768] }
    }
}
impl<T: AsyncRead + Unpin> Read for Io<T> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, mut buf: ReadBufCursor<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let len = buf.remaining().min(this.scratch.len());
        let Some(dst) = this.scratch.get_mut(..len) else { return Poll::Ready(Err(io::Error::other("read buffer"))) };
        let n = ready!(Pin::new(&mut this.inner).poll_read(cx, dst))?;
        buf.put_slice(dst.get(..n).ok_or_else(|| io::Error::other("overlong read"))?);
        Poll::Ready(Ok(()))
    }
}
impl<T: AsyncWrite + Unpin> Write for Io<T> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_close(cx)
    }
    fn is_write_vectored(&self) -> bool {
        true
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }
}
