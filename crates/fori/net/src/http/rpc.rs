//! Each POST is a complete stateless exchange. Never send a terminating
//! flush as another request when the caller closes the session.
use crate::http::{Body, Client, Follow, Operation, Protocol, Service, plain};
use crate::{
    invalid,
    packet::{Packet, Reader},
    unsupported,
};
use hyper::{Uri, body::Bytes};
use smol::{block_on, io::AsyncReadExt, net::TcpStream};
use std::{
    io::{self, Cursor, Read},
    pin::Pin,
    time::Duration,
};

const LIMIT: Duration = Duration::from_secs(3600);
type Connect = fn(Uri) -> Pin<Box<dyn Future<Output = io::Result<(TcpStream, hyper::Version)>> + Send>>;

pub struct Rpc {
    client: Client<Connect>,
    target: Uri,
    prefix: Cursor<Vec<u8>>,
    body: Body,
}

fn preamble(body: impl Read, service: Service) -> io::Result<Vec<u8>> {
    let mut reader = Reader::new(body);
    let mut prefix = Vec::new();
    let Packet::Data(line) = reader.read()? else { return Err(invalid("missing HTTP service")) };
    let text = line.strip_suffix(b"\n").unwrap_or(line);
    if text == b"version 2" && matches!(service, Service::Upload) {
        Packet::Data(line).encode(&mut prefix)?;
    } else if text.strip_prefix(b"# service=") == Some(service.name().as_bytes()) {
        for _ in 0..64 {
            match reader.read()? {
                Packet::Flush => return Ok(prefix),
                Packet::Data(_) => continue,
                _ => return Err(invalid("invalid HTTP service header")),
            }
        }
        return Err(invalid("too many HTTP service headers"));
    } else {
        return Err(invalid("wrong HTTP service"));
    }
    Ok(prefix)
}

struct Blocking<'a>(&'a mut Body);
impl Read for Blocking<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        block_on(self.0.read(out))
    }
}

impl Rpc {
    pub fn discover(
        url: &str,
        service: Service,
        version: Protocol,
        follow: Follow,
        settings: crate::http_settings::Settings,
    ) -> io::Result<Self> {
        let base: Uri = url.parse().map_err(|_| invalid("invalid HTTP URL"))?;
        if base.scheme_str() != Some("http") {
            return Err(unsupported("only plain HTTP is available"));
        }
        let connect: Connect = |uri| Box::pin(plain(uri));
        let client = Client::new(connect, follow)
            .smart(service, version)
            .post_buffer(usize::try_from(settings.post_buffer).unwrap_or(usize::MAX))
            .configure(&base, &settings.proxy, &settings.headers)?;
        let (target, mut body) = block_on(client.discover(&base, LIMIT))?;
        let prefix = Cursor::new(preamble(Blocking(&mut body), service)?);
        Ok(Self { client, target, prefix, body })
    }

    pub fn end_response(&mut self) -> io::Result<()> {
        if self.read(&mut [0])? != 0 {
            return Err(invalid("trailing data after HTTP response"));
        }
        Ok(())
    }

    pub fn exchange(&mut self, request: Vec<u8>) -> io::Result<()> {
        self.end_response()?;
        let op = Operation::Rpc(Bytes::from(request));
        let (_, body) = block_on(self.client.request(self.target.clone(), op, LIMIT))?;
        self.body = body;
        Ok(())
    }
}

impl Read for Rpc {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = Read::read(&mut self.prefix, out)?;
        if n != 0 {
            return Ok(n);
        }
        Blocking(&mut self.body).read(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_service_before_decoding_refs() -> io::Result<()> {
        let upload = b"001e# service=git-upload-pack\n0000";
        assert!(preamble(upload.as_slice(), Service::Upload)?.is_empty());
        assert!(preamble(upload.as_slice(), Service::Receive).is_err());
        let v2 = b"000eversion 2\n";
        assert_eq!(preamble(v2.as_slice(), Service::Upload)?, v2);
        assert!(preamble(v2.as_slice(), Service::Receive).is_err());
        assert!(preamble(b"0000".as_slice(), Service::Upload).is_err());
        Ok(())
    }
}
