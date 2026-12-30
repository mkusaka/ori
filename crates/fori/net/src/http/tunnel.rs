use super::super::http_settings::{IpFamily, Tls};
use super::{invalid, same};
use hyper::{Uri, header::HeaderValue};
use smol::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    process::{ChildStdin, ChildStdout, Command, Stdio},
};
use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, ready},
};

#[cfg(test)]
#[path = "tunnel/tests.rs"]
mod tests;

pub(super) struct Tunnel {
    input: ChildStdin,
    output: ChildStdout,
    status: Pin<Box<dyn Future<Output = io::Result<()>> + Send>>,
    closed: Arc<AtomicBool>,
    eof: bool,
}

impl Tunnel {
    pub(super) async fn http_one(self) -> io::Result<super::Sender> {
        let closed = self.closed.clone();
        super::http_one(self, Some(closed)).await
    }
}

impl AsyncRead for Tunnel {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut [u8]) -> Poll<io::Result<usize>> {
        let n = ready!(Pin::new(&mut self.output).poll_read(cx, buf))?;
        if n == 0 && !buf.is_empty() && !self.eof {
            // Stop reuse immediately, but keep checking the worker for close-delimited HTTP.
            self.closed.store(true, Ordering::Relaxed);
            let result = ready!(self.status.as_mut().poll(cx));
            self.eof = true;
            result?;
        }
        Poll::Ready(Ok(n))
    }
}
impl AsyncWrite for Tunnel {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.input).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_flush(cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_close(cx)
    }
}

pub(super) async fn open(
    url: &Uri,
    origin: &Uri,
    (policy, family): (&Tls, IpFamily),
    resolved: Option<&Uri>,
    proxy: Option<&Uri>,
    login: Option<&HeaderValue>,
    socks: Option<&std::path::Path>,
) -> io::Result<(Tunnel, hyper::Version)> {
    let (mut flags, paths) = policy.transport(same(url, origin));
    flags[0] |= (u8::from(policy.http2) << 1) | ((family as u8) << 2);
    let host = url.host().ok_or_else(|| invalid("missing HTTPS host"))?.trim_matches(['[', ']']);
    let port = url.port_u16().unwrap_or(443).to_string();
    let address = resolved.and_then(Uri::host).unwrap_or_default().trim_matches(['[', ']']);
    let proxy = if let Some(proxy) = proxy {
        format!("{}:{}", proxy.host().ok_or_else(|| invalid("missing proxy host"))?, proxy.port_u16().unwrap_or(80))
    } else {
        String::new()
    };
    let mut hello = if socks.is_some() { b"TLS2" } else { b"TLS1" }.to_vec();
    hello.extend_from_slice(&flags);
    for field in paths.into_iter().chain([
        host.as_bytes(),
        port.as_bytes(),
        address.as_bytes(),
        socks.map_or(proxy.as_bytes(), |path| path.as_os_str().as_encoded_bytes()),
        login.map_or(&[][..], HeaderValue::as_bytes),
    ]) {
        if field.len() > 65536 {
            return Err(invalid("oversized TLS setting"));
        }
        hello.extend_from_slice(&(field.len() as u32).to_be_bytes());
        hello.extend_from_slice(field);
    }
    let helper = std::env::current_exe()?.canonicalize()?.with_file_name("fori-tls");
    let mut child = Command::new(helper).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let mut input = child.stdin.take().ok_or_else(|| invalid("no TLS input"))?;
    let mut output = child.stdout.take().ok_or_else(|| invalid("no TLS output"))?;
    input.write_all(&hello).await?;
    let mut response = [0];
    output.read_exact(&mut response).await?;
    let version = match response {
        [0] => hyper::Version::HTTP_11,
        [2] if policy.http2 => hyper::Version::HTTP_2,
        _ => return Err(invalid("invalid TLS handshake reply")),
    };
    if socks.is_some() {
        fori_core::trace::curl_info("SOCKS4 request granted");
    }
    let status =
        Box::pin(
            async move { if child.status().await?.success() { Ok(()) } else { Err(invalid("TLS transport failed")) } },
        );
    Ok((Tunnel { input, output, status, closed: Arc::default(), eof: false }, version))
}
