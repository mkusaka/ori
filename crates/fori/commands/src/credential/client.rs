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
    for (_, key, _) in config.entries() {
        if let Some(rest) = key.strip_prefix(b"credential.")
            && rest.contains(&b'*')
        {
            return Err(Error::unsupported("wildcard credential URL pattern"));
        }
    }
    let mut c = Credential::read(&mut io::stdin().lock())?;
    let fill = action == "get";
    let mut protect = true;
    if action == "store" && (!c.full() || c.meta.expired()) {
        return Ok(ExitStatus::Success);
    }
    if !fill || !c.full() {
        c.meta.next();
        if fill {
            c.meta.more = false;
        }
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
                        helpers.push(h);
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
        if c.username.is_none() {
            c.username = username.map(<[u8]>::to_vec);
        }
        if !path && matches!(c.protocol.as_deref(), Some(b"http" | b"https")) {
            c.path = None;
        }
        for h in helpers {
            let request = c.serialize(false, protect)?;
            let mut cmd = helper(h, action)?;
            cmd.current_dir(cwd);
            let result = child::capture(cmd, &request)?;
            io::stderr().write_all(&result.stderr).map_err(output_error)?;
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
            if matches!(config.get("credential.interactive"), Some(b"never" | b"false" | b"0" | b"off" | b"no")) {
                return Err(Error::invalid("unable to get password from user"));
            }
            let askpass = env::var_os("GIT_ASKPASS")
                .or_else(|| config.get("core.askpass").map(|v| OsStr::from_bytes(v).to_owned()))
                .or_else(|| env::var_os("SSH_ASKPASS"))
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Error::invalid("unable to get password from user"))?;
            if c.username.is_none() {
                c.username = Some(c.ask(&askpass, cwd, b"Username", sanitize)?);
            }
            if c.password.is_none() {
                c.password = Some(c.ask(&askpass, cwd, b"Password", sanitize)?);
            }
        }
    }
    if fill {
        c.meta.next();
        out.write_all(&c.serialize(true, protect)?).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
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
