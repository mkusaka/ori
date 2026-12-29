#![forbid(unsafe_code)]
mod config;
mod socks;
use rustls::pki_types::ServerName;
use smol::{
    Async,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    net::IpAddr,
    os::unix::ffi::OsStrExt,
    path::Path,
};

fn invalid() -> io::Error {
    io::Error::other("invalid TLS parameters")
}

fn field(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0; 4];
    input.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > 65536 {
        return Err(invalid());
    }
    let mut value = vec![0; len];
    input.read_exact(&mut value)?;
    Ok(value)
}

async fn tunnel(socket: &mut TcpStream, host: &str, port: u16, login: &[u8]) -> io::Result<()> {
    let authority = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n").into_bytes();
    if !login.is_empty() {
        request.extend_from_slice(b"Proxy-Authorization: ");
        request.extend_from_slice(login);
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"\r\n");
    socket.write_all(&request).await?;
    let mut bytes = Vec::new();
    let mut buf = [0; 2048];
    while bytes.len() < 65536 {
        let n = socket.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        if bytes.ends_with(b"\r\n\r\n") {
            let mut headers = [httparse::EMPTY_HEADER; 128];
            let mut response = httparse::Response::new(&mut headers);
            if response.parse(&bytes) == Ok(httparse::Status::Complete(bytes.len()))
                && matches!(response.code, Some(200..=299))
            {
                return Ok(());
            }
            break;
        }
    }
    Err(io::Error::other("HTTP CONNECT failed"))
}

async fn relay(mut from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin) -> io::Result<()> {
    let mut buf = [0; 16384];
    loop {
        let n = from.read(&mut buf).await?;
        if n == 0 {
            return to.close().await;
        }
        to.write_all(&buf[..n]).await?;
        to.flush().await?;
    }
}

async fn run() -> io::Result<()> {
    let mut input = File::from(rustix::io::dup(io::stdin())?);
    let mut header = [0; 6];
    input.read_exact(&mut header)?;
    let socks = &header[..4] == b"TLS2";
    if !socks && &header[..4] != b"TLS1" || header[4] > 3 {
        return Err(invalid());
    }
    let paths = [field(&mut input)?, field(&mut input)?, field(&mut input)?, field(&mut input)?];
    let mut config =
        config::client(header[4] & 1 != 0, header[5], paths.each_ref().map(|p| Path::new(OsStr::from_bytes(p))))
            .map_err(|_| io::Error::other("invalid TLS trust or client identity"))?;
    let mut text = || String::from_utf8(field(&mut input)?).map_err(|_| invalid());
    if header[4] & 2 != 0 {
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    }
    let host = text()?;
    let name = ServerName::try_from(host.clone()).map_err(|_| invalid())?;
    let port = text()?.parse::<u16>().map_err(|_| invalid())?;
    let address = text()?;
    let proxy = field(&mut input)?;
    let login = field(&mut input)?;
    if login.iter().any(u8::is_ascii_control) {
        return Err(invalid());
    }
    if socks {
        let path = Path::new(OsStr::from_bytes(&proxy));
        if !path.is_absolute() || !login.is_empty() {
            return Err(invalid());
        }
        let dest = if address.is_empty() { &host } else { &address };
        let socket = socks::connect(path, dest, port).await?;
        return serve(input, socket, config, name).await;
    }
    let socket = if !proxy.is_empty() {
        let mut socket = TcpStream::connect(std::str::from_utf8(&proxy).map_err(|_| invalid())?).await?;
        tunnel(&mut socket, &host, port, &login).await?;
        socket
    } else if address.is_empty() {
        TcpStream::connect((host.as_str(), port)).await?
    } else {
        TcpStream::connect((address.parse::<IpAddr>().map_err(|_| invalid())?, port)).await?
    };
    socket.set_nodelay(true)?;
    serve(input, socket, config, name).await
}

async fn serve(
    input: File,
    socket: impl AsyncRead + AsyncWrite + Unpin,
    config: rustls::ClientConfig,
    name: ServerName<'static>,
) -> io::Result<()> {
    let stream = futures_rustls::TlsConnector::from(std::sync::Arc::new(config))
        .connect(name, socket)
        .await
        .map_err(|_| io::Error::other("TLS handshake failed"))?;
    let protocol = match stream.get_ref().1.alpn_protocol() {
        Some(b"h2") => 2,
        None | Some(b"http/1.1") => 0,
        _ => return Err(invalid()),
    };
    let (read, write) = smol::io::split(stream);
    let mut output = Async::new(File::from(rustix::io::dup(io::stdout())?))?;
    output.write_all(&[protocol]).await?;
    smol::future::or(relay(Async::new(input)?, write), relay(read, output)).await
}

fn main() -> io::Result<()> {
    smol::block_on(run())
}
