//! `name <email> date` identification lines. Ported from ident.c.
//
// Copyright (C) 2005 Linus Torvalds

use crate::config::{config_error_nonbool, git_config_bool};
use crate::ctype::isspace;
use crate::mailmap::Mailmap;
use crate::strbuf;
use crate::usage::b;
use crate::wrapper::*;
use std::ffi::CStr;
use std::sync::{Mutex, MutexGuard};

pub const IDENT_STRICT: u32 = 1;
pub const IDENT_NO_DATE: u32 = 2;
pub const IDENT_NO_NAME: u32 = 4;

const NAME_GIVEN: u32 = 1;
const MAIL_GIVEN: u32 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WantIdent {
    Blank,
    Author,
    Committer,
}

struct State {
    default_name: Vec<u8>,
    default_email: Vec<u8>,
    default_date: Vec<u8>,
    author_name: Vec<u8>,
    author_email: Vec<u8>,
    committer_name: Vec<u8>,
    committer_email: Vec<u8>,
    default_email_is_bogus: bool,
    default_name_is_bogus: bool,
    use_config_only: bool,
    committer_given: u32,
    author_given: u32,
    config_given: u32,
}

static STATE: Mutex<State> = Mutex::new(State {
    default_name: Vec::new(),
    default_email: Vec::new(),
    default_date: Vec::new(),
    author_name: Vec::new(),
    author_email: Vec::new(),
    committer_name: Vec::new(),
    committer_email: Vec::new(),
    default_email_is_bogus: false,
    default_name_is_bogus: false,
    use_config_only: false,
    committer_given: 0,
    author_given: 0,
    config_given: 0,
});

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

struct Passwd {
    name: Vec<u8>,
    gecos: Vec<u8>,
}

/// The entry of the current user and whether it had to be made up.
fn xgetpwuid_self() -> (Passwd, bool) {
    // SAFETY: getpwuid() returns null or a record with valid C strings, which
    // are copied before any other call.
    unsafe {
        crate::usage::set_errno(0);
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() {
            return (Passwd { name: b"unknown".to_vec(), gecos: b"Unknown".to_vec() }, true);
        }
        let text =
            |p: *const libc::c_char| if p.is_null() { Vec::new() } else { CStr::from_ptr(p).to_bytes().to_vec() };
        (Passwd { name: text((*pw).pw_name), gecos: text((*pw).pw_gecos) }, false)
    }
}

fn copy_gecos(w: &Passwd, name: &mut Vec<u8>) {
    // Fields after a comma are phone numbers and the like, and `&` stands
    // for the capitalized login name.
    for &c in w.gecos.iter().take_while(|&&c| c != b',') {
        if c == b'&' {
            if let Some((&first, rest)) = w.name.split_first() {
                name.push(first.to_ascii_uppercase());
                name.extend_from_slice(rest);
            }
        } else {
            name.push(c);
        }
    }
}

fn add_mailname_host(buf: &mut Vec<u8>) -> bool {
    let Some(mut f) = fopen_or_warn(b"/etc/mailname") else { return false };
    let mut line = Vec::new();
    if !strbuf::getline(&mut line, &mut f) {
        if f.error() {
            warning_errno!("cannot read /etc/mailname");
        }
        return false;
    }
    buf.extend_from_slice(&line);
    true
}

fn canonical_name(host: &[u8]) -> Option<Vec<u8>> {
    let host = cstr(host);
    // SAFETY: `hints` is a valid zeroed addrinfo; the result list is only
    // read before it is freed.
    unsafe {
        let mut hints: libc::addrinfo = std::mem::zeroed();
        hints.ai_flags = libc::AI_CANONNAME;
        let mut ai = std::ptr::null_mut();
        if libc::getaddrinfo(host.as_ptr(), std::ptr::null(), &hints, &mut ai) != 0 {
            return None;
        }
        let name = if ai.is_null() || (*ai).ai_canonname.is_null() {
            None
        } else {
            Some(CStr::from_ptr((*ai).ai_canonname).to_bytes().to_vec())
        };
        if !ai.is_null() {
            libc::freeaddrinfo(ai);
        }
        name.filter(|n| n.contains(&b'.'))
    }
}

/// Returns false if the name had to be made up.
fn add_domainname(out: &mut Vec<u8>) -> bool {
    let Some(host) = gethostname() else {
        warning_errno!("cannot get host name");
        out.extend_from_slice(b"(none)");
        return false;
    };
    if host.contains(&b'.') {
        out.extend_from_slice(&host);
    } else if let Some(name) = canonical_name(&host) {
        out.extend_from_slice(&name);
    } else {
        addf!(*out, "{}.(none)", b(&host));
        return false;
    }
    true
}

pub fn ident_default_name() -> Vec<u8> {
    let mut s = state();
    if s.config_given & NAME_GIVEN == 0 && s.default_name.is_empty() {
        let (pw, bogus) = xgetpwuid_self();
        s.default_name_is_bogus |= bogus;
        copy_gecos(&pw, &mut s.default_name);
        strbuf::trim(&mut s.default_name);
    }
    s.default_name.clone()
}

pub fn ident_default_email() -> Vec<u8> {
    let mut s = state();
    if s.config_given & MAIL_GIVEN == 0 && s.default_email.is_empty() {
        if let Some(email) = getenv("EMAIL").filter(|e| !e.is_empty()) {
            s.default_email = email;
            s.committer_given |= MAIL_GIVEN;
            s.author_given |= MAIL_GIVEN;
        } else {
            let (pw, bogus) = xgetpwuid_self();
            s.default_email_is_bogus |= bogus;
            s.default_email = pw.name;
            s.default_email.push(b'@');
            if !add_mailname_host(&mut s.default_email) && !add_domainname(&mut s.default_email) {
                s.default_email_is_bogus = true;
            }
        }
        strbuf::trim(&mut s.default_email);
    }
    s.default_email.clone()
}

fn ident_default_date() -> Vec<u8> {
    let mut s = state();
    if s.default_date.is_empty() {
        crate::date::datestamp(&mut s.default_date);
    }
    s.default_date.clone()
}

pub fn reset_ident_date() {
    state().default_date.clear();
}

fn crud(c: u8) -> bool {
    c <= 32 || matches!(c, b',' | b':' | b';' | b'<' | b'>' | b'"' | b'\\' | b'\'')
}

/// Strips crud from both ends and the delimiters from the middle.
fn add_without_crud(sb: &mut Vec<u8>, src: &[u8]) {
    let Some(start) = src.iter().position(|&c| !crud(c)) else { return };
    let end = src.iter().rposition(|&c| !crud(c)).map_or(start, |i| i + 1);
    sb.extend(src[start..end].iter().filter(|c| !matches!(c, b'\n' | b'<' | b'>')));
}

/// Fields of an ident line, borrowed from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdentSplit<'a> {
    pub name: &'a [u8],
    pub mail: &'a [u8],
    /// Timestamp and time zone; reflog readers may meet lines without them.
    pub date: Option<(&'a [u8], &'a [u8])>,
}

fn skip_space(s: &[u8]) -> &[u8] {
    &s[s.iter().take_while(|&&c| isspace(c)).count()..]
}

fn digits(s: &[u8]) -> usize {
    s.iter().take_while(|c| c.is_ascii_digit()).count()
}

/// `split_ident_line()`: `None` if name and mail cannot be found.
pub fn split_ident_line(line: &[u8]) -> Option<IdentSplit<'_>> {
    let text = &line[..line.iter().position(|&c| c == 0).unwrap_or(line.len())];
    let mail_begin = text.iter().position(|&c| c == b'<')? + 1;
    // The character right before `<` is assumed to be a space.
    let name_end = match mail_begin.checked_sub(2) {
        Some(last) => line[..=last].iter().rposition(|&c| !isspace(c)).map_or(0, |i| i + 1),
        None => 0,
    };
    let mail_end = mail_begin + line[mail_begin..].iter().position(|&c| c == b'>')?;
    let mut split = IdentSplit { name: &line[..name_end], mail: &line[mail_begin..mail_end], date: None };
    // Broken addresses may contain more ">", but timestamps never do.
    let last_gt = line.iter().rposition(|&c| c == b'>')?;
    let rest = skip_space(&line[last_gt + 1..]);
    let n = digits(rest);
    if n == 0 {
        return Some(split);
    }
    let (date, rest) = rest.split_at(n);
    let rest = skip_space(rest);
    if !matches!(rest.first(), Some(b'+' | b'-')) {
        return Some(split);
    }
    let n = digits(&rest[1..]);
    if n > 0 {
        split.date = Some((date, &rest[..=n]));
    }
    Some(split)
}

/// Returns the end of the replaced part minus the end of the line it had before, or 0
/// if nothing was replaced. `start..end` is the line without its header.
fn rewrite_ident_line(buf: &mut Vec<u8>, start: usize, end: usize, mailmap: &Mailmap) -> isize {
    let person = &buf[start..end];
    let Some(IdentSplit { mut name, mut mail, .. }) = split_ident_line(person) else { return 0 };
    let mail_end = mail.as_ptr() as usize - person.as_ptr() as usize + mail.len();
    if !mailmap.map_user(&mut mail, &mut name) {
        return 0;
    }
    let namemail = [name, b" <", mail, b">"].concat();
    buf.splice(start..start + mail_end + 1, namemail.iter().copied());
    // As in C this is one more than the difference of the lengths, so
    // apply_mailmap_to_header() misses the end of the headers after such a line.
    namemail.len() as isize - mail_end as isize
}

/// Replaces the identities in the lines that start with one of `header` (which include
/// the space after the keyword) of a commit or tag.
pub fn apply_mailmap_to_header(buf: &mut Vec<u8>, header: &[&[u8]], mailmap: &Mailmap) {
    let line_end = |buf: &[u8], from: usize| {
        buf[from..].iter().position(|&c| c == b'\n' || c == 0).map_or(buf.len(), |len| from + len)
    };
    let mut offset = 0;
    while !matches!(buf.get(offset), None | Some(0 | b'\n')) {
        let end = line_end(buf, offset);
        let found = header.iter().find(|header| buf[offset..].starts_with(header));
        offset = match found {
            Some(header) => end.wrapping_add_signed(rewrite_ident_line(buf, offset + header.len(), end, mailmap)),
            None => end,
        };
        if buf.get(offset) == Some(&b'\n') {
            offset += 1;
        }
    }
}

fn ident_env_hint(whose: WantIdent) {
    match whose {
        WantIdent::Author => eprintf!(_("Author identity unknown\n")),
        WantIdent::Committer => eprintf!(_("Committer identity unknown\n")),
        WantIdent::Blank => {}
    }
    eprintf!(_(
        "\n*** Please tell me who you are.\n\nRun\n\n  git config --global user.email \"you@example.com\"\n  git config --global user.name \"Your Name\"\n\nto set your account's default identity.\nOmit --global to set the identity only in this repository.\n\n"
    ));
}

pub fn fmt_ident(
    name: Option<&[u8]>,
    email: Option<&[u8]>,
    whose: WantIdent,
    date_str: Option<&[u8]>,
    flag: u32,
) -> Vec<u8> {
    let strict = flag & IDENT_STRICT != 0;
    let want_name = flag & IDENT_NO_NAME == 0;
    let configured = |author: fn(&State) -> &Vec<u8>, committer: fn(&State) -> &Vec<u8>| {
        let s = state();
        let v = match whose {
            WantIdent::Author => author(&s).clone(),
            WantIdent::Committer => committer(&s).clone(),
            WantIdent::Blank => Vec::new(),
        };
        Some(v).filter(|v| !v.is_empty())
    };
    let detection_disabled = |bit: u32| {
        let s = state();
        strict && s.use_config_only && s.config_given & bit == 0
    };

    let email = email.map(<[u8]>::to_vec).or_else(|| configured(|s| &s.author_email, |s| &s.committer_email));
    let email = email.unwrap_or_else(|| {
        if detection_disabled(MAIL_GIVEN) {
            ident_env_hint(whose);
            die!("no email was given and auto-detection is disabled");
        }
        let email = ident_default_email();
        if strict && state().default_email_is_bogus {
            ident_env_hint(whose);
            die!("unable to auto-detect email address (got '{}')", b(&email));
        }
        email
    });
    let mut ident = Vec::new();
    if want_name {
        let mut using_default = false;
        let name = name.map(<[u8]>::to_vec).or_else(|| configured(|s| &s.author_name, |s| &s.committer_name));
        let mut name = name.unwrap_or_else(|| {
            if detection_disabled(NAME_GIVEN) {
                ident_env_hint(whose);
                die!("no name was given and auto-detection is disabled");
            }
            let name = ident_default_name();
            using_default = true;
            if strict && state().default_name_is_bogus {
                ident_env_hint(whose);
                die!("unable to auto-detect name (got '{}')", b(&name));
            }
            name
        });
        if name.is_empty() {
            if strict {
                if using_default {
                    ident_env_hint(whose);
                }
                die!("empty ident name (for <{}>) not allowed", b(&email));
            }
            name = xgetpwuid_self().0.name;
        }
        if strict && name.iter().all(|&c| crud(c)) {
            die!("name consists only of disallowed characters: {}", b(&name));
        }
        add_without_crud(&mut ident, &name);
        ident.extend_from_slice(b" <");
    }
    add_without_crud(&mut ident, &email);
    if want_name {
        ident.push(b'>');
    }
    if flag & IDENT_NO_DATE == 0 {
        ident.push(b' ');
        match date_str.filter(|d| !d.is_empty()) {
            Some(d) => {
                if !crate::date::parse_date(d, &mut ident) {
                    die!("invalid date format: {}", b(d));
                }
            }
            None => ident.extend_from_slice(&ident_default_date()),
        }
    }
    ident
}

pub fn fmt_name(whose: WantIdent) -> Vec<u8> {
    let (name, email) = match whose {
        WantIdent::Blank => (None, None),
        WantIdent::Author => (getenv("GIT_AUTHOR_NAME"), getenv("GIT_AUTHOR_EMAIL")),
        WantIdent::Committer => (getenv("GIT_COMMITTER_NAME"), getenv("GIT_COMMITTER_EMAIL")),
    };
    fmt_ident(name.as_deref(), email.as_deref(), whose, None, IDENT_STRICT | IDENT_NO_DATE)
}

pub fn git_author_info(flag: u32) -> Vec<u8> {
    let (name, email) = (getenv("GIT_AUTHOR_NAME"), getenv("GIT_AUTHOR_EMAIL"));
    state().author_given |= given(name.is_some(), email.is_some());
    let date = getenv("GIT_AUTHOR_DATE");
    fmt_ident(name.as_deref(), email.as_deref(), WantIdent::Author, date.as_deref(), flag)
}

pub fn git_committer_info(flag: u32) -> Vec<u8> {
    let (name, email) = (getenv("GIT_COMMITTER_NAME"), getenv("GIT_COMMITTER_EMAIL"));
    state().committer_given |= given(name.is_some(), email.is_some());
    let date = getenv("GIT_COMMITTER_DATE");
    fmt_ident(name.as_deref(), email.as_deref(), WantIdent::Committer, date.as_deref(), flag)
}

fn given(name: bool, mail: bool) -> u32 {
    (if name { NAME_GIVEN } else { 0 }) | (if mail { MAIL_GIVEN } else { 0 })
}

pub fn committer_ident_sufficiently_given() -> bool {
    state().committer_given & MAIL_GIVEN != 0
}

pub fn git_ident_config(var: &[u8], value: Option<&[u8]>) -> i32 {
    if var == b"user.useconfigonly" {
        state().use_config_only = git_config_bool(var, value);
        return 0;
    }
    let bit = if var.ends_with(b".name") { NAME_GIVEN } else { MAIL_GIVEN };
    if !matches!(
        var,
        b"author.name" | b"author.email" | b"committer.name" | b"committer.email" | b"user.name" | b"user.email"
    ) {
        return 0;
    }
    let Some(value) = value else { return config_error_nonbool(var) };
    let mut s = state();
    let slot = match var {
        b"author.name" => &mut s.author_name,
        b"author.email" => &mut s.author_email,
        b"committer.name" => &mut s.committer_name,
        b"committer.email" => &mut s.committer_email,
        b"user.name" => &mut s.default_name,
        _ => &mut s.default_email,
    };
    *slot = value.to_vec();
    if !var.starts_with(b"committer.") {
        s.author_given |= bit;
    }
    if !var.starts_with(b"author.") {
        s.committer_given |= bit;
    }
    s.config_given |= bit;
    0
}

/// Makes commands that only need some identity work without configuration.
pub fn prepare_fallback_ident(name: &[u8], email: &[u8]) {
    let mut s = state();
    let set = |key: &str, value: &[u8], given: &mut u32, bit: u32| {
        if *given & bit == 0 && getenv(key).is_none() {
            setenv(key, value);
            *given |= bit;
        }
    };
    set("GIT_AUTHOR_NAME", name, &mut s.author_given, NAME_GIVEN);
    set("GIT_AUTHOR_EMAIL", email, &mut s.author_given, MAIL_GIVEN);
    set("GIT_COMMITTER_NAME", name, &mut s.committer_given, NAME_GIVEN);
    set("GIT_COMMITTER_EMAIL", email, &mut s.committer_given, MAIL_GIVEN);
}

pub fn ident_cmp(a: &IdentSplit<'_>, b: &IdentSplit<'_>) -> std::cmp::Ordering {
    a.mail.cmp(b.mail).then_with(|| a.name.cmp(b.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split() {
        let s = split_ident_line(b"A U Thor <a@example.com> 1234567890 +0900").unwrap();
        assert_eq!((s.name, s.mail), (&b"A U Thor"[..], &b"a@example.com"[..]));
        assert_eq!(s.date, Some((&b"1234567890"[..], &b"+0900"[..])));
        let s = split_ident_line(b"<x> 12").unwrap();
        assert_eq!((s.name, s.mail, s.date), (&b""[..], &b"x"[..], None));
        let s = split_ident_line(b"N <a>b> 12 -0100").unwrap();
        assert_eq!((s.mail, s.date), (&b"a"[..], Some((&b"12"[..], &b"-0100"[..]))));
        assert!(split_ident_line(b"nobody").is_none());
        assert!(split_ident_line(b"N <open").is_none());
    }

    #[test]
    fn crud_is_removed() {
        let mut v = Vec::new();
        add_without_crud(&mut v, b" .,:;<a <b>\nc>\"\\'. ");
        assert_eq!(v, b".,:;a bc>\"\\'.".iter().copied().filter(|c| *c != b'>').collect::<Vec<_>>());
    }
}
