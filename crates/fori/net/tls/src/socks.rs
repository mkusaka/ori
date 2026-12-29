//! SOCKS4 over a local Unix socket, with local IPv4 resolution.
use smol::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::unix::UnixStream,
};
use std::{io, path::Path};

pub(super) async fn connect(path: &Path, host: &str, port: u16) -> io::Result<UnixStream> {
    let ip = smol::net::resolve((host, port))
        .await?
        .into_iter()
        .find_map(|addr| match addr {
            std::net::SocketAddr::V4(v4) => Some(v4.ip().octets()),
            _ => None,
        })
        .ok_or_else(|| io::Error::other("SOCKS4 requires an IPv4 destination"))?;
    let mut socket = UnixStream::connect(path).await?;
    let [hi, lo] = port.to_be_bytes();
    let [a, b, c, d] = ip;
    socket.write_all(&[4, 1, hi, lo, a, b, c, d, 0]).await?;
    let mut reply = [0; 8];
    socket.read_exact(&mut reply).await?;
    if !matches!(reply, [0, 90, ..]) {
        return Err(io::Error::other("SOCKS4 connection refused"));
    }
    Ok(socket)
}
