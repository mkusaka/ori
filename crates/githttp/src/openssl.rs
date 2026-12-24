//! What imap-send.c needs of OpenSSL: TLS, the encoding of answers to servers,
//! and connections without libcurl. Upstream uses it wherever the system has the
//! library, but not on macOS; see no_openssl.rs.
//!
//! Needs OpenSSL 3.0 or later.

use gitcore::cstdlib::StrCase;
use gitcore::usage::{b, errno, strerror};
use gitcore::wrapper::{close, cstr};
use gitcore::{die, eprintf, error, warning};
use std::ffi::{CStr, c_char, c_int, c_long, c_uchar, c_uint, c_ulong, c_void};
use std::ptr::{null, null_mut};

pub const AVAILABLE: bool = true;

#[link(name = "ssl")]
unsafe extern "C" {
    fn TLS_method() -> *const c_void;
    fn SSL_CTX_new(meth: *const c_void) -> *mut c_void;
    fn SSL_CTX_set_options(ctx: *mut c_void, options: u64) -> u64;
    fn SSL_CTX_set_verify(ctx: *mut c_void, mode: c_int, callback: *const c_void);
    fn SSL_CTX_set_default_verify_paths(ctx: *mut c_void) -> c_int;
    fn SSL_new(ctx: *mut c_void) -> *mut c_void;
    fn SSL_set_rfd(ssl: *mut c_void, fd: c_int) -> c_int;
    fn SSL_set_wfd(ssl: *mut c_void, fd: c_int) -> c_int;
    fn SSL_ctrl(ssl: *mut c_void, cmd: c_int, larg: c_long, parg: *mut c_void) -> c_long;
    fn SSL_connect(ssl: *mut c_void) -> c_int;
    fn SSL_get_error(ssl: *const c_void, ret: c_int) -> c_int;
    fn SSL_get1_peer_certificate(ssl: *const c_void) -> *mut c_void;
    fn SSL_get_verify_result(ssl: *const c_void) -> c_long;
    fn SSL_read(ssl: *mut c_void, buf: *mut c_void, num: c_int) -> c_int;
    fn SSL_write(ssl: *mut c_void, buf: *const c_void, num: c_int) -> c_int;
    fn SSL_shutdown(ssl: *mut c_void) -> c_int;
    fn SSL_free(ssl: *mut c_void);
}

#[link(name = "crypto")]
unsafe extern "C" {
    fn ERR_get_error() -> c_ulong;
    fn ERR_error_string_n(e: c_ulong, buf: *mut c_char, len: usize);
    fn X509_get_ext_d2i(x: *const c_void, nid: c_int, crit: *mut c_int, idx: *mut c_int) -> *mut c_void;
    fn X509_get_subject_name(x: *const c_void) -> *mut c_void;
    fn X509_NAME_get_index_by_NID(name: *const c_void, nid: c_int, lastpos: c_int) -> c_int;
    fn X509_NAME_get_entry(name: *const c_void, loc: c_int) -> *const c_void;
    fn X509_NAME_ENTRY_get_data(ne: *const c_void) -> *const c_void;
    fn X509_free(x: *mut c_void);
    fn OPENSSL_sk_num(sk: *const c_void) -> c_int;
    fn OPENSSL_sk_value(sk: *const c_void, i: c_int) -> *mut c_void;
    fn GENERAL_NAME_get0_value(a: *const c_void, ptype: *mut c_int) -> *mut c_void;
    fn GENERAL_NAMES_free(names: *mut c_void);
    fn ASN1_STRING_get0_data(x: *const c_void) -> *const c_uchar;
    fn ASN1_STRING_length(x: *const c_void) -> c_int;
    fn EVP_EncodeBlock(to: *mut c_uchar, from: *const c_uchar, n: c_int) -> c_int;
    fn EVP_DecodeBlock(to: *mut c_uchar, from: *const c_uchar, n: c_int) -> c_int;
    fn EVP_md5() -> *const c_void;
    fn HMAC(
        md: *const c_void,
        key: *const c_void,
        key_len: c_int,
        data: *const c_uchar,
        data_len: usize,
        out: *mut c_uchar,
        out_len: *mut c_uint,
    ) -> *mut c_uchar;
}

const SSL_ERROR_NONE: c_int = 0;
const SSL_ERROR_SYSCALL: c_int = 5;
const SSL_VERIFY_PEER: c_int = 1;
const SSL_OP_NO_SSLV3: u64 = 1 << 25;
const SSL_CTRL_SET_TLSEXT_HOSTNAME: c_int = 55;
const TLSEXT_NAMETYPE_HOST_NAME: c_long = 0;
const X509_V_OK: c_long = 0;
const NID_COMMON_NAME: c_int = 13;
const NID_SUBJECT_ALT_NAME: c_int = 85;
const GEN_DNS: c_int = 2;

fn ssl_socket_perror(func: &str) {
    let mut buf = [0 as c_char; 256];
    // SAFETY: the buffer has the given size, and the text in it is terminated.
    let text = unsafe {
        ERR_error_string_n(ERR_get_error(), buf.as_mut_ptr(), buf.len());
        CStr::from_ptr(buf.as_ptr())
    };
    eprintf!("{}: {}\n", func, b(text.to_bytes()));
}

/// A TLS connection over two descriptors, which it does not own.
pub struct Ssl(*mut c_void);

impl Drop for Ssl {
    fn drop(&mut self) {
        // SAFETY: the pointer came from SSL_new() and is freed once.
        unsafe { SSL_free(self.0) };
    }
}

impl Ssl {
    /// The first half of `ssl_socket_connect()`: without a handshake.
    pub fn new(fd: [i32; 2], host: &[u8], verify: bool, use_tls_only: bool) -> Option<Ssl> {
        // SAFETY: the pointers come from OpenSSL and are checked, and the name is
        // NUL-terminated and copied. The context lives as long as the process.
        unsafe {
            let ctx = SSL_CTX_new(TLS_method());
            if ctx.is_null() {
                ssl_socket_perror("SSL_CTX_new");
                return None;
            }
            if use_tls_only {
                SSL_CTX_set_options(ctx, SSL_OP_NO_SSLV3);
            }
            if verify {
                SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, null());
            }
            if SSL_CTX_set_default_verify_paths(ctx) == 0 {
                ssl_socket_perror("SSL_CTX_set_default_verify_paths");
                return None;
            }
            let ssl = SSL_new(ctx);
            if ssl.is_null() {
                ssl_socket_perror("SSL_new");
                return None;
            }
            let ssl = Ssl(ssl);
            if SSL_set_rfd(ssl.0, fd[0]) == 0 {
                ssl_socket_perror("SSL_set_rfd");
                return None;
            }
            if SSL_set_wfd(ssl.0, fd[1]) == 0 {
                ssl_socket_perror("SSL_set_wfd");
                return None;
            }
            // SNI (RFC4366)
            let name = cstr(host);
            let name = name.as_ptr().cast_mut().cast();
            if SSL_ctrl(ssl.0, SSL_CTRL_SET_TLSEXT_HOSTNAME, TLSEXT_NAMETYPE_HOST_NAME, name) != 1 {
                warning!("SSL_set_tlsext_host_name({}) failed.", b(host));
            }
            Some(ssl)
        }
    }

    /// The second half of `ssl_socket_connect()`: the handshake, and whether we
    /// trust the server.
    pub fn connect(&mut self, host: &[u8], verify: bool) -> bool {
        // SAFETY: the connection is valid.
        let ret = unsafe { SSL_connect(self.0) };
        if ret <= 0 {
            self.perror(ret as isize);
            return false;
        }
        if !verify {
            return true;
        }
        // make sure the hostname matches that of the certificate
        // SAFETY: the certificate is checked, used only here, and freed once.
        unsafe {
            let cert = SSL_get1_peer_certificate(self.0);
            if cert.is_null() {
                error!("unable to get peer certificate.");
                return false;
            }
            let trusted = SSL_get_verify_result(self.0) == X509_V_OK;
            if !trusted {
                error!("unable to verify peer certificate");
            }
            let trusted = trusted && verify_hostname(cert, host);
            X509_free(cert);
            trusted
        }
    }

    /// The part of `socket_perror()` for TLS
    pub fn perror(&self, ret: isize) {
        // SAFETY: the connection is valid.
        match unsafe { SSL_get_error(self.0, ret as c_int) } {
            SSL_ERROR_NONE => {}
            SSL_ERROR_SYSCALL => eprintf!("SSL_connect: {}\n", strerror(errno())),
            _ => ssl_socket_perror("SSL_connect"),
        }
    }

    pub fn read(&mut self, buf: &mut [u8]) -> isize {
        // SAFETY: the buffer has the given size.
        unsafe { SSL_read(self.0, buf.as_mut_ptr().cast(), buf.len() as c_int) as isize }
    }

    pub fn write(&mut self, buf: &[u8]) -> isize {
        // SAFETY: the buffer has the given size.
        unsafe { SSL_write(self.0, buf.as_ptr().cast(), buf.len() as c_int) as isize }
    }

    pub fn shutdown(self) {
        // SAFETY: the connection is valid.
        unsafe { SSL_shutdown(self.0) };
    }
}

/// # Safety
/// `s` must be a valid ASN1_STRING that outlives the result.
unsafe fn asn1_bytes<'a>(s: *const c_void) -> &'a [u8] {
    // SAFETY: the caller guarantees a valid string; it can be empty without data.
    unsafe {
        let data = ASN1_STRING_get0_data(s);
        if data.is_null() { &[] } else { std::slice::from_raw_parts(data, ASN1_STRING_length(s).max(0) as usize) }
    }
}

fn host_matches(host: &[u8], pattern: &[u8]) -> bool {
    // embedded NUL characters may open a security hole
    if pattern.contains(&0) {
        return false;
    }
    let (host, pattern) = match pattern.strip_prefix(b"*.") {
        Some(rest) => match host.iter().position(|&c| c == b'.') {
            Some(dot) => (&host[dot + 1..], rest),
            None => return false,
        },
        None => (host, pattern),
    };
    !host.is_empty() && host.strcaseeq(pattern)
}

/// # Safety
/// `cert` must be a valid certificate.
unsafe fn verify_hostname(cert: *const c_void, hostname: &[u8]) -> bool {
    // SAFETY: the pointers come from the certificate, which outlives them, and are
    // checked; the list of names is freed once.
    unsafe {
        // try the DNS subjectAltNames
        let names = X509_get_ext_d2i(cert, NID_SUBJECT_ALT_NAME, null_mut(), null_mut());
        if !names.is_null() {
            let found = (0..OPENSSL_sk_num(names)).any(|i| {
                let mut ntype = 0;
                let name = GENERAL_NAME_get0_value(OPENSSL_sk_value(names, i), &mut ntype);
                ntype == GEN_DNS && host_matches(hostname, asn1_bytes(name))
            });
            GENERAL_NAMES_free(names);
            if found {
                return true;
            }
        }

        // try the common name
        let subj = X509_get_subject_name(cert);
        if subj.is_null() {
            error!("cannot get certificate subject");
            return false;
        }
        let i = X509_NAME_get_index_by_NID(subj, NID_COMMON_NAME, -1);
        let entry = if i < 0 { null() } else { X509_NAME_get_entry(subj, i) };
        let cname = if entry.is_null() { null() } else { X509_NAME_ENTRY_get_data(entry) };
        if cname.is_null() {
            error!("cannot get certificate common name");
            return false;
        }
        let cname = asn1_bytes(cname);
        if host_matches(hostname, cname) {
            return true;
        }
        error!("certificate owner '{}' does not match hostname '{}'", b(cname), b(hostname));
        false
    }
}

pub fn base64(raw: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 4 * raw.len().div_ceil(3) + 1];
    // SAFETY: the output has room for the encoded text and its NUL.
    let len = unsafe { EVP_EncodeBlock(out.as_mut_ptr(), raw.as_ptr(), raw.len() as c_int) };
    if len < 0 {
        die!("EVP_EncodeBlock error");
    }
    out.truncate(len as usize);
    out
}

/// The answer to a CRAM-MD5 challenge. Based on the code from the isync project
/// (https://isync.sourceforge.io/).
pub fn cram(challenge_64: &[u8], user: &[u8], pass: &[u8]) -> Vec<u8> {
    let mut challenge = vec![0; challenge_64.len()];
    // SAFETY: the decoded data is shorter than the text.
    let len = unsafe { EVP_DecodeBlock(challenge.as_mut_ptr(), challenge_64.as_ptr(), challenge_64.len() as c_int) };
    if len < 0 {
        die!("invalid challenge {}", b(challenge_64));
    }
    // Like upstream, with the bytes that stand for the padding.
    challenge.truncate(len as usize);
    let mut hash = [0u8; 16];
    // SAFETY: the data have the given sizes, and an MD5 has 16 bytes.
    let ok = unsafe {
        let (key, key_len) = (pass.as_ptr().cast(), pass.len() as c_int);
        HMAC(EVP_md5(), key, key_len, challenge.as_ptr(), challenge.len(), hash.as_mut_ptr(), null_mut())
    };
    if ok.is_null() {
        die!("HMAC error");
    }
    // response: "<user> <digest in hex>"
    let mut response = [user, b" "].concat();
    hash.iter().for_each(|byte| response.extend_from_slice(format!("{byte:02x}").as_bytes()));
    base64(&response)
}

/// Connects to a server, as `imap_open_store()` does without libcurl.
pub fn connect(host: &[u8], port: i32, info: impl Fn(&[u8])) -> Option<i32> {
    // SAFETY: an all-zero structure asks for nothing in particular.
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_socktype = libc::SOCK_STREAM;
    hints.ai_protocol = libc::IPPROTO_TCP;
    let port = port.to_string();

    info(format!("Resolving {}... ", b(host)).as_bytes());
    let mut first: *mut libc::addrinfo = null_mut();
    // SAFETY: the strings are NUL-terminated and outlive the call.
    let gai = unsafe { libc::getaddrinfo(cstr(host).as_ptr(), cstr(port.as_bytes()).as_ptr(), &hints, &mut first) };
    if gai != 0 {
        // SAFETY: the result is a static string.
        eprintf!("getaddrinfo: {}\n", b(unsafe { CStr::from_ptr(libc::gai_strerror(gai)) }.to_bytes()));
        return None;
    }
    info(b"OK\n");

    let mut found = None;
    let mut next = first;
    // SAFETY: walks the list from getaddrinfo(), which is freed afterwards; the
    // buffer for the address has the given size and is terminated.
    unsafe {
        while let Some(ai) = next.as_ref() {
            next = ai.ai_next;
            let s = libc::socket(ai.ai_family, ai.ai_socktype, ai.ai_protocol);
            if s < 0 {
                continue;
            }
            let mut addr = [0 as c_char; 1025]; // NI_MAXHOST
            let (buf, len, flags) = (addr.as_mut_ptr(), addr.len() as _, libc::NI_NUMERICHOST);
            libc::getnameinfo(ai.ai_addr, ai.ai_addrlen, buf, len, null_mut(), 0, flags);
            info(format!("Connecting to [{}]:{port}... ", b(CStr::from_ptr(addr.as_ptr()).to_bytes())).as_bytes());
            if libc::connect(s, ai.ai_addr, ai.ai_addrlen) < 0 {
                let err = errno();
                close(s);
                // perror() comes after close() in C, too, which succeeds.
                eprintf!("connect: {}\n", strerror(err));
                continue;
            }
            found = Some(s);
            break;
        }
        libc::freeaddrinfo(first);
    }
    if found.is_none() {
        eprintf!("error: unable to connect to server\n");
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        for (host, pattern, want) in [
            ("a.example.com", "a.example.com", true),
            ("A.example.com", "a.EXAMPLE.com", true),
            ("a.example.com", "*.example.com", true),
            ("a.b.example.com", "*.example.com", false),
            ("localhost", "*.localhost", false),
            ("a", "a\0b", false),
            ("", "", false),
        ] {
            assert_eq!(host_matches(host.as_bytes(), pattern.as_bytes()), want, "{host} {pattern:?}");
        }
    }

    #[test]
    fn encodings() {
        assert_eq!(base64(b"\0user\0pass"), b"AHVzZXIAcGFzcw==");
        // The example of RFC 2195, whose challenge needs no padding.
        let challenge = b"PDE4OTYuNjk3MTcwOTUyQHBvc3RvZmZpY2UucmVzdG9uLm1jaS5uZXQ+";
        let answer = b"dGltIGI5MTNhNjAyYzdlZGE3YTQ5NWI0ZTZlNzMzNGQzODkw";
        assert_eq!(cram(challenge, b"tim", b"tanstaaftanstaaf"), answer);
    }
}
