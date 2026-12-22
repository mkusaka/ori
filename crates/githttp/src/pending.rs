//! Private copies of functions whose modules are not ported yet: these belong
//! to transport.c and gettext.c.

use gitcore::parse::git_env_bool;
use gitcore::repository::the_repository;
use gitcore::usage::b;
use gitcore::wrapper::getenv;
use gitcore::{die, xstrfmt};
use std::sync::OnceLock;

#[derive(Clone, Copy)]
enum ProtocolAllow {
    Never,
    UserOnly,
    Always,
}

fn protocol_allow_list() -> Option<&'static Vec<Vec<u8>>> {
    static ALLOWED: OnceLock<Option<Vec<Vec<u8>>>> = OnceLock::new();
    ALLOWED
        .get_or_init(|| getenv("GIT_ALLOW_PROTOCOL").map(|v| v.split(|&c| c == b':').map(<[u8]>::to_vec).collect()))
        .as_ref()
}

fn parse_protocol_config(key: &str, value: &[u8]) -> ProtocolAllow {
    match &value.to_ascii_lowercase()[..] {
        b"always" => ProtocolAllow::Always,
        b"never" => ProtocolAllow::Never,
        b"user" => ProtocolAllow::UserOnly,
        _ => die!("unknown value for config '{}': {}", key, b(value)),
    }
}

fn get_protocol_config(name: &str) -> ProtocolAllow {
    // first check the per-protocol config, then the user-defined default for
    // unknown protocols
    for key in [&format!("protocol.{name}.allow"), "protocol.allow"] {
        if let Some(value) = the_repository().config_get_string(key) {
            return parse_protocol_config(key, &value);
        }
    }
    match name {
        // known safe
        "http" | "https" | "git" | "ssh" => ProtocolAllow::Always,
        // known scary; err on the side of caution
        "ext" => ProtocolAllow::Never,
        // unknown; by default let them be used only directly by the user
        _ => ProtocolAllow::UserOnly,
    }
}

/// transport.c. `None` for `from_user` asks the environment.
pub fn is_transport_allowed(name: &str, from_user: Option<bool>) -> bool {
    if let Some(allow_list) = protocol_allow_list() {
        return allow_list.iter().any(|a| a == name.as_bytes());
    }
    match get_protocol_config(name) {
        ProtocolAllow::Always => true,
        ProtocolAllow::Never => false,
        ProtocolAllow::UserOnly => from_user.unwrap_or_else(|| git_env_bool("GIT_PROTOCOL_FROM_USER", true)),
    }
}

/// gettext.c. The languages that the user prefers, like "ko:ja:en".
///
/// Upstream finds LC_MESSAGES set if its translations are installed. This port
/// has none and leaves the locale alone, so it is looked up here.
pub fn get_preferred_languages() -> Option<Vec<u8>> {
    if let Some(languages) = getenv("LANGUAGE").filter(|v| !v.is_empty()) {
        return Some(languages);
    }
    // SAFETY: the strings are NUL-terminated, and the result is copied before
    // the next call. No other thread is using the locale: the programs that use
    // libcurl ask for this before they send the first request.
    let name = unsafe {
        let name = libc::setlocale(libc::LC_MESSAGES, c"".as_ptr());
        let name = (!name.is_null()).then(|| std::ffi::CStr::from_ptr(name).to_bytes().to_vec());
        libc::setlocale(libc::LC_MESSAGES, c"C".as_ptr());
        name
    };
    name.filter(|n| !n.is_empty() && n != b"C" && n != b"POSIX").map(|n| xstrfmt!("{}", b(&n)))
}
