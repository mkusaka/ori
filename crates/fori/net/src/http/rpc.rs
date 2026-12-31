//! Each POST is a complete stateless exchange. Never send a terminating
//! flush as another request when the caller closes the session.
use crate::http::{Body, Client, Follow, Operation, Protocol, Service, plain};
use crate::{
    http_frames::{Entity, Frames},
    invalid,
    packet::{Packet, Reader},
    unsupported,
};
use hyper::{Uri, body::Bytes};
use smol::{block_on, io::AsyncReadExt, net::TcpStream};
use std::{
    io::{self, Cursor, Read, Write},
    os::unix::ffi::OsStrExt,
    pin::Pin,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(3600);
type Connect = fn(Uri) -> Pin<Box<dyn Future<Output = io::Result<(TcpStream, hyper::Version)>> + Send>>;

pub struct Rpc {
    client: Client<Connect>,
    target: Uri,
    prefix: Cursor<Vec<u8>>,
    body: Body,
    speed: Option<Speed>,
}

struct Speed {
    window: Duration,
    threshold: u64,
    start: Instant,
    bytes: u64,
}
impl Speed {
    fn reset(&mut self) {
        self.start = Instant::now();
        self.bytes = 0;
    }
    async fn read(&mut self, body: &mut Body, out: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.start.elapsed() >= self.window {
                if self.bytes < self.threshold {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                self.reset();
            }
            let until = self.start.checked_add(self.window).ok_or_else(|| invalid("invalid HTTP speed window"))?;
            if let Some(n) = smol::future::or(async { Some(body.read(out).await) }, async {
                smol::Timer::at(until).await;
                None
            })
            .await
            {
                let n = n?;
                self.bytes = self.bytes.saturating_add(n as u64);
                return Ok(n);
            }
        }
    }
}

fn preamble(body: impl Read, service: Service) -> io::Result<Vec<u8>> {
    let mut reader = Reader::new(body);
    let mut prefix = Vec::new();
    let Packet::Data(line) = reader.read()? else { return Err(invalid("missing HTTP service")) };
    let text = line.strip_suffix(b"\n").unwrap_or(line);
    if let Some(error) = text.strip_prefix(b"ERR ") {
        let message: String =
            String::from_utf8_lossy(error).chars().map(|c| if c.is_control() { '?' } else { c }).collect();
        // Git pkt-line.c: ERR diagnostic.
        return Err(io::Error::other(format!("remote error: {message}")));
    }
    if text == b"version 2" && matches!(service, Service::Upload) {
        // The helper consumes this preamble before handing the stream to
        // the protocol driver, which traces its own view independently.
        if let Ok(target) = std::env::var("GIT_TRACE_PACKET")
            && !matches!(target.as_str(), "" | "0" | "false" | "off" | "no")
        {
            // Git pkt-line.c: packet_trace prefix and identity width.
            let record = format!("packet: {:>12}< {}\n", "git", String::from_utf8_lossy(text));
            let _ = fori_core::trace::target::publish(&target, "", 0, &[record]);
        }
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

fn authorization(out: &[u8]) -> io::Result<hyper::header::HeaderValue> {
    if !out.contains(&b' ') {
        return Err(invalid("invalid HTTP credential type"));
    }
    let mut value = hyper::header::HeaderValue::from_bytes(out).map_err(|_| invalid("invalid credentials"))?;
    value.set_sensitive(true);
    Ok(value)
}

fn fill(challenge: &[u8]) -> io::Result<crate::http::Authorization> {
    let mut output = io::stdout().lock();
    output.write_all(&[1])?;
    let mut request = Frames(output);
    request.write_all(challenge)?;
    request.end()?;
    let mut data = Vec::new();
    Entity::new(io::stdin().lock()).take(65537).read_to_end(&mut data)?;
    if data.len() > 65536 {
        return Err(invalid("oversized HTTP credentials"));
    }
    let next = data.strip_prefix(&[0]);
    let value = authorization(next.unwrap_or(&data))?;
    Ok(crate::http::Authorization { value, continues: next.is_some() })
}

fn retry_trace(header: Option<u64>, delay: Duration) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(&[4])?;
    out.write_all(&header.unwrap_or(u64::MAX).to_be_bytes())?;
    out.write_all(&delay.as_secs().to_be_bytes())?;
    out.flush()
}

fn confirm(accepted: bool) -> io::Result<()> {
    let mut output = io::stdout().lock();
    output.write_all(&[if accepted { 2 } else { 3 }])?;
    output.flush()
}

struct Blocking<'a>(&'a mut Body, &'a mut Option<Speed>);
impl Read for Blocking<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = match self.1 {
            Some(speed) => block_on(speed.read(self.0, out))?,
            None => block_on(self.0.read(out))?,
        };
        // Raw chunks can split a promisor token or URI across reads, before packet redaction.
        if n != 0 {
            fori_core::trace::curl(false, false, b"<redacted>");
        }
        Ok(n)
    }
}

impl Rpc {
    pub fn discover(
        url: &str,
        service: Option<Service>,
        version: Protocol,
        follow: Follow,
        settings: crate::http_settings::Settings,
    ) -> io::Result<Self> {
        let base: Uri = url.parse().map_err(|_| invalid("invalid HTTP URL"))?;
        if base.scheme_str() != Some("http") && !(base.scheme_str() == Some("https") && settings.tls.is_some()) {
            return Err(unsupported("expected HTTP or HTTPS with TLS policy"));
        }
        let connect: Connect = |uri| Box::pin(plain(uri));
        let mut speed = (settings.speed > 0 && settings.seconds > 0).then(|| Speed {
            window: Duration::from_secs(settings.seconds),
            threshold: settings.speed.saturating_mul(settings.seconds),
            start: Instant::now(),
            bytes: 0,
        });
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(&settings.cookie_file));
        let mut client = Client::new(connect, follow)
            .cookie_file(&base, path, settings.save_cookies)?
            .header_timeout(speed.as_ref().map(|s| s.window))
            .smart(service.unwrap_or(Service::Upload), version)
            .post_buffer(usize::try_from(settings.post_buffer).unwrap_or(usize::MAX))
            .tls(settings.tls)
            .resolve(&base, settings.resolve)?;
        client.bypassed = settings.bypassed;
        client.upgrade_proxy = settings.upgrade_proxy;
        client = client.configure(&base, &settings.proxy, &settings.headers)?;
        // An explicit Authorization field, even a suppression, owns the entire exchange.
        if !client.custom_authorization() {
            let initial = settings.proactive.map(|basic| fill(if basic { b"Basic" } else { b"" })).transpose()?;
            client = client.authentication(fill, confirm, initial);
        }
        client.set_family(settings.family);
        client.retry = settings.retry;
        client.retry_trace = Some(retry_trace);
        client.original_only = settings.original_only;
        let client = if settings.proxy_login.is_empty() {
            client
        } else {
            client.proxy_login(authorization(&settings.proxy_login)?)
        };
        let (target, body, prefix) = match service {
            Some(service) => {
                let (target, mut body) = block_on(client.discover(&base, LIMIT))?;
                if let Some(speed) = &mut speed {
                    speed.reset();
                }
                let prefix = Cursor::new(preamble(Blocking(&mut body, &mut speed), service.discovery())?);
                (target, body, prefix)
            }
            None => {
                let (target, body) = block_on(client.request(base, Operation::Download, LIMIT))?;
                (target, body, Cursor::default())
            }
        };
        Ok(Self { client, target, prefix, body, speed })
    }

    pub fn set_family(&mut self, family: crate::http_settings::IpFamily) {
        self.client.set_family(family);
    }

    /// Archive uses the same discovery, effective repository and authenticated client.
    pub fn into_archive(mut self) -> io::Result<Self> {
        let target = self.target.to_string();
        let base = target.strip_suffix("/git-upload-pack").ok_or_else(|| invalid("expected upload discovery"))?;
        self.target = format!("{base}/git-upload-archive").parse().map_err(io::Error::other)?;
        self.client = self.client.smart(Service::Archive, Protocol::V2);
        Ok(self)
    }

    pub fn finish(self) -> io::Result<()> {
        block_on(self.client.save_cookies())
    }

    pub fn end_response(&mut self) -> io::Result<()> {
        if self.read(&mut [0])? != 0 {
            return Err(invalid("trailing data after HTTP response"));
        }
        Ok(())
    }

    pub fn exchange(&mut self, op: Operation, verbose_read: bool) -> io::Result<()> {
        self.end_response()?;
        let probe = match &op {
            Operation::Rpc(bytes) => self.client.needs_probe(bytes),
            Operation::Pack(..) => true,
            _ => return Err(invalid("expected HTTP RPC")),
        };
        if probe {
            // Git remote-curl.c:probe_rpc authenticates a flush, never a push body.
            self.client.verbose_read = false;
            let probe = Operation::Rpc(Bytes::from_static(b"0000"));
            let (_, mut body) = block_on(self.client.request(self.target.clone(), probe, LIMIT))?;
            if let Some(speed) = &mut self.speed {
                speed.reset();
            }
            if io::copy(&mut Blocking(&mut body, &mut self.speed).take(65537), &mut io::sink())? > 65536 {
                return Err(invalid("oversized HTTP probe response"));
            }
        }
        self.client.verbose_read = verbose_read;
        let (_, body) = block_on(self.client.request(self.target.clone(), op, LIMIT))?;
        if let Some(speed) = &mut self.speed {
            speed.reset();
        }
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
        Blocking(&mut self.body, &mut self.speed).read(out)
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
