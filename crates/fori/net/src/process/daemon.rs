//! Direct git:// streams use the same stateful packet session as a proxy.
use super::{Family, Upload};
use smol::{
    block_on,
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use std::io::{self, Read, Write};

struct Socket(TcpStream);

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        block_on(self.0.read(buf))
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        block_on(self.0.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        block_on(self.0.flush())
    }
}

impl Upload {
    pub(crate) fn daemon(host: &str, port: u16, family: Option<Family>, verbose: bool) -> io::Result<Self> {
        if verbose {
            eprint!("Looking up {host} ... ");
        }
        // Like connect.c:git_tcp_connect_sock, try each address in resolver
        // order and leave the timeout of each connect to the kernel.
        let addresses = block_on(smol::net::resolve((host, port)))
            .map_err(|e| io::Error::other(format!("unable to look up {host} (port {port}) ({e})")))?;
        if verbose {
            eprintln!("done.\nConnecting to {host} (port {port}) ...");
        }
        let mut errors = String::new();
        for addr in addresses {
            match family {
                Some(Family::V4) if !addr.is_ipv4() => continue,
                Some(Family::V6) if !addr.is_ipv6() => continue,
                _ => (),
            }
            match block_on(TcpStream::connect(addr)) {
                Ok(socket) => {
                    if verbose {
                        eprintln!("{} done.", addr.ip());
                    }
                    return Ok(Self {
                        input: Box::new(Socket(socket.clone())),
                        output: Box::new(Socket(socket)),
                        child: None,
                        flush_echo: false,
                    });
                }
                Err(e) => errors.push_str(&format!("\n{addr}: {e}")),
            }
        }
        if errors.is_empty() {
            return Err(io::Error::other(format!(
                "unable to look up {host} (port {port}) for requested address family"
            )));
        }
        Err(io::Error::other(format!("unable to connect to {host}:{errors}")))
    }
}
