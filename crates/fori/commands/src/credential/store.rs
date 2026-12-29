//! The on-disk helper writes a private lock before scanning the old file.
use super::{Credential, line};
use crate::{Context, ExitStatus, Standalone, output_error};
use fori_core::{Error, FileMode, Lock, Reason, Result};
use fori_repo::Config;
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufReader, BufWriter, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.repo.config, &ctx.cwd, ctx.out, args)
}
pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, &ctx.cwd, ctx.out, args)
}

fn paths(cwd: &Path, file: Option<&OsStr>) -> Result<Vec<PathBuf>> {
    if let Some(file) = file {
        return Ok(vec![cwd.join(file)]);
    }
    let home = env::var_os("HOME").filter(|s| !s.is_empty()).map(PathBuf::from);
    let xdg = env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|p| p.join(".config")));
    let files: Vec<_> =
        home.map(|p| p.join(".git-credentials")).into_iter().chain(xdg.map(|p| p.join("git/credentials"))).collect();
    if files.is_empty() {
        return Err(Error::invalid("unable to set up default path; use --file"));
    }
    Ok(files)
}

fn execute(config: &Config, cwd: &Path, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    let mut file = None;
    let mut action = None;
    let mut iter = args.iter().map(|a| a.as_bytes());
    let mut options = true;
    while let Some(a) = iter.next() {
        if options && a == b"--" {
            options = false;
            continue;
        }
        if options && a.starts_with(b"-") {
            let value = if a == b"--file" { iter.next() } else { a.strip_prefix(b"--file=") };
            let Some(value) = value else { return Ok(ExitStatus::Usage) };
            file = Some(OsStr::from_bytes(value));
        } else if action.replace(a).is_some() {
            return Ok(ExitStatus::Usage);
        }
    }
    let Some(action) = action else { return Ok(ExitStatus::Usage) };
    let files = paths(cwd, file)?;
    let request = Credential::read(&mut io::stdin().lock())?;
    match action {
        b"get" => {
            for path in files {
                if let Some(c) = scan(&path, &request, None, false)? {
                    if let (Some(user), Some(pass)) = (c.username, c.password) {
                        for bytes in [b"username=".as_slice(), &user, b"\npassword=", &pass, b"\n"] {
                            out.write_all(bytes).map_err(output_error)?;
                        }
                    }
                    break;
                }
            }
        }
        b"store"
            if request.protocol.is_some()
                && (request.host.is_some() || request.path.is_some())
                && request.username.is_some()
                && request.password.is_some() =>
        {
            if let Some(path) = files.iter().find(|p| p.exists()).or_else(|| files.first()) {
                rewrite(config, path, &request, true)?;
            }
        }
        b"erase"
            if request.protocol.is_some()
                || request.host.is_some()
                || request.path.is_some()
                || request.username.is_some() =>
        {
            for path in files.iter().filter(|p| p.exists()) {
                rewrite(config, path, &request, false)?;
            }
        }
        _ => (),
    }
    Ok(ExitStatus::Success)
}

fn scan(path: &Path, want: &Credential, mut keep: Option<&mut dyn Write>, erase: bool) -> Result<Option<Credential>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.kind() == io::ErrorKind::PermissionDenied => {
            return Ok(None);
        }
        Err(e) => return Err(Error::io("open", path, e)),
    };
    let mut input = BufReader::new(file);
    let mut buf = Vec::new();
    let mut c = Credential::default();
    while line(&mut input, &mut buf)? {
        if c.parse_url(&buf) && c.username.is_some() && c.password.is_some() && want.matches(&c, erase) {
            if keep.is_none() {
                return Ok(Some(c));
            }
        } else if let Some(dst) = keep.as_mut() {
            dst.write_all(&buf).and_then(|()| dst.write_all(b"\n")).map_err(|e| Error::io("write", path, e))?;
        }
    }
    Ok(None)
}

fn encode(out: &mut Vec<u8>, bytes: &[u8], path: bool) {
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || (path && b"!*'();:@&=+$,/?#[]".contains(&b)) {
            out.push(b);
        } else {
            let _ = write!(out, "%{b:02x}");
        }
    }
}

fn rewrite(config: &Config, path: &Path, c: &Credential, store: bool) -> Result<()> {
    let key = if config.get("credentialstore.locktimeout").is_some() {
        "credentialstore.locktimeout"
    } else {
        "credentialstore.locktimeoutms"
    };
    let timeout = config.integer(key, 1000)?;
    let start = Instant::now();
    let mut lock = loop {
        match Lock::take_index(path, FileMode::Private) {
            Ok(l) => break l,
            Err(e) if matches!(e.reason(), Reason::Locked(_)) => {
                if let Ok(ms) = u64::try_from(timeout)
                    && start.elapsed() >= Duration::from_millis(ms)
                {
                    return Err(Error::invalid(format!(
                        "unable to get credential storage lock in {timeout} ms: File exists"
                    )));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    };
    let mut dst = BufWriter::new(&mut lock);
    if store && let (Some(scheme), Some(name), Some(pass)) = (&c.protocol, &c.username, &c.password) {
        let mut record = scheme.clone();
        record.extend_from_slice(b"://");
        encode(&mut record, name, false);
        record.push(b':');
        encode(&mut record, pass, false);
        record.push(b'@');
        if let Some(host) = &c.host {
            encode(&mut record, host, false);
        }
        if let Some(p) = &c.path {
            record.push(b'/');
            encode(&mut record, p, true);
        }
        record.push(b'\n');
        if record.len() as u64 > super::LIMIT {
            return Err(Error::invalid("credential line too long"));
        }
        dst.write_all(&record).map_err(|e| Error::io("write", path, e))?;
    }
    scan(path, c, Some(&mut dst), !store)?;
    dst.flush().map_err(|e| Error::io("write", path, e))?;
    drop(dst);
    lock.commit()
}
