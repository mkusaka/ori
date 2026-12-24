//! `git credential-store`. Ported from builtin/credential-store.c.

use crate::credential::{Credential, CredentialOpType};
use crate::lockfile::LockFile;
use crate::parse_options::*;
use crate::path::{interpolate_path, xdg_config_home};
use crate::repository::{Repository, the_repository};
use crate::stdio::stdin;
use crate::strbuf;
use crate::url::is_rfc3986_unreserved;
use crate::usage::{b, errno};
use crate::wrapper::{access, fopen_read};
use crate::write_or_die::write_or_die;
use std::cell::RefCell;

/// Calls `match_cb` for the first match, or else goes on and calls `other_cb`
/// for each line that does not match. Tells whether there was a match.
fn parse_credential_file(
    path: &[u8],
    c: &Credential,
    match_cb: Option<fn(&Credential)>,
    mut other_cb: Option<&mut dyn FnMut(Vec<u8>)>,
    match_password: bool,
) -> bool {
    let Some(mut fh) = fopen_read(path) else {
        if !matches!(errno(), libc::ENOENT | libc::EACCES) {
            die_errno!(raw "unable to open {}", b(path));
        }
        return false;
    };
    let mut found_credential = false;
    let mut line = Vec::new();
    while strbuf::getdelim(&mut line, &mut fh, b'\n') {
        let url = line.split(|&c| c == 0).next().unwrap_or_default();
        let entry = Credential::from_url_gently(url, true)
            .ok()
            .filter(|e| e.username.is_some() && e.password.is_some() && c.matches(e, match_password));
        if let Some(entry) = entry {
            found_credential = true;
            if let Some(match_cb) = match_cb {
                match_cb(&entry);
                break;
            }
        } else if let Some(other_cb) = &mut other_cb {
            other_cb(line.clone());
        }
    }
    found_credential
}

fn print_entry(c: &Credential) {
    let (Some(username), Some(password)) = (&c.username, &c.password) else { return };
    printf!("username={}\n", b(username));
    printf!("password={}\n", b(password));
}

fn rewrite_credential_file(path: &[u8], c: &Credential, extra: Option<Vec<u8>>, match_password: bool) {
    let r = the_repository();
    // lockTimeoutMS is a deprecated synonym of lockTimeout.
    let timeout_ms = r
        .config_get_int("credentialstore.locktimeout")
        .or_else(|| r.config_get_int("credentialstore.locktimeoutms"))
        .unwrap_or(1000);
    let mut lock = LockFile::new();
    if lock.hold_timeout(r, path, 0, timeout_ms.into()) < 0 {
        die_errno!("unable to get credential storage lock in {} ms", timeout_ms);
    }
    let fd = lock.fd();
    let mut print_line = |mut line: Vec<u8>| {
        line.push(b'\n');
        write_or_die(fd, &line);
    };
    if let Some(extra) = extra {
        print_line(extra);
    }
    parse_credential_file(path, c, None, Some(&mut print_line), match_password);
    if !lock.commit() {
        die_errno!("unable to write credential store");
    }
}

fn is_rfc3986_reserved_or_unreserved(ch: u8) -> bool {
    is_rfc3986_unreserved(ch) || b"!*'();:@&=+$,/?#[]".contains(&ch)
}

fn store_credential_file(path: &[u8], c: &Credential, [protocol, username, password]: [&[u8]; 3]) {
    let mut buf = [protocol, b"://"].concat();
    strbuf::addstr_urlencode(&mut buf, username, is_rfc3986_unreserved);
    buf.push(b':');
    strbuf::addstr_urlencode(&mut buf, password, is_rfc3986_unreserved);
    buf.push(b'@');
    if let Some(host) = &c.host {
        strbuf::addstr_urlencode(&mut buf, host, is_rfc3986_unreserved);
    }
    if let Some(path) = &c.path {
        buf.push(b'/');
        strbuf::addstr_urlencode(&mut buf, path, is_rfc3986_reserved_or_unreserved);
    }
    rewrite_credential_file(path, c, Some(buf), false);
}

fn exists(path: &[u8]) -> bool {
    access(path, libc::F_OK) == 0
}

fn store_credential(fns: &[Vec<u8>], c: &Credential) {
    // Sanity check that what we are storing is actually sensible.
    // In particular, we can't make a URL without a protocol field.
    // Without either a host or pathname (depending on the scheme),
    // we have no primary key. And without a username and password,
    // we are not actually storing a credential.
    let (Some(protocol), Some(username), Some(password)) = (&c.protocol, &c.username, &c.password) else { return };
    if c.host.is_none() && c.path.is_none() {
        return;
    }
    // Without any file, create the first.
    if let Some(path) = fns.iter().find(|path| exists(path)).or(fns.first()) {
        store_credential_file(path, c, [protocol, username, password]);
    }
}

fn remove_credential(fns: &[Vec<u8>], c: &Credential) {
    // Sanity check that we actually have something to match
    // against. The input we get is a restrictive pattern,
    // so technically a blank credential means "erase everything".
    // But it is too easy to accidentally send this, since it is equivalent
    // to empty input. So explicitly disallow it, and require that the
    // pattern have some actual content to match.
    if c.protocol.is_none() && c.host.is_none() && c.path.is_none() && c.username.is_none() {
        return;
    }
    for path in fns.iter().filter(|path| exists(path)) {
        rewrite_credential_file(path, c, None, true);
    }
}

fn lookup_credential(fns: &[Vec<u8>], c: &Credential) {
    for path in fns {
        if parse_credential_file(path, c, Some(print_entry), None, false) {
            return; // Found credential
        }
    }
}

const USAGE: &[&str] = &["git credential-store [<options>] <action>"];

pub fn cmd_credential_store(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let file: RefCell<OptString> = RefCell::new(None);
    let options = [opt_string(0, "file", &file, "path", "fetch and store credentials in <path>")];
    // SAFETY: takes no pointers.
    unsafe { libc::umask(0o077) };
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let [op] = &args[..] else { usage_with_options(USAGE, &options) };
    let fns: Vec<Vec<u8>> = match file.take() {
        Some(file) => vec![file],
        None => {
            interpolate_path(b"~/.git-credentials", false).into_iter().chain(xdg_config_home("credentials")).collect()
        }
    };
    if fns.is_empty() {
        die!("unable to set up default path; use --file");
    }
    let mut c = Credential::default();
    if c.read(&mut stdin(), CredentialOpType::Helper) < 0 {
        die!("unable to read credential");
    }
    match &op[..] {
        b"get" => lookup_credential(&fns, &c),
        b"erase" => remove_credential(&fns, &c),
        b"store" => store_credential(&fns, &c),
        _ => (), // Ignore unknown operation.
    }
    0
}
