//! Plain data shared by the command and its HTTP child. Sensitive values
//! travel on the private pipe; no URL or header is part of the command line.
use crate::{
    http_frames::{Entity, Frames},
    invalid,
};
use std::io::{self, Read, Write};

/// A path is meaningful only on an explicitly local SOCKS endpoint.
/// Decode it once, after separating URI syntax from the socket name.
pub fn socks_socket(proxy: &[u8]) -> io::Result<Option<std::path::PathBuf>> {
    let Some(path) = proxy.strip_prefix(b"socks4://localhost") else { return Ok(None) };
    if !path.starts_with(b"/") || path.iter().any(|b| matches!(b, b'?' | b'#' | b'@') || b.is_ascii_control()) {
        return Err(invalid("expected a SOCKS4 Unix socket path"));
    }
    let name = crate::endpoint::decode(path).map_err(|_| invalid("invalid SOCKS4 socket path"))?;
    Ok(Some(name.into()))
}

pub trait Credentials: Send + Sync {
    fn fill(&mut self, challenge: &[u8]) -> io::Result<Vec<u8>>;
    fn finish(&mut self, accepted: bool) -> io::Result<()>;
    fn continues(&self) -> bool {
        false
    }
}

#[path = "policy.rs"]
mod policy;
pub use policy::Tls;
#[path = "target.rs"]
mod target;
pub use target::Target;

pub struct Settings {
    pub tls: Option<Tls>,
    pub credentials: Option<Box<dyn Credentials>>,
    pub follow: u8,
    pub post_buffer: u64,
    pub report_post: bool,
    pub headers: Vec<Vec<u8>>,
    pub proxy: Vec<u8>,
    pub resolve: Option<std::net::IpAddr>,
    pub proxy_login: Vec<u8>,
    pub cookie_file: Vec<u8>,
    pub save_cookies: bool,
    pub proactive: Option<bool>,
    pub speed: u64,
    pub seconds: u64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            credentials: None,
            tls: None,
            follow: 1,
            post_buffer: 16 * 65520,
            report_post: false,
            headers: Vec::new(),
            proxy: Vec::new(),
            resolve: None,
            proxy_login: Vec::new(),
            cookie_file: Vec::new(),
            save_cookies: false,
            proactive: None,
            speed: 0,
            seconds: 0,
        }
    }
}

fn field(out: &mut impl Write, data: &[u8]) -> io::Result<()> {
    let mut writer = Frames(out);
    writer.write_all(data)?;
    writer.end()
}
fn read(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    Entity::new(input).take(65537).read_to_end(&mut buf)?;
    if buf.len() > 65536 {
        return Err(invalid("oversized HTTP setting"));
    }
    Ok(buf)
}
impl Settings {
    pub(crate) fn send(&self, out: &mut impl Write) -> io::Result<()> {
        // Old helpers reject an unknown redirect mode instead of mistaking
        // the optional address for a URL or an extra header.
        out.write_all(&[self.follow | (u8::from(self.resolve.is_some()) << 7) | (u8::from(self.tls.is_some()) << 6)])?;
        out.write_all(&self.post_buffer.to_be_bytes())?;
        out.write_all(&self.speed.to_be_bytes())?;
        out.write_all(&self.seconds.to_be_bytes())?;
        out.write_all(&[
            u8::from(self.save_cookies),
            u8::from(self.report_post),
            match self.proactive {
                None => 0,
                Some(true) => 1,
                Some(false) => 2,
            },
        ])?;
        field(out, &self.cookie_file)?;
        field(out, &self.proxy)?;
        field(out, &self.proxy_login)?;
        for header in &self.headers {
            field(out, header)?;
        }
        field(out, b"")?;
        if let Some(ip) = self.resolve {
            field(out, ip.to_string().as_bytes())?;
        }
        if let Some(tls) = &self.tls {
            out.write_all(&[u8::from(tls.verify), tls.minimum])?;
            for path in &tls.paths {
                field(out, path)?;
            }
        }
        Ok(())
    }
    pub fn receive(input: &mut impl Read) -> io::Result<Self> {
        let mut follow = [0];
        let mut size = [0; 8];
        input.read_exact(&mut follow)?;
        input.read_exact(&mut size)?;
        let [follow] = follow;
        let mut speed = [0; 8];
        let mut seconds = [0; 8];
        let mut save = [0; 3];
        input.read_exact(&mut speed)?;
        input.read_exact(&mut seconds)?;
        input.read_exact(&mut save)?;
        let [save, report_post, proactive] = save;
        let cookie_file = read(input)?;
        let proxy = read(input)?;
        let proxy_login = read(input)?;
        let mut headers = Vec::new();
        loop {
            let line = read(input)?;
            if line.is_empty() {
                break;
            }
            if headers.len() >= 128 {
                return Err(invalid("too many HTTP headers"));
            }
            headers.push(line);
        }
        let resolve = if follow & 128 == 0 {
            None
        } else {
            let data = read(input)?;
            Some(
                std::str::from_utf8(&data)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| invalid("invalid HTTP address"))?,
            )
        };
        let tls = if follow & 64 == 0 {
            None
        } else {
            let mut flags = [0; 2];
            input.read_exact(&mut flags)?;
            if flags[0] > 1 || !matches!(flags[1], 12 | 13) {
                return Err(invalid("invalid TLS policy"));
            }
            Some(Tls {
                verify: flags[0] == 1,
                minimum: flags[1],
                paths: [read(input)?, read(input)?, read(input)?, read(input)?],
            })
        };
        Ok(Self {
            credentials: None,
            tls,
            resolve,
            follow: follow & 63,
            post_buffer: u64::from_be_bytes(size),
            report_post: report_post == 1,
            headers,
            proxy,
            proxy_login,
            cookie_file,
            save_cookies: save == 1,
            proactive: match proactive {
                0 => None,
                1 => Some(true),
                2 => Some(false),
                _ => return Err(invalid("invalid proactive auth")),
            },
            speed: u64::from_be_bytes(speed),
            seconds: u64::from_be_bytes(seconds),
        })
    }
}

pub fn basic(credentials: &[u8]) -> io::Result<Vec<u8>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = b"Basic ".to_vec();
    for chunk in credentials.chunks(3) {
        let mut data = [0; 4];
        data.get_mut(1..=chunk.len()).ok_or_else(|| invalid("invalid credentials"))?.copy_from_slice(chunk);
        let bits = u32::from_be_bytes(data);
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            let digit = ((bits >> shift) & 63) as usize;
            out.push(if index > chunk.len() {
                b'='
            } else {
                *ALPHABET.get(digit).ok_or_else(|| invalid("invalid credentials"))?
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_proxy_decodes_once() -> io::Result<()> {
        assert_eq!(socks_socket(b"socks4://localhost/tmp/%2530.sock")?, Some("/tmp/%30.sock".into()));
        assert!(socks_socket(b"socks4://localhost.example/tmp/x").is_err());
        assert!(socks_socket(b"socks4://localhost/tmp/%00").is_err());
        Ok(())
    }

    #[test]
    fn optional_address_is_separate_from_url() -> io::Result<()> {
        for resolve in [None, Some(std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST))] {
            let mut buf = Vec::new();
            Settings { resolve, ..Settings::default() }.send(&mut buf)?;
            buf.extend_from_slice(b"url");
            let mut input = buf.as_slice();
            let parsed = Settings::receive(&mut input)?;
            assert_eq!(parsed.resolve, resolve);
            assert_eq!(parsed.follow, 1);
            assert_eq!(input, b"url");
        }
        Ok(())
    }

    #[test]
    fn tls_block_precedes_url() -> io::Result<()> {
        let mut tls = Tls::default();
        tls.set(b"sslversion", Some(b"tlsv1.3")).map_err(io::Error::other)?;
        tls.set(b"sslcainfo", Some(b"roots.pem")).map_err(io::Error::other)?;
        assert!(tls.set(b"sslbackend", None).is_err());
        let mut buf = Vec::new();
        Settings { tls: Some(tls.clone()), resolve: Some(std::net::Ipv4Addr::LOCALHOST.into()), ..Settings::default() }
            .send(&mut buf)?;
        buf.extend_from_slice(b"url");
        let mut input = buf.as_slice();
        assert_eq!(Settings::receive(&mut input)?.tls, Some(tls));
        assert_eq!(input, b"url");
        buf[28..].fill(255);
        assert!(Settings::receive(&mut buf.as_slice()).is_err());
        Ok(())
    }

    #[test]
    fn basic_padding() -> io::Result<()> {
        assert_eq!(basic(b"a:b")?, b"Basic YTpi");
        assert_eq!(basic(b"a:bc")?, b"Basic YTpiYw==");
        assert_eq!(basic(b"a:bcd")?, b"Basic YTpiY2Q=");
        Ok(())
    }
}
