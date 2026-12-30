//! The configured program owns keys and cryptographic operations. Git signs
//! the exact unsigned object payload, without its object-store header.
use crate::Context;
use fori_core::{Error, FileMode, Result, TempFile, child};
use std::{
    env,
    ffi::OsStr,
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy, PartialEq)]
enum Provider {
    OpenPgp,
    X509,
    Ssh,
}

impl Provider {
    fn configured(ctx: &Context<'_>) -> Result<Self> {
        match ctx.repo.config.get("gpg.format") {
            None | Some(b"openpgp") => Ok(Self::OpenPgp),
            Some(b"x509") => Ok(Self::X509),
            Some(b"ssh") => Ok(Self::Ssh),
            _ => Err(Error::invalid("invalid signing format")),
        }
    }

    fn command(self, ctx: &Context<'_>) -> Result<Command> {
        let config = &ctx.repo.config;
        let program = match self {
            Self::OpenPgp => config
                .entries()
                .rev()
                .find_map(|(_, k, v)| matches!(k, b"gpg.openpgp.program" | b"gpg.program").then_some(v).flatten())
                .unwrap_or(b"gpg"),
            Self::X509 => config.get("gpg.x509.program").unwrap_or(b"gpgsm"),
            Self::Ssh => config.get("gpg.ssh.program").unwrap_or(b"ssh-keygen"),
        };
        let mut command = Command::new(fori_repo::Config::expand_path(program)?);
        command.current_dir(ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.repo.layout.git_dir));
        ctx.repo.child_env(&mut command);
        Ok(command)
    }
}

fn temporary(ctx: &Context<'_>, bytes: &[u8]) -> Result<TempFile> {
    let mut temp = TempFile::new(&ctx.repo.layout.git_dir, FileMode::Private)?;
    temp.write_all(bytes).map_err(|e| Error::io("write signature data", temp.path(), e))?;
    Ok(temp)
}

fn interpolate(path: &[u8]) -> Result<PathBuf> {
    if let Some(suffix) = path.strip_prefix(b"~/") {
        let home = env::var_os("HOME").ok_or_else(|| Error::invalid("HOME not set"))?;
        let mut path = home;
        path.push("/");
        path.push(OsStr::from_bytes(suffix));
        return Ok(PathBuf::from(path));
    }
    Ok(PathBuf::from(OsStr::from_bytes(path)))
}

fn default_identity(ctx: &Context<'_>) -> Result<Vec<u8>> {
    let mut identity = ctx.repo.config.committer()?;
    let end = identity.iter().rposition(|&b| b == b'>').ok_or_else(|| Error::invalid("invalid signing identity"))?;
    identity.truncate(end + 1);
    Ok(identity)
}

fn ssh_literal(key: &[u8]) -> Option<&[u8]> {
    key.strip_prefix(b"key::").or_else(|| key.starts_with(b"ssh-").then_some(key))
}

fn selected_key(output: &[u8]) -> Result<&[u8]> {
    let line = output.split(|&b| b == b'\n').next().unwrap_or_default();
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    // Selector output must never be interpreted as a filename or a second command.
    if line.contains(&0) || ssh_literal(line).is_none_or(|key| key.is_empty()) {
        return Err(Error::invalid("gpg.ssh.defaultKeyCommand returned no public key"));
    }
    Ok(line)
}

#[test]
fn selector_uses_only_the_first_literal_key() -> Result<()> {
    for line in [b"ssh-ed25519 first".as_slice(), b"key::ssh-ed25519 first", b"key::ecdsa-sha2-nistp256 first"] {
        assert_eq!(selected_key(line)?, line);
        for suffix in [b"\nssh-ed25519 second".as_slice(), b"\r\nignored"] {
            assert_eq!(selected_key(&[line, suffix].concat())?, line);
        }
    }
    for invalid in [
        b"".as_slice(),
        b"key::",
        b"\nssh-ed25519 second",
        b"file.pub\nssh-ed25519 second",
        b"ssh-ed25519 first\0extra",
    ] {
        assert!(selected_key(invalid).is_err());
    }
    Ok(())
}

fn default_ssh_key(ctx: &Context<'_>) -> Result<Vec<u8>> {
    let value =
        ctx.repo.config.get("gpg.ssh.defaultkeycommand").ok_or_else(|| {
            Error::invalid("either user.signingkey or gpg.ssh.defaultKeyCommand needs to be configured")
        })?;
    let argv =
        crate::alias::split(value).map_err(|e| Error::invalid(format!("malformed gpg.ssh.defaultKeyCommand: {e}")))?;
    let Some((program, args)) = argv.split_first().filter(|(p, _)| !p.is_empty()) else {
        return Err(Error::invalid("empty gpg.ssh.defaultKeyCommand"));
    };
    let mut command = Command::new(program);
    command.args(args).current_dir(crate::push::push_dir(ctx));
    ctx.repo.child_env(&mut command);
    let output = child::capture(command, b"")?;
    if !output.status.success() {
        child::report_signal(program, output.status);
        return Err(Error::invalid("gpg.ssh.defaultKeyCommand failed"));
    }
    Ok(selected_key(&output.stdout)?.to_vec())
}

/// A push identifies the key before selecting it for signing (send-pack.c).
/// Never sign a certificate naming a different key if the agent list changed.
pub(crate) fn push_key(ctx: &Context<'_>) -> Result<(Vec<u8>, Vec<u8>)> {
    let configured = ctx.repo.config.get("user.signingkey");
    if Provider::configured(ctx)? != Provider::Ssh {
        let key = configured.map_or_else(|| default_identity(ctx), |key| Ok(key.to_vec()))?;
        return Ok((key.clone(), key));
    }
    if let Some(key) = configured {
        if key.is_empty() {
            return Err(Error::invalid("empty SSH signing key"));
        }
        return Ok((ssh_fingerprint(ctx, key)?, key.to_vec()));
    }
    let first = default_ssh_key(ctx)?;
    let id = ssh_fingerprint(ctx, &first)?;
    let key = default_ssh_key(ctx)?;
    if ssh_literal(&first) != ssh_literal(&key) && ssh_fingerprint(ctx, &key)? != id {
        return Err(Error::invalid("SSH signing key changed during push"));
    }
    Ok((id, key))
}

fn ssh_fingerprint(ctx: &Context<'_>, key: &[u8]) -> Result<Vec<u8>> {
    let literal = ssh_literal(key);
    let mut command = Command::new("ssh-keygen");
    command.current_dir(ctx.repo.layout.worktree.as_ref().unwrap_or(&ctx.repo.layout.git_dir));
    ctx.repo.child_env(&mut command);
    command.arg("-lf").arg(if literal.is_some() { PathBuf::from("-") } else { interpolate(key)? });
    let output = child::capture(command, literal.unwrap_or_default())?;
    output
        .stdout
        .split(u8::is_ascii_whitespace)
        .nth(1)
        .filter(|id| output.status.success() && !id.is_empty())
        .map(<[u8]>::to_vec)
        .ok_or_else(|| Error::invalid("failed to get the ssh signing key fingerprint"))
}

pub(crate) fn sign(ctx: &Context<'_>, payload: &[u8], key: Option<&[u8]>) -> Result<Vec<u8>> {
    let provider = Provider::configured(ctx)?;
    let key = key.filter(|s| !s.is_empty()).or_else(|| ctx.repo.config.get("user.signingkey"));
    let signature = if provider == Provider::Ssh {
        let key = key.ok_or_else(|| Error::invalid("user.signingKey needs to be set for ssh signing"))?;
        ssh_sign(ctx, payload, key)?
    } else {
        let identity;
        let key = if let Some(key) = key {
            key
        } else {
            identity = default_identity(ctx)?;
            &identity
        };
        let mut command = provider.command(ctx)?;
        command.args(["--status-fd=2", "-bsau"]).arg(OsStr::from_bytes(key));
        let output = child::capture(command, payload)?;
        if !output.status.success()
            || !output.stderr.split(|&b| b == b'\n').any(|s| s.starts_with(b"[GNUPG:] SIG_CREATED "))
        {
            return Err(Error::invalid(format!(
                "gpg failed to sign the data:\n{}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        output.stdout
    };
    if signature.is_empty() || signature.contains(&0) {
        return Err(Error::invalid("empty or invalid signature"));
    }
    let mut normalized = Vec::with_capacity(signature.len());
    for line in signature.split_inclusive(|&b| b == b'\n') {
        if let Some(text) = line.strip_suffix(b"\r\n") {
            normalized.extend_from_slice(text);
            normalized.push(b'\n');
        } else {
            normalized.extend_from_slice(line);
        }
    }
    Ok(normalized)
}

fn ssh_sign(ctx: &Context<'_>, payload: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    let mut command = Provider::Ssh.command(ctx)?;
    command.args(["-Y", "sign", "-n", "git", "-f"]);
    let literal = ssh_literal(key);
    let file;
    if let Some(public) = literal {
        file = temporary(ctx, public)?;
        command.arg(file.path()).arg("-U");
    } else {
        command.arg(interpolate(key)?);
    }
    let input = temporary(ctx, payload)?;
    command.arg(input.path());
    let mut path = input.path().as_os_str().to_owned();
    path.push(".sig");
    let path = Path::new(&path);
    if fs::symlink_metadata(path).is_ok() {
        return Err(Error::invalid("signature output already exists"));
    }
    let result = child::capture(command, b"");
    let data = fs::read(path);
    let _ = fs::remove_file(path);
    let output = result?;
    if !output.status.success() {
        return Err(Error::invalid(String::from_utf8_lossy(&output.stderr).into_owned()));
    }
    data.map_err(|e| Error::io("read signature", path, e))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Trust {
    Undefined,
    Never,
    Marginal,
    Fully,
    Ultimate,
}

fn verification_path(key: &[u8]) -> bool {
    matches!(
        key,
        b"gpg.program"
            | b"gpg.openpgp.program"
            | b"gpg.x509.program"
            | b"gpg.ssh.program"
            | b"gpg.ssh.allowedsignersfile"
            | b"gpg.ssh.revocationfile"
    )
}

// Pull can publish FETCH_HEAD before seeing the signature. Reject unsupported
// installation-relative paths up front, not ordinary invalid config values.
pub(crate) fn preflight_paths(ctx: &Context<'_>) -> Result<()> {
    for (_, key, value) in ctx.repo.config.entries() {
        if let Some(path) = value
            && path.starts_with(b"%(prefix)/")
            && verification_path(key)
        {
            fori_repo::Config::expand_path(path)?;
        }
    }
    Ok(())
}

impl Trust {
    pub(crate) fn parse(value: &[u8]) -> Option<Self> {
        [Self::Undefined, Self::Never, Self::Marginal, Self::Fully, Self::Ultimate]
            .into_iter()
            .zip([b"undefined".as_slice(), b"never", b"marginal", b"fully", b"ultimate"])
            .find_map(|(level, name)| value.eq_ignore_ascii_case(name).then_some(level))
    }
    fn minimum(ctx: &Context<'_>, default: Self) -> Result<Self> {
        // Git initializes the signature interface lazily, but its config callback
        // validates every occurrence, even for providers not selected by the armor.
        let mut minimum = default;
        for (index, (source, key, raw)) in ctx.repo.config.entries().enumerate() {
            let required = || crate::refs::required(ctx, index, source, key, raw);
            match key {
                b"gpg.format" => {
                    if matches!(required()?, b"openpgp" | b"x509" | b"ssh") {
                        continue;
                    }
                }
                b"gpg.mintrustlevel" => {
                    if let Some(level) = Self::parse(required()?) {
                        minimum = level;
                        continue;
                    }
                }
                b"user.signingkey" | b"gpg.ssh.defaultkeycommand" => {
                    required()?;
                    continue;
                }
                key if verification_path(key) => {
                    let path = required()?;
                    if path.starts_with(b"~") || path.starts_with(b"%(prefix)/") {
                        fori_repo::Config::expand_path(path)?;
                    }
                    continue;
                }
                _ => continue,
            }
            eprintln!(
                "error: invalid value for '{}': '{}'",
                String::from_utf8_lossy(key),
                String::from_utf8_lossy(required()?)
            );
            return Err(crate::refs::config_error(ctx, index, source, key));
        }
        Ok(minimum)
    }
}

pub(crate) use fori_history::{check_armor, has_signer};

pub(crate) fn check_verification(ctx: &Context<'_>) -> Result<()> {
    Trust::minimum(ctx, Trust::Undefined).map(|_| ())
}

pub(crate) fn verify(ctx: &Context<'_>, payload: &[u8], armor: &[u8], time: u64) -> Result<bool> {
    verify_to(ctx, payload, armor, time, &mut io::stderr())
}

pub(crate) fn verify_to(
    ctx: &Context<'_>,
    payload: &[u8],
    armor: &[u8],
    time: u64,
    diagnostics: &mut dyn Write,
) -> Result<bool> {
    verify_status(ctx, payload, armor, time, false, diagnostics)
}

pub(crate) fn verify_status(
    ctx: &Context<'_>,
    payload: &[u8],
    armor: &[u8],
    time: u64,
    raw: bool,
    diagnostics: &mut dyn Write,
) -> Result<bool> {
    let stream = if raw { Stream::Status } else { Stream::Message };
    Ok(matches!(
        inspect(ctx, payload, armor, time, Trust::minimum(ctx, Trust::Undefined)?, stream, diagnostics)?,
        Verdict::Good(_)
    ))
}

pub(crate) fn verify_details(
    ctx: &Context<'_>,
    payload: &[u8],
    armor: &[u8],
    time: u64,
    status: &mut Vec<u8>,
    message: &mut Vec<u8>,
) -> Result<()> {
    inspect(ctx, payload, armor, time, Trust::minimum(ctx, Trust::Undefined)?, Stream::Both(message), status)?;
    Ok(())
}

enum Stream<'a> {
    Message,
    Status,
    Both(&'a mut Vec<u8>),
}

pub(crate) enum Verdict {
    Good(Vec<u8>),
    Untrusted(Vec<u8>),
    Bad(Vec<u8>),
    Missing,
}

pub(crate) fn merge_check(ctx: &Context<'_>, payload: &[u8], armor: &[u8], time: u64) -> Result<Verdict> {
    // Git requires at least marginal trust for merges unless the user
    // explicitly selected a minimum (including `undefined`).
    let minimum = Trust::minimum(ctx, Trust::Marginal)?;
    inspect(ctx, payload, armor, time, minimum, Stream::Message, &mut io::sink())
}

fn inspect(
    ctx: &Context<'_>,
    payload: &[u8],
    armor: &[u8],
    time: u64,
    minimum: Trust,
    stream: Stream<'_>,
    diagnostics: &mut dyn Write,
) -> Result<Verdict> {
    check_armor(armor)?;
    if !has_signer(payload) {
        return Ok(Verdict::Missing);
    }
    // Verification must also work in a read-only repository. Like Git,
    // put detached verification material in the process temporary directory.
    let mut signature = TempFile::new(&env::temp_dir(), FileMode::Private)?;
    signature.write_all(armor).map_err(|e| Error::io("write signature data", signature.path(), e))?;
    if armor.starts_with(b"-----BEGIN SSH SIGNATURE-----") {
        return Ok(match ssh_verify(ctx, payload, signature.path(), time, diagnostics)? {
            Some(principal) if minimum <= Trust::Fully => Verdict::Good(principal),
            Some(principal) => Verdict::Untrusted(principal),
            None => Verdict::Missing,
        });
    }
    let provider =
        if armor.starts_with(b"-----BEGIN SIGNED MESSAGE-----") { Provider::X509 } else { Provider::OpenPgp };
    let mut command = provider.command(ctx)?;
    if provider == Provider::OpenPgp {
        command.arg("--keyid-format=long");
    }
    command.args(["--status-fd=1", "--verify"]).arg(signature.path()).arg("-");
    let output = child::capture(command, payload)?;
    let bytes = match stream {
        Stream::Message => &output.stderr,
        Stream::Status => &output.stdout,
        Stream::Both(message) => {
            message.extend_from_slice(&output.stderr);
            &output.stdout
        }
    };
    diagnostics.write_all(bytes).map_err(|e| Error::io("write", "signature diagnostics", e))?;
    let mut signer = None;
    let mut trust = Trust::Undefined;
    for line in output.stdout.split(|&b| b == b'\n') {
        let Some(status) = line.strip_prefix(b"[GNUPG:] ") else { continue };
        let mut fields = status.splitn(3, |&b| b == b' ');
        match fields.next() {
            Some(b"GOODSIG") if signer.is_none() => signer = Some(fields.nth(1).unwrap_or_default()),
            Some(b"BADSIG") => return Ok(Verdict::Bad(fields.nth(1).unwrap_or_default().to_vec())),
            Some(level) if level.starts_with(b"TRUST_") => {
                let Some(level) = level.strip_prefix(b"TRUST_").and_then(Trust::parse) else {
                    return Ok(Verdict::Missing);
                };
                if level == Trust::Never {
                    return Ok(Verdict::Untrusted(signer.unwrap_or_default().to_vec()));
                }
                trust = level;
            }
            Some(b"GOODSIG" | b"ERRSIG" | b"EXPSIG" | b"EXPKEYSIG" | b"REVKEYSIG") => return Ok(Verdict::Missing),
            _ => (),
        }
    }
    Ok(match signer {
        Some(name) if output.status.success() && trust >= minimum => Verdict::Good(name.to_vec()),
        Some(name) => Verdict::Untrusted(name.to_vec()),
        None => Verdict::Missing,
    })
}

fn ssh_verify(
    ctx: &Context<'_>,
    payload: &[u8],
    signature: &Path,
    time: u64,
    diagnostics: &mut dyn Write,
) -> Result<Option<Vec<u8>>> {
    let config = &ctx.repo.config;
    let allowed = config
        .path("gpg.ssh.allowedsignersfile")?
        .ok_or_else(|| Error::invalid("gpg.ssh.allowedSignersFile needs to be configured"))?;
    // SSH key validity uses local time. Git passes one empty argument for an undated payload.
    let option = if time == 0 {
        String::new()
    } else {
        let time = i64::try_from(time)
            .ok()
            .and_then(|t| jiff::Timestamp::from_second(t).ok())
            .ok_or_else(|| Error::invalid("invalid signature time"))?;
        let zone = jiff::tz::TimeZone::try_system().map_err(|_| Error::invalid("invalid local time zone"))?;
        format!("-Overify-time={}", time.to_zoned_datetime(zone).strftime("%Y%m%d%H%M%S"))
    };
    let mut find = Provider::Ssh.command(ctx)?;
    find.args(["-Y", "find-principals", "-f"]).arg(&allowed).arg("-s").arg(signature).arg(&option);
    let output = child::capture(find, b"")?;
    if !output.status.success() && memchr::memmem::find(&output.stderr, b"usage:").is_some() {
        eprintln!(
            "error: ssh-keygen -Y find-principals/verify is needed for ssh signature verification (available in openssh version 8.2p1+)"
        );
        return Ok(None);
    }
    if !output.status.success() || output.stdout.is_empty() {
        // An unknown signer may still have a well-formed signature. Report
        // what ssh-keygen found, but never grant trust from this check.
        let mut describe = Provider::Ssh.command(ctx)?;
        describe.args(["-Y", "check-novalidate", "-n", "git", "-s"]).arg(signature).arg(&option);
        let result = child::capture(describe, payload)?;
        for bytes in [&result.stdout, &output.stderr, &result.stderr] {
            diagnostics.write_all(bytes).map_err(|e| Error::io("write", "signature diagnostics", e))?;
        }
        return Ok(None);
    }
    let mut principals = output
        .stdout
        .split_inclusive(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r\n").or_else(|| line.strip_suffix(b"\n")).unwrap_or(line))
        .filter(|s| !s.is_empty())
        .peekable();
    while let Some(principal) = principals.next() {
        let mut command = Provider::Ssh.command(ctx)?;
        command
            .args(["-Y", "verify", "-n", "git", "-f"])
            .arg(&allowed)
            .arg("-I")
            .arg(OsStr::from_bytes(principal))
            .arg("-s")
            .arg(signature)
            .arg(&option);
        if let Some(revoked) = config.path("gpg.ssh.revocationfile")? {
            command.arg("-r").arg(revoked);
        }
        let result = child::capture(command, payload)?;
        if result.status.success() && result.stdout.starts_with(b"Good \"git\" signature for ") {
            diagnostics.write_all(&result.stdout).map_err(|e| Error::io("write", "signature diagnostics", e))?;
            return Ok(Some(principal.to_vec()));
        }
        if principals.peek().is_none() {
            diagnostics
                .write_all(&result.stdout)
                .and_then(|()| diagnostics.write_all(&result.stderr))
                .map_err(|e| Error::io("write", "signature diagnostics", e))?;
        }
    }
    Ok(None)
}
