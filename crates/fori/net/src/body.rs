use super::{invalid, unsupported};
use hyper::{
    Response,
    body::{Body as _, Bytes, Incoming},
    header::CONTENT_ENCODING,
};
use smol::{Timer, io::AsyncRead};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
    time::Instant,
};
use zlib_rs::{Inflate, InflateFlush, Status};

/// At most one outstanding data frame. Dropping the reader cancels the stream.
pub struct Body {
    input: Incoming,
    frame: Bytes,
    deadline: Timer,
    gzip: Option<Inflate>,
    finished: bool,
    eof: bool,
}
impl Body {
    pub(crate) fn new(response: Response<Incoming>, deadline: Instant) -> io::Result<Self> {
        let gzip = match response.headers().get(CONTENT_ENCODING).map(|v| v.as_bytes()) {
            Some(b"gzip") => Some(Inflate::new(true, 31)),
            Some(b"identity") | None => None,
            _ => return Err(unsupported("content encoding")),
        };
        Ok(Self {
            input: response.into_body(),
            frame: Bytes::new(),
            deadline: Timer::at(deadline),
            gzip,
            finished: false,
            eof: false,
        })
    }
}
impl AsyncRead for Body {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut [u8]) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if out.is_empty() {
            return Poll::Ready(Ok(0));
        }
        loop {
            if Pin::new(&mut this.deadline).poll(cx).is_ready() {
                return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
            }
            if this.frame.is_empty() && !this.eof {
                match ready!(Pin::new(&mut this.input).poll_frame(cx)) {
                    Some(frame) => {
                        this.frame = frame.map_err(io::Error::other)?.into_data().unwrap_or_default();
                        if this.frame.is_empty() {
                            continue;
                        }
                    }
                    None => this.eof = true,
                }
            }
            let Some(gzip) = &mut this.gzip else {
                let n = io::Read::read(&mut this.frame.as_ref(), out)?;
                this.frame = this.frame.slice(n..);
                return Poll::Ready(Ok(n));
            };
            if this.finished {
                return Poll::Ready(if this.eof { Ok(0) } else { Err(invalid("trailing gzip data")) });
            }
            let (before, produced) = (gzip.total_in(), gzip.total_out());
            let status =
                gzip.decompress(&this.frame, out, InflateFlush::NoFlush).map_err(|_| invalid("invalid gzip"))?;
            let used = gzip.total_in().saturating_sub(before) as usize;
            let n = gzip.total_out().saturating_sub(produced) as usize;
            this.frame = this.frame.slice(used..);
            this.finished = status == Status::StreamEnd;
            if n != 0 {
                return Poll::Ready(Ok(n));
            }
            if used == 0 && !this.finished {
                return Poll::Ready(Err(invalid("truncated gzip")));
            }
        }
    }
}
