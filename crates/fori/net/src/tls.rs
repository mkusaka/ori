//! Rustls is provider-neutral. Applications choose the provider at startup.
use crate::{invalid, unsupported};
use hyper::{Uri, Version};
use rustls::{ClientConfig, ClientConnection, Connection, crypto::CryptoProvider, pki_types::ServerName};
use rustls_platform_verifier::Verifier;
use smol::{
    Async,
    io::{AsyncRead, AsyncWrite},
};
use std::{
    future::poll_fn,
    io::{self, IoSlice, Read, Write},
    net::{Shutdown, TcpStream},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
};

pub fn system(provider: Arc<CryptoProvider>) -> io::Result<ClientConfig> {
    let verifier = Verifier::new(provider.clone()).map_err(io::Error::other)?;
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(config)
}

pub async fn connect(url: Uri, config: Arc<ClientConfig>) -> io::Result<(Stream, Version)> {
    if url.scheme_str() != Some("https") {
        return Err(unsupported("expected HTTPS"));
    }
    let host = url.host().ok_or_else(|| invalid("missing host"))?.trim_matches(['[', ']']);
    let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
    let mut error = invalid("no addresses");
    for addr in smol::net::resolve((host, url.port_u16().unwrap_or(443))).await? {
        match Async::<TcpStream>::connect(addr).await {
            Ok(socket) => {
                let session = ClientConnection::new(config, name).map_err(io::Error::other)?;
                return Stream::handshake(socket, session.into()).await;
            }
            Err(e) => error = e,
        }
    }
    Err(error)
}

pub struct Stream {
    socket: Async<TcpStream>,
    session: Connection,
    closing: bool,
}
impl Stream {
    pub async fn handshake(socket: Async<TcpStream>, session: Connection) -> io::Result<(Self, Version)> {
        socket.get_ref().set_nodelay(true)?;
        let mut stream = Self { socket, session, closing: false };
        poll_fn(|cx| {
            loop {
                ready!(stream.flush_tls(cx))?;
                if !stream.session.is_handshaking() {
                    return Poll::Ready(Ok::<_, io::Error>(()));
                }
                if ready!(stream.receive(cx))? == 0 {
                    return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
                }
            }
        })
        .await?;
        let version = match stream.session.alpn_protocol() {
            Some(b"h2") => Version::HTTP_2,
            Some(b"http/1.1") | None => Version::HTTP_11,
            _ => return Err(unsupported("unexpected ALPN")),
        };
        Ok((stream, version))
    }
    fn flush_tls(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.session.wants_write() {
            match self.session.write_tls(&mut self.socket.get_ref()) {
                Ok(0) => return Poll::Ready(Err(io::ErrorKind::WriteZero.into())),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => ready!(self.socket.poll_writable(cx))?,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
        Poll::Ready(Ok(()))
    }
    fn receive(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        loop {
            match self.session.read_tls(&mut self.socket.get_ref()) {
                Ok(n) => {
                    self.session.process_new_packets().map_err(io::Error::other)?;
                    return Poll::Ready(Ok(n));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => ready!(self.socket.poll_readable(cx))?,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}
impl AsyncRead for Stream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut [u8]) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        loop {
            match self.session.reader().read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                result => return Poll::Ready(result),
            }
            // A blocked writer must not prevent us draining the peer's data.
            if let Poll::Ready(result) = self.flush_tls(cx) {
                result?;
            }
            ready!(self.receive(cx))?;
        }
    }
}
impl AsyncWrite for Stream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        ready!(self.flush_tls(cx))?;
        Poll::Ready(self.session.writer().write(buf))
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        ready!(self.flush_tls(cx))?;
        Poll::Ready(self.session.writer().write_vectored(bufs))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.flush_tls(cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.closing {
            self.session.send_close_notify();
            self.closing = true;
        }
        ready!(self.flush_tls(cx))?;
        Poll::Ready(self.socket.get_ref().shutdown(Shutdown::Write))
    }
}
