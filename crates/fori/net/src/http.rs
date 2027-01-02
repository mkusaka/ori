//! One client per command. Credentials must never be shared across origins.
#[path = "http/cookies.rs"]
mod cookies;
#[path = "http/retry.rs"]
mod retry;
#[path = "../tls/src/socks.rs"]
mod socks;
#[cfg(test)]
#[path = "http/stale.rs"]
mod stale;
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
    http_settings::IpFamily,
    invalid,
    runtime::{Io, Spawn},
    unsupported,
};
use http_body_util::{BodyExt, Full, StreamBody};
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
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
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
    Pack(std::sync::Arc<std::fs::File>, u64),
}

impl Operation {
    pub(crate) fn rpc(&self) -> bool {
        matches!(self, Self::Rpc(_) | Self::Pack(..))
    }

    fn probe(&self) -> bool {
        matches!(self, Self::Rpc(bytes) if bytes.as_ref() == b"0000")
    }
}

type RetryTrace = fn(Option<u64>, Duration) -> io::Result<()>;

pub struct Client<C> {
    connect: C,
    active: Mutex<Option<(Uri, Sender, bool)>>,
    follow: Follow,
    pub(crate) retry: super::http_settings::Retry,
    pub(crate) retry_trace: Option<RetryTrace>,
    pub(crate) original_only: bool,
    pub(crate) bypassed: bool,
    pub(crate) upgrade_proxy: bool,
    service: Service,
    protocol: Protocol,
    strict: bool,
    post_buffer: usize,
    pub(crate) verbose_read: bool,
    family: IpFamily,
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
// The connection window bounds queued response data across all streams.
const H2_RECEIVE_WINDOW: u32 = 32 << 20;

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
    Archive,
}
impl Service {
    // Upload-archive has no advertisement. Git probes upload-pack for v2 instead.
    pub(crate) fn discovery(self) -> Self {
        match self {
            Self::Archive => Self::Upload,
            other => other,
        }
    }
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Upload => "git-upload-pack",
            Self::Receive => "git-receive-pack",
            Self::Archive => "git-upload-archive",
        }
    }

    fn media(self, suffix: &str) -> String {
        format!("application/x-{}-{suffix}", self.name())
    }
}
type Data = http_body_util::combinators::UnsyncBoxBody<Bytes, io::Error>;

fn pack_body(file: std::sync::Arc<std::fs::File>, size: u64) -> Data {
    use std::os::unix::fs::FileExt;
    let frames = smol::stream::try_unfold((file, 0), move |(file, offset)| async move {
        if offset == size {
            return Ok(None);
        }
        smol::unblock(move || {
            let mut data = vec![0; (size - offset).min(64 * 1024) as usize];
            file.read_exact_at(&mut data, offset)?;
            let next = offset + data.len() as u64;
            Ok(Some((hyper::body::Frame::data(Bytes::from(data)), (file, next))))
        })
        .await
    });
    StreamBody::new(frames).boxed_unsync()
}
enum Sender {
    One(http1::SendRequest<Data>, Option<Arc<AtomicBool>>),
    Two(http2::SendRequest<Data>),
}

fn status_line<T>(response: &Response<T>) -> String {
    let status = response.status();
    if response.version() == Version::HTTP_2 {
        return format!("HTTP/2 {status}");
    }
    if let Some(phrase) = response.extensions().get::<hyper::ext::ReasonPhrase>() {
        return format!("{:?} {} {}", response.version(), status.as_u16(), String::from_utf8_lossy(phrase.as_bytes()));
    }
    format!("{:?} {status}", response.version())
}

fn trace_header(outgoing: bool, first: String, headers: &hyper::HeaderMap) {
    fori_core::trace::curl(outgoing, true, &redacted_headers(first, headers));
}

fn trace_response(response: &Response<Incoming>, authenticated: bool) {
    if authenticated {
        // Even the reason phrase and arbitrary response headers can echo a login.
        trace_header(false, format!("{:?} {}", response.version(), response.status()), &hyper::HeaderMap::new());
    } else {
        trace_header(false, status_line(response), response.headers());
    }
}

fn redacted_headers(first: String, headers: &hyper::HeaderMap) -> Vec<u8> {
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
        if matches!(key.as_str(), "authorization" | "proxy-authorization")
            && value.as_bytes().get(..6).is_some_and(|scheme| scheme.eq_ignore_ascii_case(b"basic "))
        {
            data.extend_from_slice(b"Basic <redacted>");
        } else if key == "cookie" && !value.as_bytes().contains(&b'"') {
            for (i, pair) in value.as_bytes().split(|&b| b == b';').enumerate() {
                if i != 0 {
                    data.extend_from_slice(b"; ");
                }
                if let Some(end) = pair.iter().position(|&b| b == b'=') {
                    let name = pair[..end].trim_ascii();
                    if !name.is_empty() && name.iter().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(b)) {
                        data.extend_from_slice(name);
                        data.push(b'=');
                    }
                }
                data.extend_from_slice(b"<redacted>");
            }
        } else if value.is_sensitive()
            || matches!(
                key.as_str(),
                "authorization"
                    | "proxy-authorization"
                    | "cookie"
                    | "set-cookie"
                    | "location"
                    | "www-authenticate"
                    | "proxy-authenticate"
                    | "authentication-info"
                    | "proxy-authentication-info"
            )
        {
            data.extend_from_slice(b"<redacted>");
        } else {
            data.extend_from_slice(value.as_bytes());
        }
        data.extend_from_slice(b"\r\n");
    }
    data
}

#[test]
fn trace_cookie_names_only() -> io::Result<()> {
    let request =
        Request::builder().header("cookie", "Foo=example; Bar=; invalid").body(()).map_err(io::Error::other)?;
    let trace = redacted_headers(String::new(), request.headers());
    assert_eq!(trace, b"\r\nCookie: Foo=<redacted>; Bar=<redacted>; <redacted>\r\n");
    Ok(())
}

#[test]
fn trace_status_and_basic_scheme() -> io::Result<()> {
    let mut response = Response::builder()
        .status(500)
        .header("proxy-authorization", "Basic example")
        .header("authorization", "Bearer example")
        .body(())
        .map_err(io::Error::other)?;
    response.extensions_mut().insert(hyper::ext::ReasonPhrase::from_static(b"Intentional Breakage"));
    let trace = redacted_headers(status_line(&response), response.headers());
    let trace = String::from_utf8(trace).map_err(io::Error::other)?;
    assert!(trace.starts_with("HTTP/1.1 500 Intentional Breakage\r\n"));
    assert!(trace.contains("Proxy-Authorization: Basic <redacted>"));
    assert!(!trace.contains("example"));
    Ok(())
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

fn plain_text(media: &str, bytes: &[u8]) -> Option<String> {
    let mut parts = media.split(';');
    if !parts.next()?.trim().eq_ignore_ascii_case("text/plain") {
        return None;
    }
    let charset = parts
        .filter_map(|part| part.split_once('='))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("charset"))
        .map_or("iso-8859-1", |(_, value)| value.trim().trim_matches('"'));
    let text = match charset.to_ascii_lowercase().as_str() {
        "iso-8859-1" => bytes.iter().copied().map(char::from).collect(),
        "utf-8" | "us-ascii" => std::str::from_utf8(bytes).ok()?.to_owned(),
        "utf-16" | "utf-16le" | "utf-16be" if bytes.len().is_multiple_of(2) => {
            let little = bytes.starts_with(&[255, 254]) || charset.eq_ignore_ascii_case("utf-16le");
            let units = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&b| if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) });
            char::decode_utf16(units).collect::<Result<String, _>>().ok()?
        }
        _ => return None,
    };
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty()
        || text.contains('@')
        || text.replace("\r\n", "\n").chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return None;
    }
    Some(text.lines().take(32).map(|s| format!("remote: {s}")).collect::<Vec<_>>().join("\n"))
}

// For authenticated denials accept only short, literal ASCII prose. Check the
// wire token and both fields, including separately encoded or unpadded echoes.
fn safe_denial(bytes: &[u8], header: &[u8]) -> bool {
    use super::http_settings::{basic, basic_fields};
    if bytes.len() > 1024 || !bytes.iter().all(|b| b.is_ascii_alphanumeric() || b" .,!:;-\r\n".contains(b)) {
        return false;
    }
    let Some(fields) = basic_fields(header) else { return false };
    let mut parts = fields.splitn(2, |&b| b == b':');
    let (Some(user), Some(password)) = (parts.next(), parts.next()) else { return false };
    let absent =
        |needle: &[u8]| !needle.is_empty() && !bytes.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle));
    [user, password, &fields].iter().all(|field| {
        let Ok(encoded) = basic(field) else { return false };
        let Some(token) = encoded.strip_prefix(b"Basic ") else { return false };
        absent(field) && absent(token.split(|&b| b == b'=').next().unwrap_or_default())
    })
}

async fn show_error(response: Response<Incoming>, deadline: Instant, auth: Option<&Authorization>) {
    use smol::io::AsyncReadExt;
    let Some(media) = response.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(str::to_owned) else {
        return;
    };
    let Ok(body) = Body::new(response, deadline) else { return };
    let mut bytes = Vec::new();
    if let Ok(n) = or(async { body.take(65537).read_to_end(&mut bytes).await }, async {
        Timer::after(Duration::from_secs(1)).await;
        Err(io::ErrorKind::TimedOut.into())
    })
    .await
        && n <= 65536
        && let Some(message) = plain_text(&media, &bytes)
        && auth.is_none_or(|a| safe_denial(&bytes, a.value.as_bytes()) && message.is_ascii())
    {
        eprintln!("{message}");
    }
}

#[test]
fn plain_http_errors() {
    assert_eq!(plain_text("text/plain; x=y ;charset=utf-16; z=w", &[255, 254, 65, 0]), Some("remote: A".to_owned()));
    assert_eq!(plain_text("text/plain", &[233]), Some("remote: é".to_owned()));
    assert_eq!(plain_text("text/html", b"hidden"), None);
    assert_eq!(plain_text("text/plain", b"\x1b[2J"), None);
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

#[test]
fn language_preferences() {
    assert_eq!(language_tags("ko_KR.UTF-8").as_deref(), Some("ko-KR, *;q=0.9"));
    assert_eq!(language_tags("fr_CA:fr@euro::en").as_deref(), Some("fr-CA, fr;q=0.9, en;q=0.8, *;q=0.7"));
    assert!(language_tags("a:b:c:d:e:f:g:h:i:j").is_some_and(|s| s.ends_with("j;q=0.91, *;q=0.90")));
}

fn language() -> Option<String> {
    let (name, locale) = ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()).map(|v| (name, v)))?;
    if name != "LANGUAGE" && matches!(locale.as_str(), "C" | "POSIX") {
        return None;
    }
    language_tags(&locale)
}

// Git http.c:write_accept_language reserves the last quality value for '*'.
fn language_tags(locale: &str) -> Option<String> {
    let tags: Vec<_> = locale
        .split(':')
        .map(|s| s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or_default())
        .filter(|s| !s.is_empty())
        .take(999)
        .collect();
    if tags.is_empty() {
        return None;
    }
    let (max, width) = match tags.len() {
        1..=9 => (10, 1),
        10..=99 => (100, 2),
        _ => (1000, 3),
    };
    let mut out = String::new();
    for (i, tag) in tags.into_iter().chain(["*"]).enumerate() {
        let previous = out.len();
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&tag.replace('_', "-"));
        if i > 0 {
            out.push_str(&format!(";q=0.{:0width$}", max - i));
        }
        if out.len() + "Accept-Language: ".len() > 4000 {
            out.truncate(previous);
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn persistent(version: Version, headers: &hyper::HeaderMap) -> bool {
    let mut keep = version == Version::HTTP_11;
    for value in headers.get_all("connection") {
        for token in value.as_bytes().split(|&b| b == b',').map(<[u8]>::trim_ascii) {
            if token.eq_ignore_ascii_case(b"close") {
                return false;
            }
            keep |= token.eq_ignore_ascii_case(b"keep-alive");
        }
    }
    keep
}

#[test]
fn connection_close_precedes_sender_shutdown() {
    let mut headers = hyper::HeaderMap::new();
    assert!(persistent(Version::HTTP_11, &headers));
    assert!(!persistent(Version::HTTP_10, &headers));
    headers.append("connection", hyper::header::HeaderValue::from_static("keep-alive"));
    assert!(persistent(Version::HTTP_10, &headers));
    headers.append("connection", hyper::header::HeaderValue::from_static("other, ClOsE , keep-alive"));
    assert!(!persistent(Version::HTTP_11, &headers));
    assert!(!persistent(Version::HTTP_10, &headers));
}

#[test]
fn empty_probe_retires_closing_connection() -> io::Result<()> {
    use smol::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    smol::block_on(async {
        let listener = smol::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/git-receive-pack", listener.local_addr()?).parse().map_err(io::Error::other)?;
        let peer = async {
            let (socket, _) = listener.accept().await?;
            let mut input = BufReader::new(socket);
            loop {
                let mut line = String::new();
                assert_ne!(input.read_line(&mut line).await?, 0);
                if line == "\r\n" {
                    break;
                }
            }
            let mut probe = [0; 4];
            input.read_exact(&mut probe).await?;
            assert_eq!(&probe, b"0000");
            input.get_mut().write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").await?;
            Ok::<_, io::Error>(input)
        };
        let client = Client::new(plain, Follow::Never);
        let probe = Operation::Rpc(Bytes::from_static(b"0000"));
        let (_socket, response) = smol::future::try_zip(peer, client.exchange(&url, &probe, false)).await?;
        assert!(response.status().is_success());
        assert!(client.active.lock().await.is_none());
        Ok(())
    })
}

#[test]
fn h2_advertises_bounded_bulk_receive_credit() -> io::Result<()> {
    use smol::{
        io::AsyncReadExt,
        net::{TcpListener, TcpStream},
    };
    smol::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let url = format!("http://{addr}/").parse().map_err(io::Error::other)?;
        let client = Client::new(|_| async { Ok((TcpStream::connect(addr).await?, Version::HTTP_2)) }, Follow::Never);
        let peer = async {
            let (mut socket, _) = listener.accept().await?;
            let mut preface = [0; 24];
            socket.read_exact(&mut preface).await?;
            assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
            let mut stream = None;
            let mut connection = None;
            for _ in 0..2 {
                let mut header = [0; 9];
                socket.read_exact(&mut header).await?;
                let length = u32::from_be_bytes([0, header[0], header[1], header[2]]) as usize;
                assert_eq!(&header[5..], &[0; 4]);
                assert!(length <= 128);
                let mut data = vec![0; length];
                socket.read_exact(&mut data).await?;
                match header[3] {
                    4 => {
                        stream = data.as_chunks::<6>().0.iter().find_map(|entry| {
                            (entry[..2] == [0, 4]).then(|| u32::from_be_bytes([entry[2], entry[3], entry[4], entry[5]]))
                        })
                    }
                    8 => connection = <[u8; 4]>::try_from(data.as_slice()).ok().map(u32::from_be_bytes),
                    _ => return Err(invalid("unexpected initial HTTP/2 frame")),
                }
            }
            assert_eq!(stream, Some(32 << 20));
            assert_eq!(connection, Some((32 << 20) - 65535));
            Ok(())
        };
        or(peer, async {
            client.request(url, Operation::Download, Duration::from_secs(5)).await?;
            Err(invalid("unexpected HTTP response"))
        })
        .await
    })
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

async fn http_one(
    socket: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    closed: Option<Arc<AtomicBool>>,
) -> io::Result<Sender> {
    let (send, conn) = http1::Builder::new()
        .max_buf_size(64 * 1024)
        .allow_obsolete_multiline_headers_in_responses(true)
        .handshake(Io::new(socket))
        .await
        .map_err(io::Error::other)?;
    smol::spawn(conn).detach();
    Ok(Sender::One(send, closed))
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
            retry: Default::default(),
            retry_trace: None,
            original_only: false,
            bypassed: false,
            upgrade_proxy: false,
            service: Service::Upload,
            protocol: Protocol::V2,
            strict: false,
            post_buffer: 16 * LARGE_PACKET,
            verbose_read: false,
            family: IpFamily::All,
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
    pub(crate) fn custom_authorization(&self) -> bool {
        self.headers.contains_key("authorization")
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
            match Uri::try_from(proxy) {
                Ok(uri) => {
                    validate(&uri)?;
                    if uri.scheme_str() != Some("http") {
                        return Err(unsupported("HTTP proxy scheme"));
                    }
                    self.proxy = Some(uri);
                }
                // A malformed fallback is unavailable, not a reason to reject the direct origin.
                Err(_) if self.bypassed => self.proxy = None,
                Err(_) => return Err(invalid("invalid HTTP proxy")),
            }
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
    /// Restrict DNS answers at the TCP hop without changing the request authority.
    pub fn set_family(&mut self, family: IpFamily) {
        if self.family != family {
            // A list may have left a reusable connection on the other family.
            *self.active.get_mut() = None;
            self.family = family;
        }
    }

    fn bypass_redirect(&self, url: &Uri) -> bool {
        self.upgrade_proxy && url.scheme_str() == Some("http")
            || url.host().is_some_and(super::http_settings::Target::bypass_host)
    }

    async fn open(&self, url: &Uri, proxy: Option<&Uri>) -> io::Result<Sender> {
        // Substitute only the TCP destination. Host, credential scope and
        // redirect checks always see the original authority.
        let resolved = self.resolved.as_ref().filter(|_| self.origin.as_ref().is_some_and(|base| same(base, url)));
        if self.socks.is_some() && self.family == IpFamily::V6 {
            return Err(unsupported("IPv6 over SOCKS4"));
        }
        if let Some(path) = &self.socks
            && url.scheme_str() == Some("http")
        {
            let host = resolved.unwrap_or(url).host().ok_or_else(|| invalid("missing SOCKS4 destination"))?;
            let socket = socks::connect(path, host, url.port_u16().unwrap_or(80)).await?;
            fori_core::trace::curl_info("SOCKS4 request granted");
            return http_one(socket, None).await;
        }
        if self.strict && url.scheme_str() == Some("https") {
            let policy = self.tls.as_ref().ok_or_else(|| unsupported("HTTPS requires TLS policy"))?;
            let origin = self.origin.as_ref().ok_or_else(|| invalid("missing HTTP origin"))?;
            let (socket, version) = tunnel::open(
                url,
                origin,
                (policy, self.family),
                resolved,
                proxy,
                proxy.and(self.proxy_login.as_ref()),
                self.socks.as_deref(),
            )
            .await?;
            if version == Version::HTTP_11 {
                return socket.http_one().await;
            }
            return Self::handshake(socket, version).await;
        }
        if self.family != IpFamily::All && url.scheme_str() == Some("http") {
            let hop = proxy.unwrap_or(url);
            let host = hop.host().ok_or_else(|| invalid("missing host"))?.trim_matches(['[', ']']);
            let address = if proxy.is_none() {
                resolved
                    .and_then(Uri::host)
                    .map(|s| s.trim_matches(['[', ']']).parse().map_err(io::Error::other))
                    .transpose()?
            } else {
                None
            };
            let addresses = self.family.resolve(host, hop.port_u16().unwrap_or(80), address).await?;
            let mut last = invalid("no matching HTTP address");
            for addr in addresses {
                let target = format!("http://{addr}/").parse().map_err(io::Error::other)?;
                match (self.connect)(target).await {
                    Ok((socket, version)) => return Self::handshake(socket, version).await,
                    Err(error) => last = error,
                }
            }
            return Err(last);
        }
        let (socket, version) = (self.connect)(proxy.or(resolved).unwrap_or(url).clone()).await?;
        Self::handshake(socket, version).await
    }
    async fn handshake(
        socket: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
        version: Version,
    ) -> io::Result<Sender> {
        match version {
            Version::HTTP_2 => {
                let (send, conn) = http2::Builder::new(Spawn)
                    .initial_connection_window_size(H2_RECEIVE_WINDOW)
                    .initial_stream_window_size(H2_RECEIVE_WINDOW)
                    .handshake(Io::new(socket))
                    .await
                    .map_err(io::Error::other)?;
                smol::spawn(conn).detach();
                Ok(Sender::Two(send))
            }
            Version::HTTP_11 => http_one(socket, None).await,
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
    pub(crate) fn needs_probe(&self, op: &Operation) -> bool {
        let length = match op {
            Operation::Rpc(bytes) if !op.probe() => bytes.len() as u64,
            Operation::Pack(_, size) => *size,
            _ => return false,
        };
        self.strict && length.saturating_add(LARGE_PACKET as u64) > self.post_buffer as u64
    }
    async fn exchange(&self, url: &Uri, op: &Operation, fresh: bool) -> io::Result<Response<Incoming>> {
        if let Some(response) = self.attempt(url, op, fresh).await? {
            return Ok(response);
        }
        // Rebuild for the newly negotiated protocol, within the original header deadline.
        self.attempt(url, op, true).await?.ok_or_else(|| invalid("fresh HTTP connection closed"))
    }

    // None means a cached HTTP/1 connection closed before Hyper took the request.
    async fn attempt(&self, url: &Uri, op: &Operation, fresh: bool) -> io::Result<Option<Response<Incoming>>> {
        let mut active = self.active.lock().await;
        let reused = !fresh
            && active.as_ref().is_some_and(|(old, sender, _)| {
                same(old, url)
                    && match sender {
                        Sender::One(tx, closed) => {
                            !tx.is_closed() && !closed.as_ref().is_some_and(|v| v.load(Ordering::Relaxed))
                        }
                        Sender::Two(tx) => !tx.is_closed(),
                    }
            });
        if !reused {
            // Keep the forward request form and proxy credentials bound to the actual connection.
            let proxy = self.proxy.as_ref().filter(|_| {
                if self.origin.as_ref().is_none_or(|origin| same(origin, url)) {
                    !self.bypassed
                } else {
                    !self.bypass_redirect(url)
                }
            });
            let forward = proxy.is_some() && url.scheme_str() == Some("http");
            *active = Some((url.clone(), self.open(url, proxy).await?, forward));
        }
        let (_, sender, forward) = active.as_mut().ok_or_else(|| invalid("no HTTP connection"))?;
        let forward = *forward;
        let mut builder = Request::builder();
        let original = self.origin.as_ref().is_some_and(|base| same(base, url));
        let custom = |name: &str| original && self.headers.contains_key(name);
        if original {
            if !self.custom_authorization()
                && let Some(auth) = &self.auth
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
            // A name followed by a colon suppresses curl defaults without sending a blank field.
            for (key, value) in &self.headers {
                if !value.is_empty() {
                    builder = builder.header(key, value);
                }
            }
        }
        if matches!(op, Operation::Discovery) && !custom("accept") {
            builder = builder.header("accept", "*/*");
        }
        if !custom("accept-encoding") {
            builder = builder.header("accept-encoding", "gzip");
        }
        if op.rpc() {
            builder = builder
                .method("POST")
                .header(CONTENT_TYPE, self.service.media("request"))
                .header("accept", self.service.media("result"));
        }
        let bytes = match op {
            Operation::Discovery | Operation::Download => Bytes::new(),
            Operation::Pack(..) => {
                if !matches!(self.service, Service::Receive) {
                    return Err(invalid("unexpected receive pack"));
                }
                if matches!(sender, Sender::One(..)) && self.needs_probe(op) {
                    builder = builder.header("transfer-encoding", "chunked");
                }
                Bytes::new()
            }
            Operation::Rpc(bytes) => {
                let service = self.service.name();
                let length = bytes.len();
                let report = self.verbose_read && !fresh;
                if self.needs_probe(op) {
                    if report {
                        eprintln!("POST {service} (chunked)");
                    }
                    if matches!(sender, Sender::One(..)) {
                        builder = builder.header("transfer-encoding", "chunked");
                    }
                    bytes.clone()
                } else if self.strict && !matches!(self.service, Service::Receive) && bytes.len() > 1024 {
                    builder = builder.header("content-encoding", "gzip");
                    let compressed = gzip(bytes)?;
                    if report {
                        eprintln!("POST {service} (gzip {length} to {} bytes)", compressed.len());
                    }
                    compressed
                } else {
                    if report {
                        eprintln!("POST {service} ({length} bytes)");
                    }
                    bytes.clone()
                }
            }
        };
        if !custom("accept-language")
            && let Some(lang) = language()
        {
            builder = builder.header("accept-language", lang);
        }
        if matches!(op, Operation::Discovery) {
            builder = builder.header("pragma", "no-cache");
        }
        builder = match if op.probe() { Protocol::V0 } else { self.protocol } {
            Protocol::V0 => builder,
            Protocol::V1 => builder.header("git-protocol", "version=1"),
            Protocol::V2 => builder.header("git-protocol", "version=2"),
        };
        if forward && let Some(value) = &self.proxy_login {
            builder = builder.header("proxy-authorization", value);
        }
        let (length, body) = match op {
            Operation::Pack(file, size) => (*size, pack_body(file.clone(), *size)),
            _ => (bytes.len() as u64, Full::new(bytes).map_err(|never| match never {}).boxed_unsync()),
        };
        let authenticated = builder.headers_ref().is_some_and(|h| h.contains_key("authorization"));
        if op.rpc() && builder.headers_ref().is_some_and(|h| !h.contains_key("transfer-encoding")) {
            builder = builder.header("content-length", length);
        }
        match sender {
            Sender::One(tx, closed) => {
                let request = builder
                    .header(HOST, url.authority().ok_or_else(|| invalid("missing authority"))?.as_str())
                    .uri(if forward {
                        url.clone()
                    } else {
                        url.path_and_query().map_or("/", |p| p.as_str()).parse().map_err(io::Error::other)?
                    })
                    .body(body)
                    .map_err(io::Error::other)?;
                let recover = reused && op.rpc();
                if let Err(error) = tx.ready().await {
                    if recover {
                        *active = None;
                        return Ok(None);
                    }
                    return Err(io::Error::other(error));
                }
                // The TLS worker may have closed its output while we waited for readiness.
                if closed.as_ref().is_some_and(|v| v.load(Ordering::Relaxed)) {
                    *active = None;
                    if reused {
                        return Ok(None);
                    }
                    return Err(invalid("TLS transport closed before request"));
                }
                if self.strict {
                    trace_header(true, format!("{} {} HTTP/1.1", request.method(), request.uri()), request.headers());
                    if length != 0 {
                        fori_core::trace::curl(true, false, b"<redacted>");
                    }
                }
                let keep = persistent(request.version(), request.headers());
                let response = match tx.try_send_request(request).await {
                    Ok(response) => response,
                    Err(mut error) => {
                        *active = None;
                        // Cancellation alone is ambiguous. A returned request proves no serialization.
                        if recover && error.take_message().is_some() {
                            return Ok(None);
                        }
                        return Err(io::Error::other(error.into_error()));
                    }
                };
                // An empty probe can complete before Hyper marks its sender closed. Never replay the update.
                if !keep || !persistent(response.version(), response.headers()) {
                    *active = None;
                }
                if self.strict {
                    trace_response(&response, authenticated);
                }
                Ok(Some(response))
            }
            Sender::Two(tx) => {
                let mut tx = tx.clone();
                drop(active);
                let req = builder.uri(url).version(Version::HTTP_2).body(body).map_err(io::Error::other)?;
                tx.ready().await.map_err(io::Error::other)?;
                if self.strict {
                    // Only the protocol's discovery query is safe to include in a trace.
                    let target = match url.query() {
                        Some("service=git-upload-pack" | "service=git-receive-pack") => {
                            url.path_and_query().map_or(url.path(), |p| p.as_str())
                        }
                        _ => url.path(),
                    };
                    trace_header(true, format!("{} {target} HTTP/2", req.method()), req.headers());
                    if length != 0 {
                        fori_core::trace::curl(true, false, b"<redacted>");
                    }
                }
                let response = tx.send_request(req).await.map_err(io::Error::other)?;
                if self.strict {
                    trace_response(&response, authenticated);
                }
                Ok(Some(response))
            }
        }
    }
    // Consume small error entities before reusing a persistent connection.
    async fn discard(&self, response: Response<Incoming>) {
        let drain = async {
            let mut body = response.into_body();
            let mut remaining = 65536usize;
            while let Some(frame) = body.frame().await {
                let Ok(frame) = frame else { return false };
                if let Some(bytes) = frame.data_ref() {
                    let Some(left) = remaining.checked_sub(bytes.len()) else { return false };
                    remaining = left;
                }
            }
            true
        };
        if !or(drain, async {
            Timer::after(Duration::from_secs(1)).await;
            false
        })
        .await
        {
            *self.active.lock().await = None;
        }
    }
    /// Only a redirect that preserves the entire service suffix can rebase the RPC.
    pub async fn discover(&self, base: &Uri, limit: Duration) -> io::Result<(Uri, Body)> {
        let suffix = format!("/info/refs?service={}", self.service.discovery().name());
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
                let mut retry = !op.rpc();
                let mut approving = if !op.rpc()
                    && let Some(auth) = &self.auth
                {
                    auth.value.lock().await.is_some()
                } else {
                    false
                };
                let push = op.rpc() && matches!(self.service, Service::Receive);
                let mut attempts = 0;
                let mut hops = 0;
                let mut multiple_logins = false;
                while hops <= 20 {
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
                    let status = response.status().as_u16();
                    let retryable = !push && self.retry.allows(status);
                    let header = response
                        .headers()
                        .get_all("retry-after")
                        .iter()
                        .next_back()
                        .and_then(|v| v.to_str().ok())
                        .and_then(retry::retry_after);
                    if retryable && let Some(delay) = retry::delay(&self.retry, attempts, header) {
                        // Probe and payload share 64 controls, including up to 21 auth rounds each.
                        if attempts < 8
                            && let Some(trace) = self.retry_trace
                        {
                            trace(header, delay)?;
                        }
                        attempts += 1;
                        self.discard(response).await;
                        if !delay.is_zero() {
                            let reason =
                                if status == 429 { "rate limited".to_owned() } else { format!("HTTP {status}") };
                            eprintln!("warning: {reason}, waiting {} seconds before retry", delay.as_secs());
                            Timer::after(delay).await;
                        }
                        continue;
                    }
                    // A buffered request can be sent with credentials after a 401.
                    // Never resend a streaming push or retry an ambiguous I/O failure.
                    if (!push || !self.needs_probe(&op))
                        && status == 401
                        && let Some(auth) = &self.auth
                        && self.origin.as_ref().is_some_and(|origin| same(origin, &url))
                        && !self.custom_authorization()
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
                            Operation::Rpc(_) | Operation::Pack(..) => path,
                        };
                        let request = [base.as_bytes(), b"\0", &challenge].concat();
                        if request.len() > 65536 {
                            return Err(invalid("oversized HTTP challenge"));
                        }
                        multiple_logins |= value.is_some();
                        *value = Some((auth.fill)(&request)?);
                        drop(value);
                        approving = true;
                        hops += 1;
                        self.discard(response).await;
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
                            let service = if op.rpc() { self.service } else { self.service.discovery() };
                            if !media.eq_ignore_ascii_case(&service.media(suffix)) {
                                if op.rpc() {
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
                    if push
                        || !matches!(status, 301 | 302 | 303 | 307 | 308)
                        || self.follow == Follow::Never
                        || (self.follow == Follow::Initial && op.rpc())
                    {
                        if matches!(op, Operation::Discovery)
                            && status >= 400
                            && !matches!(status, 401 | 407)
                            && (!approving || status == 403 && !multiple_logins)
                            && self.headers.is_empty()
                            && self.cookies.is_none()
                            && self.proxy_login.is_none()
                        {
                            if let Some(auth) = &self.auth {
                                show_error(response, deadline, auth.value.lock().await.as_ref()).await;
                            } else {
                                show_error(response, deadline, None).await;
                            }
                        }
                        return Err(io::Error::other(if op.rpc() {
                            format!("RPC failed; HTTP {status}")
                        } else if hops != 0
                            && matches!(op, Operation::Discovery)
                            && let Some(base) = &self.origin
                        {
                            format!("unable to access '{base}': The requested URL returned error: {status}")
                        } else if retryable && status == 429 {
                            "rate limited (HTTP 429)".to_owned()
                        } else {
                            format!("The requested URL returned error: {status}")
                        }));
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
                    if !same(&url, &target) && self.origin.as_ref().is_some_and(|origin| same(origin, &target)) {
                        return Err(invalid("cross-origin redirect back to original host"));
                    }
                    if !same(&url, &target) && op.rpc() {
                        return Err(unsupported("cross-origin RPC redirect"));
                    }
                    // Only an available HTTP proxy can switch routes. SOCKS stays fixed.
                    if !same(&url, &target)
                        && (self.bypassed && self.proxy.is_none() || self.socks.is_some())
                        && self.bypass_redirect(&target) != self.bypassed
                    {
                        return Err(unsupported("redirect changes HTTP proxy bypass policy"));
                    }
                    if self.original_only && self.origin.as_ref().is_some_and(|base| base.scheme() == target.scheme()) {
                        return Err(invalid("redirect to user-only protocol denied"));
                    }
                    hops += 1;
                    self.discard(response).await;
                    url = target;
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
    super::http_settings::keepalive::configure(&stream);
    Ok((stream, Version::HTTP_11))
}
