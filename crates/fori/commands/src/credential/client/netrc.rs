//! Optional, origin-only Basic credentials. No default machines or macros.
use super::Credential;
use rustix::fs::{Mode, OFlags};
use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::OnceLock,
};

struct Entry {
    host: Vec<u8>,
    login: Vec<u8>,
    password: Vec<u8>,
}

fn parse(bytes: &[u8]) -> Option<Vec<Entry>> {
    let mut fields = bytes
        .split(|&b| b == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|line| !line.starts_with(b"#"))
        .flat_map(|line| line.split(u8::is_ascii_whitespace))
        .filter(|word| !word.is_empty());
    let mut entries = Vec::new();
    while let Some(key) = fields.next() {
        if key != b"machine" {
            return None;
        }
        let host = fields.next()?;
        if fields.next()? != b"login" {
            return None;
        }
        let login = fields.next()?;
        if fields.next()? != b"password" {
            return None;
        }
        let password = fields.next()?;
        if login.contains(&b':')
            || [host, login, password]
                .iter()
                .any(|word| word.iter().any(|b| b.is_ascii_control() || matches!(b, b'"' | b'\\')))
        {
            return None;
        }
        entries.push(Entry { host: host.to_vec(), login: login.to_vec(), password: password.to_vec() });
    }
    Some(entries)
}

fn read() -> io::Result<Vec<Entry>> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()) else {
        return Ok(Vec::new());
    };
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = match rustix::fs::open(home.join(".netrc"), flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut bytes = Vec::new();
    if file.take(65537).read_to_end(&mut bytes)? > 65536 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    parse(&bytes).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

pub(super) fn lookup(c: &Credential) -> Option<io::Result<Vec<u8>>> {
    static FILE: OnceLock<Vec<Entry>> = OnceLock::new();
    let host = c.host.as_deref()?;
    let host = std::str::from_utf8(host).ok()?;
    let host = match host.rsplit_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        _ => host,
    };
    let host = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host).as_bytes();
    let entries = FILE.get_or_init(|| {
        read().unwrap_or_else(|e| {
            eprintln!("warning: ignoring ~/.netrc: {}", e.kind());
            Vec::new()
        })
    });
    let entry = entries
        .iter()
        .find(|e| e.host.eq_ignore_ascii_case(host) && c.username.as_ref().is_none_or(|u| u == &e.login))?;
    Some(fori_net::http_settings::basic(&[entry.login.as_slice(), b":", &entry.password].concat()))
}
