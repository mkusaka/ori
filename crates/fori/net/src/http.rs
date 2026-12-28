//! One client per command. Credentials must never be shared across origins.
pub use crate::body::Body;
use crate::{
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
        Self { connect, active: Mutex::new(None), follow }
    }
    async fn open(&self, url: &Uri) -> io::Result<Sender> {
        let (socket, version) = (self.connect)(url.clone()).await?;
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
        let mut builder = Request::builder().header("git-protocol", "version=2").header("accept-encoding", "gzip");
        let bytes = match op {
            Operation::Discovery => Bytes::new(),
            Operation::Rpc(bytes) => {
                builder = builder
                    .method("POST")
                    .header(CONTENT_TYPE, "application/x-git-upload-pack-request")
                    .header("accept", "application/x-git-upload-pack-result");
                bytes.clone()
            }
        };
        let body = Full::new(bytes);
        match sender {
            Sender::One(tx) => {
                let request = builder
                    .header(HOST, url.authority().ok_or_else(|| invalid("missing authority"))?.as_str())
                    .uri(url.path_and_query().map_or("/", |p| p.as_str()))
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
        const SUFFIX: &str = "/info/refs?service=git-upload-pack";
        if base.query().is_some() {
            return Err(unsupported("query on repository base"));
        }
        let asked = format!("{}{SUFFIX}", base.to_string().trim_end_matches('/')).parse().map_err(io::Error::other)?;
        let (effective, body) = self.request(asked, Operation::Discovery, limit).await?;
        let effective = effective.to_string();
        let new_base =
            effective.strip_suffix(SUFFIX).ok_or_else(|| invalid("cannot update repository base from redirect"))?;
        let rpc = format!("{new_base}/git-upload-pack").parse().map_err(io::Error::other)?;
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
