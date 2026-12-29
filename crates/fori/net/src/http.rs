//! One client per command. Credentials must never be shared across origins.
#[derive(Clone, Copy)]
pub enum Protocol {
    V0,
    V1,
    V2,
}
pub use super::body::Body;
use super::{
    invalid,
    runtime::{Io, Spawn},
    unsupported,
};
use http_body_util::Full;
use hyper::{
    Request, Response, Uri, Version,
    body::{Bytes, Incoming},
    client::conn::{http1, http2},
    header::{CONTENT_TYPE, HOST, LOCATION},
};
use smol::{
    Timer,
    future::or,
    io::{AsyncRead, AsyncWrite},
    lock::Mutex,
};
use std::{
    io,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq)]
pub enum Follow {
    Never,
    Initial,
    Always,
}
#[derive(Clone)]
pub enum Operation {
    Discovery,
    Rpc(Bytes),
}

pub struct Client<C> {
    connect: C,
    active: Mutex<Option<(Uri, Sender)>>,
    follow: Follow,
    service: Service,
    protocol: Protocol,
    strict: bool,
    post_buffer: usize,
    origin: Option<Uri>,
    proxy: Option<Uri>,
    headers: hyper::HeaderMap,
}

const LARGE_PACKET: usize = 65520;

fn gzip(input: &[u8]) -> io::Result<Bytes> {
    use zlib_rs::{Deflate, DeflateFlush, Status};
    let mut compressor = Deflate::new(9, false, 15);
    let mut result = vec![31, 139, 8, 0, 0, 0, 0, 0, 2, 3];
    let mut block = [0; 32768];
    let bad = || invalid("HTTP request compression failed");
    loop {
        let before = compressor.total_out();
        let start = usize::try_from(compressor.total_in()).map_err(|_| bad())?;
        let status = compressor
            .compress(input.get(start..).ok_or_else(bad)?, &mut block, DeflateFlush::Finish)
            .map_err(|_| bad())?;
        let n = usize::try_from(compressor.total_out().saturating_sub(before)).map_err(|_| bad())?;
        result.extend_from_slice(block.get(..n).ok_or_else(bad)?);
        if status == Status::StreamEnd {
            break;
        }
        if n == 0 {
            return Err(bad());
        }
    }
    result.extend_from_slice(&zlib_rs::crc32::crc32(0, input).to_le_bytes());
    result.extend_from_slice(&u32::try_from(input.len()).map_err(|_| bad())?.to_le_bytes());
    Ok(result.into())
}

#[derive(Clone, Copy)]
pub enum Service {
    Upload,
    Receive,
}
impl Service {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Upload => "git-upload-pack",
            Self::Receive => "git-receive-pack",
        }
    }

    fn media(self, suffix: &str) -> String {
        format!("application/x-{}-{suffix}", self.name())
    }
}
type Data = Full<Bytes>;
enum Sender {
    One(http1::SendRequest<Data>),
    Two(http2::SendRequest<Data>),
}

fn same(a: &Uri, b: &Uri) -> bool {
    a.scheme() == b.scheme() && a.authority() == b.authority()
}
fn validate(url: &Uri) -> io::Result<()> {
    if !matches!(url.scheme_str(), Some("http" | "https")) || url.authority().is_none_or(|a| a.as_str().contains('@')) {
        return Err(unsupported("expected HTTP(S) URI without userinfo"));
    }
    Ok(())
}
fn redirect(base: &Uri, location: &str) -> io::Result<Uri> {
    let location = location.split('#').next().unwrap_or_default();
    let uri = if location.starts_with("//") {
        format!("{}:{location}", base.scheme_str().ok_or_else(|| invalid("scheme"))?)
    } else if location.split('/').next().is_some_and(|s| s.contains(':')) && !location.starts_with('?') {
        location.to_owned()
    } else {
        let path = if location.starts_with('/') {
            location.to_owned()
        } else if location.starts_with('?') {
            format!("{}{location}", base.path())
        } else {
            format!("{}/{location}", base.path().rsplit_once('/').map_or("", |(p, _)| p))
        };
        let mut parts = base.clone().into_parts();
        let (path, query) = path.split_once('?').map_or((path.as_str(), None), |(p, q)| (p, Some(q)));
        let mut segments = Vec::new();
        for part in path.split('/').skip(1) {
            match part {
                "." => {}
                ".." => {
                    segments.pop();
                }
                other => segments.push(other),
            }
        }
        if path.ends_with("/.") || path.ends_with("/..") {
            segments.push("");
        }
        let mut target = format!("/{}", segments.join("/"));
        if let Some(q) = query {
            target.push('?');
            target.push_str(q);
        }
        parts.path_and_query = Some(target.parse().map_err(io::Error::other)?);
        Uri::from_parts(parts).map_err(io::Error::other)?.to_string()
    };
    let target = uri.parse().map_err(io::Error::other)?;
    validate(&target)?;
    if base.scheme_str() == Some("https") && target.scheme_str() != Some("https") {
        return Err(unsupported("TLS downgrade"));
    }
    Ok(target)
}

impl<C, F, T> Client<C>
where
    C: Fn(Uri) -> F,
    F: Future<Output = io::Result<(T, Version)>>,
    T: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    pub fn new(connect: C, follow: Follow) -> Self {
        Self {
            connect,
            active: Mutex::new(None),
            follow,
            service: Service::Upload,
            protocol: Protocol::V2,
            strict: false,
            post_buffer: 16 * LARGE_PACKET,
            origin: None,
            proxy: None,
            headers: hyper::HeaderMap::new(),
        }
    }
    pub fn smart(mut self, service: Service, protocol: Protocol) -> Self {
        self.service = service;
        self.protocol = protocol;
        self.strict = true;
        self
    }
    pub fn post_buffer(mut self, bytes: usize) -> Self {
        self.post_buffer = bytes.max(LARGE_PACKET);
        self
    }
    pub fn configure(mut self, base: &Uri, proxy: &[u8], headers: &[Vec<u8>]) -> io::Result<Self> {
        self.origin = Some(base.clone());
        if !proxy.is_empty() {
            let uri = Uri::try_from(proxy).map_err(|_| invalid("invalid HTTP proxy"))?;
            validate(&uri)?;
            self.proxy = Some(uri);
        }
        for line in headers {
            let mut pair = line.splitn(2, |&c| c == b':');
            let name = hyper::header::HeaderName::from_bytes(pair.next().unwrap_or_default())
                .map_err(|_| invalid("invalid HTTP header name"))?;
            let value = hyper::header::HeaderValue::from_bytes(
                pair.next().ok_or_else(|| invalid("invalid HTTP header"))?.trim_ascii(),
            )
            .map_err(|_| invalid("invalid HTTP header value"))?;
            self.headers.append(name, value);
        }
        Ok(self)
    }
    async fn open(&self, url: &Uri) -> io::Result<Sender> {
        let (socket, version) = (self.connect)(self.proxy.as_ref().unwrap_or(url).clone()).await?;
        let io = Io::new(socket);
        match version {
            Version::HTTP_2 => {
                let (send, conn) = http2::handshake(Spawn, io).await.map_err(io::Error::other)?;
                smol::spawn(conn).detach();
                Ok(Sender::Two(send))
            }
            Version::HTTP_11 => {
                let (send, conn) = http1::handshake(io).await.map_err(io::Error::other)?;
                smol::spawn(conn).detach();
                Ok(Sender::One(send))
            }
            _ => Err(unsupported("HTTP version")),
        }
    }
    async fn once(&self, url: &Uri, op: &Operation, fresh: bool) -> io::Result<Response<Incoming>> {
        let mut active = self.active.lock().await;
        if fresh
            || !active.as_ref().is_some_and(|(old, sender)| {
                same(old, url)
                    && match sender {
                        Sender::One(tx) => !tx.is_closed(),
                        Sender::Two(tx) => !tx.is_closed(),
                    }
            })
        {
            *active = Some((url.clone(), self.open(url).await?));
        }
        let (_, sender) = active.as_mut().ok_or_else(|| invalid("no HTTP connection"))?;
        let mut builder = Request::builder().header("accept-encoding", "gzip").header("pragma", "no-cache");
        builder = match self.protocol {
            Protocol::V0 => builder,
            Protocol::V1 => builder.header("git-protocol", "version=1"),
            Protocol::V2 => builder.header("git-protocol", "version=2"),
        };
        let bytes = match op {
            Operation::Discovery => Bytes::new(),
            Operation::Rpc(bytes) => {
                builder = builder
                    .method("POST")
                    .header(CONTENT_TYPE, self.service.media("request"))
                    .header("accept", self.service.media("result"));
                if self.strict && bytes.len().saturating_add(LARGE_PACKET) > self.post_buffer {
                    if matches!(sender, Sender::One(_)) {
                        builder = builder.header("transfer-encoding", "chunked");
                    }
                    bytes.clone()
                } else if self.strict && matches!(self.service, Service::Upload) && bytes.len() > 1024 {
                    builder = builder.header("content-encoding", "gzip");
                    gzip(bytes)?
                } else {
                    bytes.clone()
                }
            }
        };
        if self.origin.as_ref().is_some_and(|base| same(base, url)) {
            for (key, value) in &self.headers {
                builder = builder.header(key, value);
            }
        }
        let body = Full::new(bytes);
        match sender {
            Sender::One(tx) => {
                let request = builder
                    .header(HOST, url.authority().ok_or_else(|| invalid("missing authority"))?.as_str())
                    .uri(if self.proxy.is_some() {
                        url.clone()
                    } else {
                        url.path_and_query().map_or("/", |p| p.as_str()).parse().map_err(io::Error::other)?
                    })
                    .body(body)
                    .map_err(io::Error::other)?;
                tx.ready().await.map_err(io::Error::other)?;
                tx.send_request(request).await.map_err(io::Error::other)
            }
            Sender::Two(tx) => {
                let mut tx = tx.clone();
                drop(active);
                let req = builder.uri(url).version(Version::HTTP_2).body(body).map_err(io::Error::other)?;
                tx.ready().await.map_err(io::Error::other)?;
                tx.send_request(req).await.map_err(io::Error::other)
            }
        }
    }
    /// Only a redirect that preserves the entire service suffix can rebase the RPC.
    pub async fn discover(&self, base: &Uri, limit: Duration) -> io::Result<(Uri, Body)> {
        let suffix = format!("/info/refs?service={}", self.service.name());
        if base.query().is_some() {
            return Err(unsupported("query on repository base"));
        }
        let asked = format!("{}{suffix}", base.to_string().trim_end_matches('/')).parse().map_err(io::Error::other)?;
        let (effective, body) = self.request(asked, Operation::Discovery, limit).await?;
        let effective = effective.to_string();
        let new_base =
            effective.strip_suffix(&suffix).ok_or_else(|| invalid("cannot update repository base from redirect"))?;
        let rpc = format!("{new_base}/{}", self.service.name()).parse().map_err(io::Error::other)?;
        Ok((rpc, body))
    }
    /// The deadline includes connection setup, redirects and reading the last frame.
    pub async fn request(&self, mut url: Uri, op: Operation, limit: Duration) -> io::Result<(Uri, Body)> {
        validate(&url)?;
        let deadline = Instant::now().checked_add(limit).ok_or_else(|| invalid("timeout"))?;
        or(
            async {
                Timer::at(deadline).await;
                Err(io::ErrorKind::TimedOut.into())
            },
            async {
                let mut retry = matches!(op, Operation::Discovery);
                for _ in 0..=20 {
                    let response = match self.once(&url, &op, false).await {
                        Err(e) if retry && e.get_ref().is_some_and(|e| e.is::<hyper::Error>()) => {
                            retry = false;
                            self.once(&url, &op, true).await?
                        }
                        other => other?,
                    };
                    if response.status().is_success() {
                        if self.strict {
                            let suffix = match op {
                                Operation::Discovery => "advertisement",
                                Operation::Rpc(_) => "result",
                            };
                            let media = response
                                .headers()
                                .get(CONTENT_TYPE)
                                .and_then(|v| v.to_str().ok())
                                .and_then(|v| v.split(';').next())
                                .unwrap_or_default()
                                .trim();
                            if !media.eq_ignore_ascii_case(&self.service.media(suffix)) {
                                return Err(invalid("unexpected smart HTTP content type"));
                            }
                        }
                        return Ok((url, Body::new(response, deadline)?));
                    }
                    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308)
                        || self.follow == Follow::Never
                        || (self.follow == Follow::Initial && !matches!(op, Operation::Discovery))
                    {
                        return Err(io::Error::other(response.status().to_string()));
                    }
                    let location = response
                        .headers()
                        .get(LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| invalid("missing redirect target"))?;
                    let target = redirect(&url, location)?;
                    if self.strict && target.scheme_str() != Some("http") {
                        return Err(unsupported("HTTPS redirect requires TLS"));
                    }
                    if !same(&url, &target) && matches!(op, Operation::Rpc(_)) {
                        return Err(unsupported("cross-origin RPC redirect"));
                    }
                    url = target;
                    if response.version() != Version::HTTP_2 {
                        *self.active.lock().await = None;
                    }
                }
                Err(invalid("too many redirects"))
            },
        )
        .await
    }
}

pub async fn plain(url: Uri) -> io::Result<(smol::net::TcpStream, Version)> {
    if url.scheme_str() != Some("http") {
        return Err(unsupported("TLS connector required"));
    }
    let host = url.host().ok_or_else(|| invalid("missing host"))?.trim_matches(['[', ']']);
    let stream = smol::net::TcpStream::connect((host, url.port_u16().unwrap_or(80))).await?;
    stream.set_nodelay(true)?;
    Ok((stream, Version::HTTP_11))
}
