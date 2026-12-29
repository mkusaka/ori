//! One client per command. Credentials must never be shared across origins.
#[path = "http/cookies.rs"]
mod cookies;
#[path = "http/tunnel.rs"]
mod tunnel;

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
    Download,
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
    socks: Option<std::path::PathBuf>,
    proxy_login: Option<hyper::header::HeaderValue>,
    headers: hyper::HeaderMap,
    auth: Option<Authentication>,
    cookies: Option<Mutex<cookies::Jar>>,
    header_limit: Option<Duration>,
    resolved: Option<Uri>,
    tls: Option<super::http_settings::Tls>,
}

pub struct Authorization {
    pub value: hyper::header::HeaderValue,
    pub continues: bool,
}

struct Authentication {
    fill: fn(&[u8]) -> io::Result<Authorization>,
    finish: fn(bool) -> io::Result<()>,
    value: Mutex<Option<Authorization>>,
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

fn trace_header(outgoing: bool, first: String, headers: &hyper::HeaderMap) {
    let mut data = first.into_bytes();
    data.extend_from_slice(b"\r\n");
    for (key, value) in headers {
        let mut upper = true;
        for byte in key.as_str().bytes() {
            data.push(if upper { byte.to_ascii_uppercase() } else { byte });
            upper = byte == b'-';
        }
        data.extend_from_slice(b": ");
        // Never pass credentials to tracing, even when trace redaction is disabled.
        if value.is_sensitive()
            || matches!(
                key.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "location" | "www-authenticate"
            )
        {
            data.extend_from_slice(b"<redacted>");
        } else {
            data.extend_from_slice(value.as_bytes());
        }
        data.extend_from_slice(b"\r\n");
    }
    fori_core::trace::curl(outgoing, true, &data);
}

// Hyper unfolds each continuation with a space. Empty continuations
// must not introduce extra separators in the helper's wwwauth[] fields.
fn append_challenge(out: &mut Vec<u8>, line: &[u8]) {
    let (mut quoted, mut escaped, mut space) = (false, false, false);
    for &byte in line {
        if !quoted && matches!(byte, b' ' | b'\t') {
            space = true;
            continue;
        }
        if space {
            out.push(b' ');
            space = false;
        }
        if !escaped && byte == b'"' {
            quoted = !quoted;
        }
        escaped = quoted && !escaped && byte == b'\\';
        out.push(byte);
    }
}

// A broken CGI may both mislabel and truncate an RPC. Report framing
// damage without ever passing data of the wrong media type to the driver.
async fn bad_rpc(response: Response<Incoming>, deadline: Instant) -> io::Error {
    use smol::io::AsyncReadExt;
    let message = "not valid: unexpected smart HTTP content type";
    let Ok(body) = Body::new(response, deadline) else { return invalid(message) };
    let mut prefix = Vec::new();
    let read = async { body.take(65520).read_to_end(&mut prefix).await };
    if let Ok(n) = or(read, async {
        Timer::after(Duration::from_secs(1)).await;
        Err(io::ErrorKind::TimedOut.into())
    })
    .await
        && n > 0
        && n < 65520
    {
        if n < 4 && prefix.iter().all(u8::is_ascii_hexdigit) {
            return io::Error::other(format!("{message}; {n} bytes of length header were received"));
        }
        if let Some(header) = prefix.get(..4).and_then(|s| std::str::from_utf8(s).ok())
            && let Ok(size) = usize::from_str_radix(header, 16)
            && size > n
        {
            return io::Error::other(format!("{message}; {} bytes of body are still expected", size - n));
        }
    }
    invalid(message)
}

fn language() -> Option<String> {
    let locale = ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|v| !v.is_empty())?;
    let lang = locale.split([':', '.', '@']).next()?.replace('_', "-");
    if matches!(lang.as_str(), "" | "C" | "POSIX") || !lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some(format!("{lang}, *;q=0.9"))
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

async fn http_one(socket: impl AsyncRead + AsyncWrite + Send + Unpin + 'static) -> io::Result<Sender> {
    let (send, conn) = http1::Builder::new()
        .max_buf_size(64 * 1024)
        .allow_obsolete_multiline_headers_in_responses(true)
        .handshake(Io::new(socket))
        .await
        .map_err(io::Error::other)?;
    smol::spawn(conn).detach();
    Ok(Sender::One(send))
}

async fn socks_connect(path: &std::path::Path, url: &Uri) -> io::Result<smol::net::unix::UnixStream> {
    use smol::io::{AsyncReadExt, AsyncWriteExt};
    let host = url.host().ok_or_else(|| invalid("missing SOCKS4 destination"))?;
    let port = url.port_u16().unwrap_or(80);
    let address = smol::net::resolve((host, port))
        .await?
        .into_iter()
        .find_map(|addr| match addr {
            std::net::SocketAddr::V4(addr) => Some(addr.ip().octets()),
            _ => None,
        })
        .ok_or_else(|| unsupported("SOCKS4 requires an IPv4 destination"))?;
    let mut socket = smol::net::unix::UnixStream::connect(path).await?;
    // SOCKS4 CONNECT, local name resolution and an empty user ID.
    let [hi, lo] = port.to_be_bytes();
    let [a, b, c, d] = address;
    socket.write_all(&[4, 1, hi, lo, a, b, c, d, 0]).await?;
    let mut reply = [0; 8];
    socket.read_exact(&mut reply).await?;
    if !matches!(reply, [0, 90, ..]) {
        return Err(invalid("SOCKS4 connection refused"));
    }
    // Diagnostic expected by Git t5564 (libcurl SOCKS trace).
    fori_core::trace::curl_info("SOCKS4 request granted");
    Ok(socket)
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
            socks: None,
            proxy_login: None,
            headers: hyper::HeaderMap::new(),
            auth: None,
            cookies: None,
            header_limit: None,
            resolved: None,
            tls: None,
        }
    }
    pub fn authentication(
        mut self,
        fill: fn(&[u8]) -> io::Result<Authorization>,
        finish: fn(bool) -> io::Result<()>,
        initial: Option<Authorization>,
    ) -> Self {
        self.auth = Some(Authentication { fill, finish, value: Mutex::new(initial) });
        self
    }
    pub fn smart(mut self, service: Service, protocol: Protocol) -> Self {
        self.service = service;
        self.protocol = protocol;
        self.strict = true;
        self
    }
    pub fn cookie_file(mut self, base: &Uri, file: &std::path::Path, save: bool) -> io::Result<Self> {
        if !file.as_os_str().is_empty() {
            self.cookies = Some(Mutex::new(cookies::Jar::load(base, file, save)?));
        }
        Ok(self)
    }
    pub async fn save_cookies(&self) -> io::Result<()> {
        if let Some(jar) = &self.cookies {
            jar.lock().await.save()?;
        }
        Ok(())
    }
    pub fn post_buffer(mut self, bytes: usize) -> Self {
        self.post_buffer = bytes.max(LARGE_PACKET);
        self
    }
    pub fn proxy_login(mut self, login: hyper::header::HeaderValue) -> Self {
        self.proxy_login = Some(login);
        self
    }
    pub fn tls(mut self, policy: Option<super::http_settings::Tls>) -> Self {
        self.tls = policy;
        self
    }
    pub fn configure(mut self, base: &Uri, proxy: &[u8], headers: &[Vec<u8>]) -> io::Result<Self> {
        self.origin = Some(base.clone());
        self.socks = super::http_settings::socks_socket(proxy)?;
        if !proxy.is_empty() && self.socks.is_none() {
            let uri = Uri::try_from(proxy).map_err(|_| invalid("invalid HTTP proxy"))?;
            validate(&uri)?;
            if uri.scheme_str() != Some("http") {
                return Err(unsupported("HTTP proxy scheme"));
            }
            self.proxy = Some(uri);
        }
        for line in headers {
            let mut pair = line.splitn(2, |&c| c == b':');
            let name = hyper::header::HeaderName::from_bytes(pair.next().unwrap_or_default())
                .map_err(|_| invalid("invalid HTTP header name"))?;
            let mut value = hyper::header::HeaderValue::from_bytes(
                pair.next().ok_or_else(|| invalid("invalid HTTP header"))?.trim_ascii(),
            )
            .map_err(|_| invalid("invalid HTTP header value"))?;
            if matches!(name.as_str(), "host" | "proxy-authorization" | "content-length" | "transfer-encoding") {
                return Err(invalid("HTTP routing or framing header"));
            }
            value.set_sensitive(true);
            self.headers.append(name, value);
        }
        Ok(self)
    }
    pub fn resolve(mut self, base: &Uri, address: Option<std::net::IpAddr>) -> io::Result<Self> {
        if let Some(address) = address {
            let target = std::net::SocketAddr::new(address, base.port_u16().unwrap_or(80));
            self.resolved = Some(format!("http://{target}/").parse().map_err(io::Error::other)?);
        }
        Ok(self)
    }
    async fn open(&self, url: &Uri) -> io::Result<Sender> {
        // Substitute only the TCP destination. Host, credential scope and
        // redirect checks always see the original authority.
        let resolved = self.resolved.as_ref().filter(|_| self.origin.as_ref().is_some_and(|base| same(base, url)));
        if let Some(path) = &self.socks {
            if url.scheme_str() != Some("http") {
                return Err(unsupported("SOCKS4 is only available for plain HTTP"));
            }
            return http_one(socks_connect(path, resolved.unwrap_or(url)).await?).await;
        }
        if self.strict && url.scheme_str() == Some("https") {
            let policy = self.tls.as_ref().ok_or_else(|| unsupported("HTTPS requires TLS policy"))?;
            let origin = self.origin.as_ref().ok_or_else(|| invalid("missing HTTP origin"))?;
            return http_one(
                tunnel::open(url, origin, policy, resolved, self.proxy.as_ref(), self.proxy_login.as_ref()).await?,
            )
            .await;
        }
        let (socket, version) = (self.connect)(self.proxy.as_ref().or(resolved).unwrap_or(url).clone()).await?;
        match version {
            Version::HTTP_2 => {
                let (send, conn) = http2::handshake(Spawn, Io::new(socket)).await.map_err(io::Error::other)?;
                smol::spawn(conn).detach();
                Ok(Sender::Two(send))
            }
            Version::HTTP_11 => http_one(socket).await,
            _ => Err(unsupported("HTTP version")),
        }
    }
    pub fn header_timeout(mut self, limit: Option<Duration>) -> Self {
        self.header_limit = limit;
        self
    }
    async fn once(&self, url: &Uri, op: &Operation, fresh: bool) -> io::Result<Response<Incoming>> {
        let transfer = self.exchange(url, op, fresh);
        if let Some(limit) = self.header_limit {
            or(transfer, async {
                Timer::after(limit).await;
                Err(io::ErrorKind::TimedOut.into())
            })
            .await
        } else {
            transfer.await
        }
    }
    async fn exchange(&self, url: &Uri, op: &Operation, fresh: bool) -> io::Result<Response<Incoming>> {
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
        let mut builder = Request::builder();
        if matches!(op, Operation::Discovery) {
            builder = builder.header("accept", "*/*");
        }
        builder = builder.header("accept-encoding", "gzip");
        let bytes = match op {
            Operation::Discovery | Operation::Download => Bytes::new(),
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
        if let Some(lang) = language() {
            builder = builder.header("accept-language", lang);
        }
        if matches!(op, Operation::Discovery) {
            builder = builder.header("pragma", "no-cache");
        }
        builder = match self.protocol {
            Protocol::V0 => builder,
            Protocol::V1 => builder.header("git-protocol", "version=1"),
            Protocol::V2 => builder.header("git-protocol", "version=2"),
        };
        let forward = self.proxy.is_some() && url.scheme_str() == Some("http");
        if forward && let Some(value) = &self.proxy_login {
            builder = builder.header("proxy-authorization", value);
        }
        if self.origin.as_ref().is_some_and(|base| same(base, url)) {
            if let Some(auth) = &self.auth
                && let Some(value) = auth.value.lock().await.as_ref()
            {
                builder = builder.header("authorization", &value.value);
            }
            if let Some(cookies) = &self.cookies {
                let value = cookies.lock().await.header(url)?;
                if !value.is_empty() {
                    builder = builder.header("cookie", value);
                }
            }
            for (key, value) in &self.headers {
                builder = builder.header(key, value);
            }
        }
        if matches!(op, Operation::Rpc(_))
            && builder.headers_ref().is_some_and(|h| !h.contains_key("transfer-encoding"))
        {
            builder = builder.header("content-length", bytes.len());
        }
        let body = Full::new(bytes.clone());
        match sender {
            Sender::One(tx) => {
                let request = builder
                    .header(HOST, url.authority().ok_or_else(|| invalid("missing authority"))?.as_str())
                    .uri(if forward {
                        url.clone()
                    } else {
                        url.path_and_query().map_or("/", |p| p.as_str()).parse().map_err(io::Error::other)?
                    })
                    .body(body)
                    .map_err(io::Error::other)?;
                tx.ready().await.map_err(io::Error::other)?;
                if self.strict {
                    trace_header(true, format!("{} {} HTTP/1.1", request.method(), request.uri()), request.headers());
                    for part in bytes.chunks(16384) {
                        fori_core::trace::curl(true, false, part);
                    }
                }
                let response = tx.send_request(request).await.map_err(io::Error::other)?;
                if self.strict {
                    trace_header(false, format!("{:?} {}", response.version(), response.status()), response.headers());
                }
                Ok(response)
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
                let mut retry = !matches!(op, Operation::Rpc(_));
                let mut approving = if !matches!(op, Operation::Rpc(_))
                    && let Some(auth) = &self.auth
                {
                    auth.value.lock().await.is_some()
                } else {
                    false
                };
                for _ in 0..=20 {
                    let response = match self.once(&url, &op, false).await {
                        // A reset during GET can be retried once. A malformed
                        // response is final, even if a second GET might work.
                        Err(e)
                            if retry
                                && e.get_ref()
                                    .and_then(|e| e.downcast_ref::<hyper::Error>())
                                    .is_some_and(|error| !error.is_parse()) =>
                        {
                            retry = false;
                            self.once(&url, &op, true).await?
                        }
                        other => other?,
                    };
                    if let Some(cookies) = &self.cookies
                        && self.origin.as_ref().is_some_and(|base| same(base, &url))
                    {
                        let mut jar = cookies.lock().await;
                        for value in response.headers().get_all("set-cookie") {
                            if let Ok(line) = value.to_str() {
                                jar.set(&url, line);
                            }
                        }
                    }
                    if response.status().as_u16() == 401
                        && let Some(auth) = &self.auth
                        && self.origin.as_ref().is_some_and(|origin| same(origin, &url))
                        && !self.headers.contains_key("authorization")
                    {
                        let mut value = auth.value.lock().await;
                        if value.as_ref().is_some_and(|old| !old.continues) {
                            (auth.finish)(false)?;
                            // Git remote-curl.c: authentication failure prefix, without the URL.
                            return Err(io::Error::other("Authentication failed"));
                        }
                        let mut challenge = Vec::new();
                        let mut supported = false;
                        for line in response.headers().get_all("www-authenticate") {
                            let line = line.as_bytes().trim_ascii();
                            supported |= line.split(u8::is_ascii_whitespace).next().is_some_and(|scheme| {
                                !scheme.is_empty()
                                    && ![b"digest".as_slice(), b"negotiate", b"ntlm"]
                                        .iter()
                                        .any(|name| scheme.eq_ignore_ascii_case(name))
                            });
                            if !challenge.is_empty() {
                                challenge.push(b'\n');
                            }
                            append_challenge(&mut challenge, line);
                        }
                        if !supported || challenge.len() > 65536 {
                            return Err(unsupported("unsupported or oversized HTTP challenge"));
                        }
                        let path = url.path().rsplit_once('/').map_or("", |(base, _)| base);
                        let base = match op {
                            Operation::Discovery => path.strip_suffix("/info").unwrap_or(path),
                            Operation::Download => url.path(),
                            Operation::Rpc(_) => path,
                        };
                        let request = [base.as_bytes(), b"\0", &challenge].concat();
                        if request.len() > 65536 {
                            return Err(invalid("oversized HTTP challenge"));
                        }
                        *value = Some((auth.fill)(&request)?);
                        drop(value);
                        approving = true;
                        *self.active.lock().await = None;
                        continue;
                    }
                    if response.status().is_success() {
                        if self.strict && !matches!(op, Operation::Download) {
                            let suffix = if matches!(op, Operation::Discovery) { "advertisement" } else { "result" };
                            let media = response
                                .headers()
                                .get(CONTENT_TYPE)
                                .and_then(|v| v.to_str().ok())
                                .and_then(|v| v.split(';').next())
                                .unwrap_or_default()
                                .trim();
                            if !media.eq_ignore_ascii_case(&self.service.media(suffix)) {
                                if matches!(op, Operation::Rpc(_)) {
                                    return Err(bad_rpc(response, deadline).await);
                                }
                                return Err(invalid("not valid: unexpected smart HTTP content type"));
                            }
                        }
                        let body = Body::new(response, deadline)?;
                        if approving
                            && let Some(auth) = &self.auth
                            && self.origin.as_ref().is_some_and(|origin| same(origin, &url))
                        {
                            (auth.finish)(true)?;
                        }
                        return Ok((url, body));
                    }
                    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308)
                        || self.follow == Follow::Never
                        || (self.follow == Follow::Initial && matches!(op, Operation::Rpc(_)))
                    {
                        return Err(io::Error::other(format!(
                            // Git http.c: HTTP status diagnostic.
                            "The requested URL returned error: {}",
                            response.status().as_u16()
                        )));
                    }
                    let location = response
                        .headers()
                        .get(LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| invalid("missing redirect target"))?;
                    let target = redirect(&url, location)?;
                    if self.strict && self.tls.is_none() && target.scheme_str() != Some("http") {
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
