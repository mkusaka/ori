//! Only configured helpers are commands. All server-supplied data stays on
//! stdin, except for the sanitized prompt passed as a single askpass argument.
use super::{Credential, Metadata};
use crate::{Context, ExitStatus, Standalone, output_error};
use fori_core::{Error, Result, child};
use fori_repo::Config;
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
    time::SystemTime,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.repo.config, ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.cwd), ctx.out, args)
}
pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, &ctx.cwd, ctx.out, args)
}

fn execute(config: &Config, cwd: &Path, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    let [op] = args else { return Ok(ExitStatus::Usage) };
    let action = match op.as_bytes() {
        b"capability" => {
            out.write_all(b"version 0\ncapability authtype\ncapability state\n").map_err(output_error)?;
            return Ok(ExitStatus::Success);
        }
        b"fill" => "get",
        b"approve" => "store",
        b"reject" => "erase",
        _ => return Ok(ExitStatus::Usage),
    };
    validate(config)?;
    let mut c = Credential::read(&mut io::stdin().lock())?;
    let fill = action == "get";
    if action == "store" && (!c.full() || c.meta.expired()) {
        return Ok(ExitStatus::Success);
    }
    let mut protect = true;
    if !fill || !c.full() {
        let policy = Policy::new(config, &c)?;
        protect = policy.protect;
        policy.process(&mut c, cwd, action)?;
    }
    if fill {
        c.meta.next();
        out.write_all(&c.serialize(true, protect)?).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}

fn validate(config: &Config) -> Result<()> {
    for (_, key, _) in config.entries() {
        if let Some(rest) = key.strip_prefix(b"credential.")
            && rest.contains(&b'*')
            && rest.rsplitn(2, |&c| c == b'.').nth(1).and_then(wildcard).is_none()
        {
            return Err(Error::unsupported("wildcard credential URL pattern"));
        }
    }
    Ok(())
}

// Support a single leading DNS label, not shell globs or partial suffixes.
fn wildcard(scope: &[u8]) -> Option<(&[u8], &[u8])> {
    let (protocol, suffix) = if let Some(suffix) = scope.strip_prefix(b"https://*.") {
        (b"https".as_slice(), suffix)
    } else {
        (b"http".as_slice(), scope.strip_prefix(b"http://*.")?)
    };
    suffix.split(|&c| c == b'.').all(dns_label).then_some((protocol, suffix))
}

fn dns_label(label: &[u8]) -> bool {
    !label.is_empty() && label.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
}

struct Policy {
    helpers: Vec<Vec<u8>>,
    username: Option<Vec<u8>>,
    askpass: Option<OsString>,
    use_path: bool,
    sanitize: bool,
    protect: bool,
}
impl Policy {
    fn new(config: &Config, c: &Credential) -> Result<Self> {
        let mut protect = true;
        if c.host.is_none() {
            return Err(Error::invalid("refusing to work with credential missing host field"));
        }
        if c.protocol.is_none() {
            return Err(Error::invalid("refusing to work with credential missing protocol field"));
        }
        let mut helpers = Vec::new();
        let mut path = false;
        let mut sanitize = true;
        let mut username = None;
        for (_, key, value) in config.entries() {
            let Some(key) = key.strip_prefix(b"credential.") else { continue };
            let mut parts = key.rsplitn(2, |&b| b == b'.');
            let Some(name) = parts.next() else { continue };
            if let Some(scope) = parts.next()
                && !c.in_scope(scope)
            {
                continue;
            }
            match name {
                b"helper" => {
                    if let Some(h) = value.filter(|v| !v.is_empty()) {
                        helpers.push(h.to_vec());
                    } else {
                        helpers.clear();
                    }
                }
                b"username" => username = value,
                b"usehttppath" => path = fori_repo::config_boolean(value)?,
                b"sanitizeprompt" => sanitize = fori_repo::config_boolean(value)?,
                b"protectprotocol" => protect = fori_repo::config_boolean(value)?,
                _ => (),
            }
        }
        let askpass =
            if matches!(config.get("credential.interactive"), Some(b"never" | b"false" | b"0" | b"off" | b"no")) {
                None
            } else {
                env::var_os("GIT_ASKPASS")
                    .or_else(|| config.get("core.askpass").map(|v| OsStr::from_bytes(v).to_owned()))
                    .or_else(|| env::var_os("SSH_ASKPASS"))
                    .filter(|v| !v.is_empty())
            };
        Ok(Self { helpers, username: username.map(<[u8]>::to_vec), askpass, use_path: path, sanitize, protect })
    }
    fn process(&self, c: &mut Credential, cwd: &Path, action: &str) -> Result<()> {
        let fill = action == "get";
        c.meta.next();
        if fill {
            c.meta.more = false;
        }
        if c.username.is_none() {
            c.username.clone_from(&self.username);
        }
        if !self.use_path && matches!(c.protocol.as_deref(), Some(b"http" | b"https")) {
            c.path = None;
        }
        for h in &self.helpers {
            let request = c.serialize(false, self.protect)?;
            let mut cmd = helper(h, action)?;
            cmd.current_dir(cwd);
            let result = child::capture(cmd, &request)?;
            io::stderr().write_all(&result.stderr).map_err(output_error)?;
            // Helper shell snippets and arguments can contain credentials.
            child::report_signal(OsStr::new("credential helper"), result.status);
            if !fill {
                continue;
            }
            c.receive(&mut result.stdout.as_slice(), true)?;
            if c.meta.expired() {
                c.password = None;
                c.credential = None;
                c.meta.expiry = None;
            }
            if c.full() {
                c.meta.headers.clear();
                break;
            }
            if c.meta.quit {
                return Err(Error::invalid(format!(
                    "credential helper '{}' told us to quit",
                    String::from_utf8_lossy(h)
                )));
            }
        }
        if fill && !c.full() {
            let askpass = self.askpass.as_ref().ok_or_else(|| Error::invalid("unable to get password from user"))?;
            let _region = fori_core::trace::region("credential", "interactive");
            if c.username.is_none() {
                c.username = Some(c.ask(askpass, cwd, b"Username", self.sanitize)?);
            }
            if c.password.is_none() {
                c.password = Some(c.ask(askpass, cwd, b"Password", self.sanitize)?);
            }
        }
        Ok(())
    }
}

mod netrc;

struct Login {
    fields: Credential,
    using_netrc: bool,
    challenge: Vec<Vec<u8>>,
    policy: Policy,
    cwd: std::path::PathBuf,
}

pub(crate) fn http_login(
    config: &Config,
    cwd: &Path,
    url: &[u8],
) -> Result<Box<dyn fori_net::http_settings::Credentials>> {
    validate(config)?;
    let mut fields = Credential::default();
    if !fields.parse_url(url) || fields.host.as_deref().is_none_or(<[u8]>::is_empty) {
        return Err(Error::invalid("invalid credential URL"));
    }
    fields.serialize(false, true)?;
    let policy = Policy::new(config, &fields)?;
    Ok(Box::new(Login { fields, using_netrc: false, challenge: Vec::new(), policy, cwd: cwd.to_owned() }))
}

impl fori_net::http_settings::Credentials for Login {
    fn fill(&mut self, challenge: &[u8]) -> io::Result<Vec<u8>> {
        let c = &mut self.fields;
        if c.meta.more && c.meta.helper.state {
            // Keep the helper's opaque state and scheme, not the previous
            // round's token. Policy::process advances the state exactly once.
            c.credential = None;
            c.password = None;
        }
        // A same-origin discovery redirect can change the repository path.
        let challenged = super::split(challenge, 0);
        let challenge = if let Some((path, lines)) = challenged {
            let path = path.strip_prefix(b"/").unwrap_or(path);
            if path.is_empty() {
                c.path = None;
            } else if !super::decode(&mut c.path, path) {
                return Err(io::Error::other("invalid credential path"));
            }
            c.serialize(false, true).map_err(io::Error::other)?;
            lines
        } else {
            challenge
        };
        self.challenge = challenge.split(|&b| b == b'\n').filter(|s| !s.is_empty()).map(<[u8]>::to_vec).collect();
        let offered = |scheme: &[u8]| {
            self.challenge
                .iter()
                .any(|line| line.split(u8::is_ascii_whitespace).next().is_some_and(|s| s.eq_ignore_ascii_case(scheme)))
        };
        // Only an origin challenge, never a proxy or proactive helper fill. A rejected
        // file entry gets one ordinary fill without passing its secret to a helper.
        let file_attempt = std::mem::take(&mut self.using_netrc);
        if challenged.is_some()
            && !file_attempt
            && !c.meta.more
            && c.credential.is_none()
            && c.password.is_none()
            && offered(b"Basic")
            && let Some(value) = netrc::lookup(c)
        {
            self.using_netrc = true;
            return value;
        }
        if !c.full() {
            c.meta.initial.auth = true;
            c.meta.initial.state = true;
            c.meta.headers.clone_from(&self.challenge);
            self.policy.process(c, &self.cwd, "get").map_err(io::Error::other)?;
        }
        c.meta.headers.clear();
        // Only proactive auto has no challenge. Never substitute a password
        // when the server asked solely for a token, or vice versa.
        let offered = |scheme: &[u8]| self.challenge.is_empty() || offered(scheme);
        if let Some(token) = &c.credential {
            let scheme = match c.meta.auth.as_deref() {
                Some(s) if s.eq_ignore_ascii_case(b"Basic") => b"Basic".as_slice(),
                Some(s) if s.eq_ignore_ascii_case(b"Bearer") => b"Bearer",
                Some(s)
                    if c.meta.helper.state
                        && !self.challenge.is_empty()
                        && !s.is_empty()
                        && s.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
                        && ![b"Digest".as_slice(), b"Negotiate", b"NTLM"]
                            .iter()
                            .any(|name| s.eq_ignore_ascii_case(name)) =>
                {
                    s
                }
                _ => return Err(io::Error::other("unsupported HTTP credential type")),
            };
            let body = token.split(|&b| b == b'=').next().unwrap_or_default();
            if !c.meta.helper.auth
                || !offered(scheme)
                || body.is_empty()
                || !body.iter().all(|b| {
                    b.is_ascii_alphanumeric() || b"+/".contains(b) || scheme != b"Basic" && b"-._~".contains(b)
                })
                || !token.iter().skip(body.len()).all(|&b| b == b'=')
            {
                return Err(io::Error::other("invalid HTTP helper credential"));
            }
            return Ok([scheme, b" ", token].concat());
        }
        if !offered(b"Basic") {
            return Err(io::Error::other("HTTP Bearer authentication requires a credential helper token"));
        }
        let (Some(user), Some(password)) = (&c.username, &c.password) else {
            return Err(io::Error::other("HTTP Basic authentication requires username and password"));
        };
        if user.contains(&b':') || user.iter().chain(password).any(u8::is_ascii_control) {
            return Err(io::Error::other("invalid Basic credentials"));
        }
        fori_net::http_settings::basic(&[user.as_slice(), b":", password].concat())
    }
    fn continues(&self) -> bool {
        self.using_netrc || self.fields.meta.more && self.fields.meta.helper.state
    }
    fn finish(&mut self, accepted: bool) -> io::Result<()> {
        if self.using_netrc {
            return Ok(());
        }
        self.fields.meta.initial = self.fields.meta.helper;
        if !accepted {
            self.fields.meta.headers.clone_from(&self.challenge);
        }
        if accepted && self.fields.meta.ephemeral {
            return Ok(());
        }
        self.policy
            .process(&mut self.fields, &self.cwd, if accepted { "store" } else { "erase" })
            .map_err(io::Error::other)
    }
}

fn helper(h: &[u8], action: &str) -> Result<Command> {
    let mut cmd = Command::new("/bin/sh");
    let mut script = Vec::new();
    let builtin = matches!(h.split(u8::is_ascii_whitespace).next(), Some(b"store" | b"cache"));
    if let Some(raw) = h.strip_prefix(b"!") {
        script.extend_from_slice(raw);
    } else if h.starts_with(b"/") {
        script.extend_from_slice(h);
    } else {
        script.extend_from_slice(if builtin { b"\"$0\" credential-" } else { b"git-credential-" });
        script.extend_from_slice(h);
    }
    script.push(b' ');
    script.extend_from_slice(action.as_bytes());
    cmd.arg("-c").arg(OsStr::from_bytes(&script));
    if builtin {
        cmd.arg(env::current_exe().map_err(|e| Error::io("find", "fori", e))?);
    }
    Ok(cmd)
}

impl Metadata {
    fn next(&mut self) {
        self.send = std::mem::take(&mut self.state);
    }
    fn expired(&self) -> bool {
        self.expiry.is_some_and(|t| {
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).is_ok_and(|now| t < now.as_secs())
        })
    }
}

impl Credential {
    fn full(&self) -> bool {
        self.credential.is_some() || (self.username.is_some() && self.password.is_some())
    }
    fn in_scope(&self, scope: &[u8]) -> bool {
        if let Some((protocol, suffix)) = wildcard(scope) {
            let port = if protocol == b"https" { b":443".as_slice() } else { b":80" };
            return self.protocol.as_deref() == Some(protocol)
                && self.host.as_deref().is_some_and(|host| {
                    let mut parts = host.strip_suffix(port).unwrap_or(host).splitn(2, |&c| c == b'.');
                    parts.next().is_some_and(dns_label) && parts.next().is_some_and(|s| s.eq_ignore_ascii_case(suffix))
                });
        }
        let mut pattern = Self::default();
        let partial = !scope.windows(3).any(|w| w == b"://");
        let expanded;
        let url = if partial {
            expanded = [b"partial://".as_slice(), scope].concat();
            &expanded[..]
        } else {
            scope
        };
        if !pattern.parse_url(url) {
            eprintln!("warning: skipping credential lookup for key: invalid credential URL");
            return false;
        }
        // Partial config URLs use the helper's exact match, not the
        // directory-prefix matching of normalized, absolute URLs.
        if pattern.host.as_deref() == Some(b"") {
            pattern.host = None;
        }
        if partial {
            pattern.protocol = None;
            return pattern.matches(self, false);
        }
        pattern.protocol == self.protocol
            && pattern.host.as_deref().is_none_or(|a| self.host.as_deref().is_some_and(|b| a.eq_ignore_ascii_case(b)))
            && (pattern.username.is_none() || pattern.username == self.username)
            && pattern.path.as_deref().is_none_or(|p| {
                self.path
                    .as_deref()
                    .and_then(|v| v.strip_prefix(p))
                    .is_some_and(|tail| tail.is_empty() || tail.starts_with(b"/"))
            })
    }
    fn serialize(&self, response: bool, protect: bool) -> Result<Vec<u8>> {
        let m = &self.meta;
        let auth = m.initial.auth && (!response || m.helper.auth);
        let state = m.initial.state && (!response || m.helper.state);
        let mut bytes = Vec::new();
        let mut item = |key: &[u8], value: Option<&[u8]>| -> Result<()> {
            if let Some(v) = value {
                if protect && v.contains(&b'\r') {
                    return Err(Error::invalid(format!(
                        "credential value for {} contains carriage return\nIf this is intended, set `credential.protectProtocol=false`",
                        String::from_utf8_lossy(key)
                    )));
                }
                if v.contains(&b'\n') || v.contains(&0) {
                    return Err(Error::invalid("invalid credential field"));
                }
                bytes.extend_from_slice(key);
                bytes.push(b'=');
                bytes.extend_from_slice(v);
                bytes.push(b'\n');
            }
            Ok(())
        };
        if auth {
            item(b"capability[]", Some(b"authtype"))?;
        }
        if state {
            item(b"capability[]", Some(b"state"))?;
        }
        if auth {
            item(b"authtype", m.auth.as_deref())?;
            item(b"credential", self.credential.as_deref())?;
            if m.ephemeral {
                item(b"ephemeral", Some(b"1"))?;
            }
        }
        item(b"protocol", self.protocol.as_deref())?;
        item(b"host", self.host.as_deref())?;
        item(b"path", self.path.as_deref())?;
        item(b"username", self.username.as_deref())?;
        item(b"password", self.password.as_deref())?;
        item(b"oauth_refresh_token", m.token.as_deref())?;
        if let Some(t) = m.expiry {
            item(b"password_expiry_utc", Some(t.to_string().as_bytes()))?;
        }
        for v in &m.headers {
            item(b"wwwauth[]", Some(v))?;
        }
        if state {
            if m.more {
                item(b"continue", Some(b"1"))?;
            }
            for v in &m.send {
                item(b"state[]", Some(v))?;
            }
        }
        Ok(bytes)
    }
    fn ask(&self, program: &OsStr, cwd: &Path, what: &[u8], sanitize: bool) -> Result<Vec<u8>> {
        let mut prompt = what.to_vec();
        prompt.extend_from_slice(b" for '");
        prompt.extend_from_slice(self.protocol.as_deref().unwrap_or_default());
        prompt.extend_from_slice(b"://");
        if let Some(user) = self.username.as_deref().filter(|s| !s.is_empty()) {
            append(&mut prompt, user, sanitize, b"-._~");
            prompt.push(b'@');
        }
        if let Some(host) = &self.host {
            append(&mut prompt, host, sanitize, b"-.:[]");
        }
        if let Some(path) = &self.path {
            prompt.push(b'/');
            append(&mut prompt, path, sanitize, b"-._~/");
        }
        prompt.extend_from_slice(b"': ");
        let mut cmd = Command::new(program);
        cmd.current_dir(cwd).arg(OsStr::from_bytes(&prompt));
        let result = child::capture(cmd, b"")?;
        io::stderr().write_all(&result.stderr).map_err(output_error)?;
        child::report_signal(program, result.status);
        if !result.status.success() {
            return Err(Error::invalid("unable to get password from user"));
        }
        Ok(result.stdout.split(|&b| matches!(b, b'\r' | b'\n')).next().unwrap_or_default().to_vec())
    }
}
fn append(out: &mut Vec<u8>, value: &[u8], sanitize: bool, safe: &[u8]) {
    for &b in value {
        if !sanitize || b.is_ascii_alphanumeric() || safe.contains(&b) {
            out.push(b);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Credential;
    use fori_core::Result;

    #[test]
    fn delimiters_and_record_boundary() -> Result<()> {
        for raw in [
            b"url=https://a%0ab@host/".as_slice(),
            b"url=https://x%00y/",
            b"url=https://x/p%0ahost=z",
            b"username=a\0b",
        ] {
            let mut input = raw;
            assert!(Credential::read(&mut input).is_err());
        }
        let mut input = b"url=https://bad%0dhost/path\n\nhost=next\n".as_slice();
        let c = Credential::read(&mut input)?;
        assert!(c.serialize(false, true).is_err());
        assert_eq!(input, b"host=next\n");
        Ok(())
    }

    #[test]
    fn scope_is_component_bounded() -> Result<()> {
        let c = Credential::read(&mut b"url=https://user@example.org/org/repo".as_slice())?;
        assert!(c.in_scope(b"https://*.org"));
        assert!(!c.in_scope(b"https://*.example.org"));
        assert!(!c.in_scope(b"http://*.org"));
        let nested = Credential::read(&mut b"url=https://sub.example.org/path".as_slice())?;
        assert!(!nested.in_scope(b"https://*.org"));
        assert!(nested.in_scope(b"https://*.example.org"));
        for scope in [b"https://example.org/org".as_slice(), b"https://", b"user@example.org", b"/org/repo"] {
            assert!(c.in_scope(scope));
        }
        for scope in [
            b"https://example.org/o".as_slice(),
            b"http://example.org",
            b"other@example.org",
            b"/org",
            b"example.org%0a",
        ] {
            assert!(!c.in_scope(scope));
        }
        Ok(())
    }
}
