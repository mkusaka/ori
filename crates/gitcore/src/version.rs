//! Version and user agent strings. Ported from version.c.

use crate::usage::{errno, strerror};
use crate::wrapper::getenv;
use std::sync::OnceLock;

pub const GIT_VERSION: &str = "2.98.0";
pub const GIT_BUILT_FROM_COMMIT: &str = match option_env!("ORI_BUILT_FROM_COMMIT") {
    Some(v) => v,
    None => "",
};
/// Upstream's `LIBCURL_VERSION`; from build.rs.
pub const LIBCURL_VERSION: Option<&str> = option_env!("ORI_LIBCURL_VERSION");
const GIT_USER_AGENT: &[u8] = b"git/2.98.0";

fn redact_non_printables(buf: &mut Vec<u8>) {
    crate::strbuf::trim(buf);
    for c in buf {
        if !c.is_ascii_graphic() {
            *c = b'.';
        }
    }
}

pub fn git_user_agent() -> &'static [u8] {
    static AGENT: OnceLock<Vec<u8>> = OnceLock::new();
    AGENT.get_or_init(|| getenv("GIT_USER_AGENT").unwrap_or_else(|| GIT_USER_AGENT.to_vec()))
}

pub fn git_user_agent_sanitized() -> &'static [u8] {
    static AGENT: OnceLock<Vec<u8>> = OnceLock::new();
    AGENT.get_or_init(|| {
        let mut buf = git_user_agent().to_vec();
        if getenv("GIT_USER_AGENT").is_none() {
            buf.push(b'-');
            let mut os = Vec::new();
            get_uname_info(&mut os, false);
            redact_non_printables(&mut os);
            buf.extend_from_slice(&os);
        }
        redact_non_printables(&mut buf);
        buf
    })
}

/// Appends uname(2) information, or an error message and returns false.
pub fn get_uname_info(buf: &mut Vec<u8>, full: bool) -> bool {
    // SAFETY: an all-zero utsname is valid and uname() fills it in.
    let mut info: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is valid for writes.
    if unsafe { libc::uname(&mut info) } < 0 {
        addf!(*buf, _("uname() failed with error '{}' ({})\n"), strerror(errno()), errno());
        return false;
    }
    let mut add = |f: &[libc::c_char], sep: u8| {
        buf.extend(f.iter().take_while(|&&c| c != 0).map(|&c| c as u8));
        buf.push(sep);
    };
    if full {
        add(&info.sysname, b' ');
        add(&info.release, b' ');
        add(&info.version, b' ');
        add(&info.machine, b'\n');
    } else {
        add(&info.sysname, b'\n');
    }
    true
}
