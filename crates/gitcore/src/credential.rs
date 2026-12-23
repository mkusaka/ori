//! Credentials from helpers and from the user. Ported from credential.c.

use crate::abspath::is_absolute_path;
use crate::config::{KeyValueInfo, config_error_nonbool, git_config_bool, repo_config};
use crate::cstdlib::strtoumax;
use crate::prompt::{PROMPT_ASKPASS, PROMPT_ECHO, git_prompt};
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::stdio::Stream;
use crate::url::url_decode;
use crate::urlmatch::{UrlmatchCallbacks, UrlmatchConfig, UrlmatchItem, url_normalize, urlmatch_config_entry};
use crate::usage::b;
use crate::{sigchain, strbuf, trace2};
use std::time::{SystemTime, UNIX_EPOCH};

pub const TIME_MAX: u64 = u64::MAX;

/// The kind of operation, which decides about the capabilities that are
/// announced: at each stage only those that the previous stage supported.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CredentialOpType {
    /// An external (`git credential fill`) or internal (HTTP) request.
    Initial,
    /// The call to the credential helper.
    Helper,
    /// The response we are providing.
    Response,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CredentialCapability {
    pub request_initial: bool,
    pub request_helper: bool,
    pub response: bool,
}

impl CredentialCapability {
    fn set(&mut self, op_type: CredentialOpType) {
        match op_type {
            CredentialOpType::Initial => self.request_initial = true,
            CredentialOpType::Helper => self.request_helper = true,
            CredentialOpType::Response => self.response = true,
        }
    }

    /// `credential_has_capability()`: whether each previous step indicated
    /// that it had the capability.
    pub fn has(&self, op_type: CredentialOpType) -> bool {
        match op_type {
            CredentialOpType::Initial => false,
            CredentialOpType::Helper => self.request_initial,
            CredentialOpType::Response => self.request_initial && self.request_helper,
        }
    }

    fn announce(&self, name: &str, fp: &mut Stream) {
        if self.request_initial {
            fp.printf(format_args!("capability {name}\n"));
        }
    }
}

/// A login with its context. The fields mean the same as in the helper
/// protocol.
#[derive(Clone)]
pub struct Credential {
    /// Filled from the configuration before helpers are consulted.
    pub helpers: Vec<Vec<u8>>,
    /// Values of the WWW-Authenticate headers of a response, in order.
    pub wwwauth_headers: Vec<Vec<u8>>,
    /// Received from helpers.
    pub state_headers: Vec<Vec<u8>>,
    pub state_headers_to_send: Vec<Vec<u8>>,
    /// For the HTTP code, to re-fold continuation lines.
    pub header_is_last_match: bool,
    pub approved: bool,
    pub ephemeral: bool,
    pub configured: bool,
    pub multistage: bool,
    pub quit: bool,
    pub use_http_path: bool,
    pub username_from_proto: bool,
    pub sanitize_prompt: bool,
    pub protect_protocol: bool,
    pub capa_authtype: CredentialCapability,
    pub capa_state: CredentialCapability,
    pub username: Option<Vec<u8>>,
    pub password: Option<Vec<u8>>,
    pub credential: Option<Vec<u8>>,
    pub protocol: Option<Vec<u8>>,
    pub host: Option<Vec<u8>>,
    pub path: Option<Vec<u8>>,
    pub oauth_refresh_token: Option<Vec<u8>>,
    pub password_expiry_utc: u64,
    /// If this is `None`, libcurl is free to negotiate any scheme it likes.
    pub authtype: Option<Vec<u8>>,
}

impl Default for Credential {
    /// `CREDENTIAL_INIT`
    fn default() -> Credential {
        Credential {
            helpers: Vec::new(),
            wwwauth_headers: Vec::new(),
            state_headers: Vec::new(),
            state_headers_to_send: Vec::new(),
            header_is_last_match: false,
            approved: false,
            ephemeral: false,
            configured: false,
            multistage: false,
            quit: false,
            use_http_path: false,
            username_from_proto: false,
            sanitize_prompt: true,
            protect_protocol: true,
            capa_authtype: CredentialCapability::default(),
            capa_state: CredentialCapability::default(),
            username: None,
            password: None,
            credential: None,
            protocol: None,
            host: None,
            path: None,
            oauth_refresh_token: None,
            password_expiry_utc: TIME_MAX,
            authtype: None,
        }
    }
}

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether the configuration of a pattern that is no full URL applies.
fn match_partial_url(url: &[u8], c: &Credential) -> bool {
    match Credential::from_url_1(url, true, false) {
        Ok(want) => want.matches(c, false),
        Err(_) => {
            warning!("skipping credential lookup for key: credential.{}", b(url));
            false
        }
    }
}

impl UrlmatchCallbacks<KeyValueInfo> for Credential {
    fn collect(&mut self, var: &[u8], value: Option<&[u8]>, _: &KeyValueInfo) -> i32 {
        let Some(key) = var.strip_prefix(b"credential.") else { return 0 };
        let Some(value) = value else { return config_error_nonbool(var) };
        let boolean = || git_config_bool(var, Some(value));
        match key {
            b"helper" if value.is_empty() => self.helpers.clear(),
            b"helper" => self.helpers.push(value.to_vec()),
            b"username" if !self.username_from_proto => self.username = Some(value.to_vec()),
            b"usehttppath" => self.use_http_path = boolean(),
            b"sanitizeprompt" => self.sanitize_prompt = boolean(),
            b"protectprotocol" => self.protect_protocol = boolean(),
            _ => (),
        }
        0
    }

    fn select(&self, _: &UrlmatchItem, _: &UrlmatchItem) -> i32 {
        0
    }

    fn fallback_match(&mut self, url: &[u8]) -> bool {
        match_partial_url(url, self)
    }
}

impl Credential {
    /// `credential_next_state()`: has to be called exactly once between
    /// filling and writing.
    pub fn next_state(&mut self) {
        self.state_headers_to_send = std::mem::take(&mut self.state_headers);
    }

    pub fn clear_secrets(&mut self) {
        self.password = None;
        self.credential = None;
    }

    pub fn set_all_capabilities(&mut self, op_type: CredentialOpType) {
        self.capa_authtype.set(op_type);
        self.capa_state.set(op_type);
    }

    pub fn announce_capabilities(&self, fp: &mut Stream) {
        fp.write(b"version 0\n");
        self.capa_authtype.announce("authtype", fp);
        self.capa_state.announce("state", fp);
    }

    /// `credential_match(self, have, match_password)`
    pub fn matches(&self, have: &Credential, match_password: bool) -> bool {
        let check = |want: &Option<Vec<u8>>, have: &Option<Vec<u8>>| want.is_none() || want == have;
        check(&self.protocol, &have.protocol)
            && check(&self.host, &have.host)
            && check(&self.path, &have.path)
            && check(&self.username, &have.username)
            && (!match_password || check(&self.password, &have.password))
            && (!match_password || check(&self.credential, &have.credential))
    }

    fn is_complete(&self) -> bool {
        self.username.is_some() && self.password.is_some() || self.credential.is_some()
    }

    fn apply_config(&mut self, r: Option<&'static Repository>) {
        if self.host.is_none() {
            die!("refusing to work with credential missing host field");
        }
        let Some(protocol) = &self.protocol else {
            die!("refusing to work with credential missing protocol field");
        };
        let is_http = protocol == b"https" || protocol == b"http";
        if self.configured {
            return;
        }
        let mut config = UrlmatchConfig {
            section: b"credential".to_vec(),
            url: url_normalize(&self.format()).ok(),
            ..UrlmatchConfig::default()
        };
        repo_config(r, &mut |var, value, kvi| urlmatch_config_entry(var, value, kvi, &mut config, self));
        self.configured = true;
        if !self.use_http_path && is_http {
            self.path = None;
        }
    }

    fn describe(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let Some(protocol) = &self.protocol else { return out };
        addf!(out, "{}://", b(protocol));
        if let Some(username) = self.username.as_ref().filter(|u| !u.is_empty()) {
            addf!(out, "{}@", b(username));
        }
        out.extend_from_slice(self.host.as_deref().unwrap_or_default());
        if let Some(path) = &self.path {
            addf!(out, "/{}", b(path));
        }
        out
    }

    /// Like [`Self::describe`], but as a valid URL.
    fn format(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let Some(protocol) = &self.protocol else { return out };
        addf!(out, "{}://", b(protocol));
        if let Some(username) = self.username.as_ref().filter(|u| !u.is_empty()) {
            strbuf::add_percentencode(&mut out, username, strbuf::ENCODE_SLASH);
            out.push(b'@');
        }
        if let Some(host) = &self.host {
            strbuf::add_percentencode(&mut out, host, strbuf::ENCODE_HOST_AND_PORT);
        }
        if let Some(path) = &self.path {
            out.push(b'/');
            strbuf::add_percentencode(&mut out, path, 0);
        }
        out
    }

    fn ask_one(&self, what: &str, flags: u32) -> Vec<u8> {
        let desc = if self.sanitize_prompt { self.format() } else { self.describe() };
        let prompt = if desc.is_empty() { xstrfmt!("{}: ", what) } else { xstrfmt!("{} for '{}': ", what, b(&desc)) };
        git_prompt(&prompt, flags)
    }

    /// Returns false if the user must not be asked.
    fn getpass(&mut self, r: &'static Repository) -> bool {
        if r.config_get_maybe_bool("credential.interactive") == Some(false)
            || r.config_get_string("credential.interactive").is_some_and(|v| v == b"never")
        {
            trace2::data_intmax("credential", Some(r), "interactive/skipped", 1);
            return false;
        }
        trace2::region_enter("credential", "interactive", Some(r));
        if self.username.is_none() {
            self.username = Some(self.ask_one("Username", PROMPT_ASKPASS | PROMPT_ECHO));
        }
        if self.password.is_none() {
            self.password = Some(self.ask_one("Password", PROMPT_ASKPASS));
        }
        trace2::region_leave("credential", "interactive", Some(r));
        true
    }

    /// `credential_read()`: reads up to an empty line. Returns -1 after
    /// complaining about malformed input.
    pub fn read(&mut self, fp: &mut Stream, op_type: CredentialOpType) -> i32 {
        let mut line = Vec::new();
        while strbuf::getline(&mut line, fp) {
            if line.is_empty() {
                break;
            }
            // Text ends at a NUL, as in C.
            let text = line.split(|&c| c == 0).next().unwrap_or_default();
            let Some(eq) = text.iter().position(|&c| c == b'=') else {
                warning!("invalid credential line: {}", b(text));
                return -1;
            };
            let (key, value) = (&text[..eq], &text[eq + 1..]);
            let string = || Some(value.to_vec());
            match key {
                b"username" => {
                    self.username = string();
                    self.username_from_proto = true;
                }
                b"password" => self.password = string(),
                b"credential" => self.credential = string(),
                b"protocol" => self.protocol = string(),
                b"host" => self.host = string(),
                b"path" => self.path = string(),
                b"ephemeral" => self.ephemeral = git_config_bool(b"ephemeral", Some(value)),
                b"wwwauth[]" => self.wwwauth_headers.push(value.to_vec()),
                b"state[]" => self.state_headers.push(value.to_vec()),
                b"capability[]" => match value {
                    b"authtype" => self.capa_authtype.set(op_type),
                    b"state" => self.capa_state.set(op_type),
                    _ => (),
                },
                b"continue" => self.multistage = git_config_bool(b"continue", Some(value)),
                b"password_expiry_utc" => {
                    let expiry = strtoumax(value).0;
                    self.password_expiry_utc = if expiry == 0 { TIME_MAX } else { expiry };
                }
                b"oauth_refresh_token" => self.oauth_refresh_token = string(),
                b"authtype" => self.authtype = string(),
                b"url" => self.set_from_url(value),
                b"quit" => self.quit = git_config_bool(b"quit", Some(value)),
                // Ignore other lines; we don't know what they mean, but this
                // future-proofs us when later versions of git do learn new
                // lines, and the helpers are updated to match.
                _ => (),
            }
        }
        0
    }

    fn write_item(&self, fp: &mut Stream, key: &str, value: &[u8]) {
        // C flushes every stream at exit, but the caller may have locked this one.
        if value.contains(&b'\n') {
            fp.flush();
            die!("credential value for {} contains newline", key);
        }
        if self.protect_protocol && value.contains(&b'\r') {
            fp.flush();
            die!(
                "credential value for {} contains carriage return\nIf this is intended, set `credential.protectProtocol=false`",
                key
            );
        }
        fp.printf(format_args!("{}={}\n", key, b(value)));
    }

    /// `credential_write()`
    pub fn write(&self, fp: &mut Stream, op_type: CredentialOpType) {
        let (authtype, state) = (self.capa_authtype.has(op_type), self.capa_state.has(op_type));
        let mut item = |key: &str, value: &Option<Vec<u8>>, required: bool| match value {
            Some(value) => self.write_item(fp, key, value),
            None if required => BUG!("credential value for {} is missing", key),
            None => (),
        };
        let one = Some(b"1".to_vec());
        if authtype {
            item("capability[]", &Some(b"authtype".to_vec()), false);
        }
        if state {
            item("capability[]", &Some(b"state".to_vec()), false);
        }
        if authtype {
            item("authtype", &self.authtype, false);
            item("credential", &self.credential, false);
            if self.ephemeral {
                item("ephemeral", &one, false);
            }
        }
        item("protocol", &self.protocol, true);
        item("host", &self.host, true);
        item("path", &self.path, false);
        item("username", &self.username, false);
        item("password", &self.password, false);
        item("oauth_refresh_token", &self.oauth_refresh_token, false);
        if self.password_expiry_utc != TIME_MAX {
            item("password_expiry_utc", &Some(self.password_expiry_utc.to_string().into_bytes()), false);
        }
        for value in &self.wwwauth_headers {
            item("wwwauth[]", &Some(value.clone()), false);
        }
        if state {
            if self.multistage {
                item("continue", &one, false);
            }
            for value in &self.state_headers_to_send {
                item("state[]", &Some(value.clone()), false);
            }
        }
    }

    fn run_helper(&mut self, cmd: &[u8], want_output: bool) -> i32 {
        let mut helper = ChildProcess::new();
        helper.arg(cmd);
        helper.use_shell = true;
        helper.in_ = -1;
        if want_output {
            helper.out = -1;
        } else {
            helper.no_stdout = true;
        }
        if start_command(&mut helper) < 0 {
            return -1;
        }
        let mut fp = Stream::from_fd(helper.in_);
        sigchain::push_ignore(libc::SIGPIPE);
        self.write(&mut fp, if want_output { CredentialOpType::Helper } else { CredentialOpType::Response });
        fp.close();
        sigchain::pop(libc::SIGPIPE);
        if want_output {
            let mut fp = Stream::from_fd(helper.out);
            let r = self.read(&mut fp, CredentialOpType::Helper);
            fp.close();
            if r < 0 {
                finish_command(&mut helper);
                return -1;
            }
        }
        if finish_command(&mut helper) != 0 { -1 } else { 0 }
    }

    fn run_operation(&mut self, helper: &[u8], operation: &str) -> i32 {
        let cmd = match helper.strip_prefix(b"!") {
            Some(cmd) => cmd.to_vec(),
            None if is_absolute_path(helper) => helper.to_vec(),
            None => [b"git credential-", helper].concat(),
        };
        self.run_helper(&xstrfmt!("{} {}", b(&cmd), operation), operation == "get")
    }

    /// `credential_fill()`: gets either username and password or a credential
    /// from helpers or the user. Dies if that is not possible.
    /// `all_capabilities` is for internal users that can deal with all of
    /// them.
    pub fn fill(&mut self, r: &'static Repository, all_capabilities: bool) {
        if self.is_complete() {
            return;
        }
        self.next_state();
        self.multistage = false;
        self.apply_config(Some(r));
        if all_capabilities {
            self.set_all_capabilities(CredentialOpType::Initial);
        }
        for i in 0..self.helpers.len() {
            let helper = self.helpers[i].clone();
            self.run_operation(&helper, "get");
            if self.password_expiry_utc < now() {
                // The rest stays: callers may still write a credential whose
                // secrets have expired.
                self.clear_secrets();
                self.password_expiry_utc = TIME_MAX;
            }
            if self.is_complete() {
                self.wwwauth_headers.clear();
                return;
            }
            if self.quit {
                die!("credential helper '{}' told us to quit", b(&helper));
            }
        }
        if !self.getpass(r) {
            die!("unable to get password from user");
        }
    }

    /// `credential_approve()`: lets helpers store what turned out to work.
    pub fn approve(&mut self, r: &'static Repository) {
        if self.approved || !self.is_complete() || self.password_expiry_utc < now() {
            return;
        }
        self.next_state();
        self.apply_config(Some(r));
        for helper in self.helpers.clone() {
            self.run_operation(&helper, "store");
        }
        self.approved = true;
    }

    /// `credential_reject()`: lets helpers forget what did not work, and
    /// readies the credential for another [`Self::fill`].
    pub fn reject(&mut self, r: &'static Repository) {
        self.next_state();
        self.apply_config(Some(r));
        for helper in self.helpers.clone() {
            self.run_operation(&helper, "erase");
        }
        self.clear_secrets();
        self.username = None;
        self.oauth_refresh_token = None;
        self.password_expiry_utc = TIME_MAX;
        self.approved = false;
    }

    /// Potentially-partial URLs can, but do not have to, contain
    ///
    /// - a protocol (or scheme) of the form `<protocol>://`
    /// - a host name (the part after the protocol and before the first slash
    ///   after that, if any)
    /// - a user name and potentially a password (as `<user>[:<password>]@`
    ///   part of the host name)
    /// - a path (the part after the host name, if any, starting with the slash)
    ///
    /// Missing parts will be left unset. Thus, `https://` will have only the
    /// protocol set, `example.com` only the host name, and `/git` only the
    /// path.
    ///
    /// Note that an empty host name in an otherwise fully-qualified URL (e.g.
    /// `cert:///path/to/cert.pem`) will be treated as unset if we expect the
    /// URL to be potentially partial, and only then (otherwise, the empty
    /// string is used).
    ///
    /// The error holds the parts nevertheless.
    fn from_url_1(url: &[u8], allow_partial_url: bool, quiet: bool) -> Result<Credential, Box<Credential>> {
        let mut c = Credential::default();
        let find = |s: &[u8], ch: u8| s.iter().position(|&c| c == ch);
        // Match one of:
        //   (1) proto://<host>/...
        //   (2) proto://<user>@<host>/...
        //   (3) proto://<user>:<pass>@<host>/...
        let proto_end = url.windows(3).position(|w| w == b"://");
        if !allow_partial_url && proto_end.is_none_or(|end| end == 0) {
            if !quiet {
                warning!("url has no scheme: {}", b(url));
            }
            return Err(Box::new(c));
        }
        let cp = &url[proto_end.map_or(0, |end| end + 3)..];
        let (at, colon) = (find(cp, b'@'), find(cp, b':'));
        // A query or fragment marker before the slash ends the host portion.
        // We'll just continue to call this "slash" for simplicity. Notably our
        // "trim leading slashes" part won't skip over this part of the path,
        // but that's what we'd want.
        let slash = cp.iter().position(|c| b"/?#".contains(c)).unwrap_or(cp.len());
        let mut host = 0;
        if let Some(at) = at.filter(|&at| slash > at) {
            host = at + 1;
            let user_end = colon.filter(|&colon| at > colon);
            let username = url_decode(&cp[..user_end.unwrap_or(at)]);
            c.username_from_proto = !username.is_empty();
            c.username = Some(username);
            c.password = user_end.map(|colon| url_decode(&cp[colon + 1..at]));
        }
        c.protocol = proto_end.filter(|&end| end > 0).map(|end| url[..end].to_vec());
        if !allow_partial_url || slash > host {
            c.host = Some(url_decode(&cp[host..slash]));
        }
        // Trim leading and trailing slashes from path
        let path = &cp[slash..];
        let path = &path[path.iter().take_while(|&&c| c == b'/').count()..];
        if !path.is_empty() {
            let mut path = url_decode(path);
            while path.len() > 1 && path.last() == Some(&b'/') {
                path.pop();
            }
            c.path = Some(path);
        }
        let bad = [
            ("username", &c.username),
            ("password", &c.password),
            ("protocol", &c.protocol),
            ("host", &c.host),
            ("path", &c.path),
        ]
        .iter()
        .find(|(_, value)| value.as_ref().is_some_and(|v| v.contains(&b'\n')))
        .map(|(name, _)| *name);
        if let Some(name) = bad {
            if !quiet {
                warning!("url contains a newline in its {} component: {}", name, b(url));
            }
            return Err(Box::new(c));
        }
        Ok(c)
    }

    /// `credential_from_url_gently()`. The error holds whatever was parsed.
    pub fn from_url_gently(url: &[u8], quiet: bool) -> Result<Credential, Box<Credential>> {
        Credential::from_url_1(url, false, quiet)
    }

    /// `credential_from_url()`: replaces all contents. Dies if the URL cannot
    /// be parsed.
    pub fn set_from_url(&mut self, url: &[u8]) {
        match Credential::from_url_gently(url, false) {
            Ok(c) => *self = c,
            Err(_) => die!("credential url cannot be parsed: {}", b(url)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(url: &str, partial: bool) -> [Option<String>; 5] {
        let c = Credential::from_url_1(url.as_bytes(), partial, true).unwrap_or_else(|_| panic!("{url}"));
        [c.protocol, c.username, c.password, c.host, c.path].map(|v| v.map(|v| String::from_utf8(v).unwrap()))
    }

    #[test]
    fn urls() {
        let s = |v: [&str; 5]| v.map(|v| (v != "-").then(|| v.to_owned()));
        assert_eq!(parts("https://h/", false), s(["https", "-", "-", "h", "-"]));
        assert_eq!(parts("https://u@h:1/p//", false), s(["https", "u", "-", "h:1", "p"]));
        assert_eq!(parts("https://u:p%40@h?q", false), s(["https", "u", "p@", "h", "?q"]));
        assert_eq!(parts("https://h/a@b", false), s(["https", "-", "-", "h", "a@b"]));
        assert_eq!(parts("https://u@h:p@x", false), s(["https", "u", "-", "h:p@x", "-"]));
        assert_eq!(parts("cert:///a/b", false), s(["cert", "-", "-", "", "a/b"]));
        assert_eq!(parts("cert:///a/b", true), s(["cert", "-", "-", "-", "a/b"]));
        assert_eq!(parts("example.com", true), s(["-", "-", "-", "example.com", "-"]));
        assert_eq!(parts("/git", true), s(["-", "-", "-", "-", "git"]));
        assert!(Credential::from_url_gently(b"no scheme", true).is_err());
        assert!(Credential::from_url_gently(b"://h", true).is_err());
        assert!(Credential::from_url_gently(b"https://h/%0a", true).is_err());
    }
}
