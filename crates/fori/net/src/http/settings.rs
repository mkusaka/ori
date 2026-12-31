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
#[path = "../../tls/src/family.rs"]
mod family;
pub use family::IpFamily;
#[path = "../../tls/src/keepalive.rs"]
pub mod keepalive;
#[path = "target.rs"]
mod target;
pub use target::Target;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retry {
    pub attempts: u32,
    pub after: u32,
    pub limit: u32,
    codes: [u8; 25],
}

impl Default for Retry {
    fn default() -> Self {
        let mut retry = Self { attempts: 0, after: 10, limit: 300, codes: [0; 25] };
        retry.status_codes(b"429");
        retry
    }
}

impl Retry {
    pub fn status_codes(&mut self, list: &[u8]) {
        self.codes.fill(0);
        for word in list.split(|b| *b == b',' || b.is_ascii_whitespace()) {
            if let Some(code @ 400..=599) = std::str::from_utf8(word).ok().and_then(|s| s.parse::<usize>().ok()) {
                self.codes[(code - 400) / 8] |= 1 << (code % 8);
            }
        }
    }

    pub fn allows(&self, code: u16) -> bool {
        !matches!(code, 401 | 404)
            && (400..600).contains(&code)
            && self.codes[usize::from(code - 400) / 8] & (1 << (code % 8)) != 0
    }
}

pub struct Settings {
    pub retry: Retry,
    pub original_only: bool,
    pub tls: Option<Tls>,
    pub credentials: Option<Box<dyn Credentials>>,
    pub follow: u8,
    pub family: IpFamily,
    pub post_buffer: u64,
    pub report_post: bool,
    pub headers: Vec<Vec<u8>>,
    pub proxy: Vec<u8>,
    pub bypassed: bool,
    pub upgrade_proxy: bool,
    pub resolve: Option<std::net::IpAddr>,
    pub proxy_login: Vec<u8>,
    pub cookie_file: Vec<u8>,
    pub save_cookies: bool,
    pub proactive: Option<bool>,
    /// Parent-only settings passed to both workers through the TCP environment.
    pub keep_alive: [i64; 3],
    pub speed: u64,
    pub seconds: u64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            credentials: None,
            retry: Retry::default(),
            original_only: false,
            tls: None,
            follow: 1,
            family: IpFamily::All,
            post_buffer: 16 * 65520,
            report_post: false,
            headers: Vec::new(),
            proxy: Vec::new(),
            bypassed: false,
            upgrade_proxy: false,
            resolve: None,
            proxy_login: Vec::new(),
            cookie_file: Vec::new(),
            save_cookies: false,
            proactive: None,
            keep_alive: [-1; 3],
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
        let flags = self.follow
            | ((self.family as u8) << 2)
            | (u8::from(self.resolve.is_some()) << 7)
            | (u8::from(self.tls.is_some()) << 6)
            | (u8::from(self.retry.attempts > 0) << 5)
            | (u8::from(self.original_only) << 4);
        out.write_all(&[flags])?;
        out.write_all(&self.post_buffer.to_be_bytes())?;
        out.write_all(&self.speed.to_be_bytes())?;
        out.write_all(&self.seconds.to_be_bytes())?;
        out.write_all(&[
            u8::from(self.save_cookies),
            u8::from(self.report_post),
            (u8::from(self.bypassed) << 7)
                | (u8::from(self.bypassed && !self.proxy.is_empty()) << 6)
                | (u8::from(self.upgrade_proxy) << 5)
                | match self.proactive {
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
            out.write_all(&[u8::from(tls.verify) | (u8::from(tls.http2) << 1), tls.minimum])?;
            for path in &tls.paths {
                field(out, path)?;
            }
        }
        if self.retry.attempts > 0 {
            for n in [self.retry.attempts, self.retry.after, self.retry.limit] {
                out.write_all(&n.to_be_bytes())?;
            }
            out.write_all(&self.retry.codes)?;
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
        let bypassed = proactive & 128 != 0;
        let fallback = proactive & 64 != 0;
        let upgrade_proxy = proactive & 32 != 0;
        if upgrade_proxy && !bypassed
            || fallback && (!bypassed || !proxy.starts_with(b"http://") || proxy.contains(&b'@'))
            || bypassed && (!proxy_login.is_empty() || !fallback && !proxy.is_empty())
        {
            return Err(invalid("unexpected bypassed proxy settings"));
        }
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
            if flags[0] > 3 || !matches!(flags[1], 12 | 13) {
                return Err(invalid("invalid TLS policy"));
            }
            Some(Tls {
                verify: flags[0] & 1 != 0,
                http2: flags[0] & 2 != 0,
                minimum: flags[1],
                paths: [read(input)?, read(input)?, read(input)?, read(input)?],
            })
        };
        let mut retry = Retry::default();
        if follow & 32 != 0 {
            for value in [&mut retry.attempts, &mut retry.after, &mut retry.limit] {
                let mut bytes = [0; 4];
                input.read_exact(&mut bytes)?;
                *value = u32::from_be_bytes(bytes);
            }
            input.read_exact(&mut retry.codes)?;
        }
        Ok(Self {
            credentials: None,
            retry,
            original_only: follow & 16 != 0,
            tls,
            resolve,
            follow: follow & 3,
            family: IpFamily::try_from((follow >> 2) & 3)?,
            post_buffer: u64::from_be_bytes(size),
            report_post: report_post == 1,
            headers,
            proxy,
            proxy_login,
            cookie_file,
            save_cookies: save == 1,
            bypassed,
            upgrade_proxy,
            proactive: match proactive & 31 {
                0 => None,
                1 => Some(true),
                2 => Some(false),
                _ => return Err(invalid("invalid proactive auth")),
            },
            keep_alive: [-1; 3],
            speed: u64::from_be_bytes(speed),
            seconds: u64::from_be_bytes(seconds),
        })
    }
}

const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Decode only canonical Basic headers for credential echo checks.
pub fn basic_fields(header: &[u8]) -> Option<Vec<u8>> {
    let encoded = header.strip_prefix(b"Basic ")?;
    let mut decoded = Vec::new();
    let (mut bits, mut count) = (0u16, 0);
    for byte in encoded.iter().take_while(|&&b| b != b'=') {
        bits = (bits << 6) | ALPHABET.iter().position(|b| b == byte)? as u16;
        count += 6;
        if count >= 8 {
            count -= 8;
            decoded.push((bits >> count) as u8);
        }
    }
    (basic(&decoded).ok()? == header).then_some(decoded)
}

pub fn basic(credentials: &[u8]) -> io::Result<Vec<u8>> {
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
    fn retry_and_redirect_policy() -> io::Result<()> {
        let mut settings = Settings { original_only: true, tls: Some(Tls::default()), ..Settings::default() };
        settings.retry.attempts = 2;
        settings.retry.status_codes(b"401,404 429, 502 503");
        let mut wire = Vec::new();
        settings.send(&mut wire)?;
        let parsed = Settings::receive(&mut wire.as_slice())?;
        assert!(parsed.original_only);
        assert_eq!(parsed.retry, settings.retry);
        for code in 400..600 {
            assert_eq!(parsed.retry.allows(code), matches!(code, 429 | 502 | 503));
        }
        settings.retry.status_codes(b"");
        assert!(!settings.retry.allows(429));
        Ok(())
    }

    #[test]
    fn upgrade_proxy_requires_direct_start() -> io::Result<()> {
        for proxy in [Vec::new(), b"http://proxy.invalid".to_vec()] {
            let mut settings = Settings { proxy, upgrade_proxy: true, ..Settings::default() };
            let mut wire = Vec::new();
            settings.send(&mut wire)?;
            assert!(Settings::receive(&mut wire.as_slice()).is_err());
            settings.bypassed = true;
            wire.clear();
            settings.send(&mut wire)?;
            let parsed = Settings::receive(&mut wire.as_slice())?;
            assert!(parsed.bypassed && parsed.upgrade_proxy);
            assert_eq!(parsed.proxy, settings.proxy);
        }
        Ok(())
    }

    #[test]
    fn proxy_bypass_and_proactive_auth() -> io::Result<()> {
        for proactive in [None, Some(true), Some(false)] {
            let mut settings = Settings { bypassed: true, proactive, ..Settings::default() };
            let mut wire = Vec::new();
            settings.send(&mut wire)?;
            let parsed = Settings::receive(&mut wire.as_slice())?;
            assert!(parsed.bypassed);
            assert_eq!(parsed.proactive, proactive);
            settings.proxy = b"http://proxy.invalid".to_vec();
            wire.clear();
            settings.send(&mut wire)?;
            let parsed = Settings::receive(&mut wire.as_slice())?;
            assert!(parsed.bypassed);
            assert_eq!(parsed.proxy, settings.proxy);
            assert_eq!(parsed.proactive, proactive);
            wire[27] &= !64; // The original bypass mode still forbids a proxy field.
            assert!(Settings::receive(&mut wire.as_slice()).is_err());
            for route in [b"http://user@proxy.invalid".as_slice(), b"socks4://localhost/socket"] {
                settings.proxy = route.to_vec();
                wire.clear();
                settings.send(&mut wire)?;
                assert!(Settings::receive(&mut wire.as_slice()).is_err());
            }
            settings.proxy = b"http://proxy.invalid".to_vec();
            settings.proxy_login = b"unexpected".to_vec();
            wire.clear();
            settings.send(&mut wire)?;
            assert!(Settings::receive(&mut wire.as_slice()).is_err());
        }
        Ok(())
    }

    #[test]
    fn family_keeps_redirect_policy() -> io::Result<()> {
        for family in [IpFamily::All, IpFamily::V4, IpFamily::V6] {
            for follow in 0..=2 {
                let mut wire = Vec::new();
                Settings { family, follow, original_only: true, ..Settings::default() }.send(&mut wire)?;
                let parsed = Settings::receive(&mut wire.as_slice())?;
                assert_eq!((parsed.family, parsed.follow, parsed.original_only), (family, follow, true));
                wire[0] |= 12;
                assert!(Settings::receive(&mut wire.as_slice()).is_err());
            }
        }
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
        let mut tls = Tls { http2: true, ..Default::default() };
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
