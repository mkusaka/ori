//! Explicit third-party helpers. Keep the control reader attached when switching to pack bytes.
use super::transport_error;
use crate::{bundle, effects::claim::Claimed};
use fori_core::{Error, Result};
use fori_net::{process::Upload, session::Negotiated};
use fori_repo::{Config, Scope};
use std::{
    ffi::OsStr,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, Stdio},
};

pub(super) fn authorize(config: &Config, name: &str) -> Result<()> {
    let key = format!("protocol.{name}.allow");
    let grant = config.entries().rev().find(|(source, k, _)| {
        *k == key.as_bytes() && matches!(source.scope, Scope::System | Scope::Global | Scope::Command)
    });
    if std::env::var_os("GIT_ALLOW_PROTOCOL").is_none() && !matches!(grant, Some((_, _, Some(b"always" | b"user")))) {
        return Err(Error::unsupported("remote helper requires explicit protocol permission"));
    }
    Ok(())
}

pub(super) struct Helper {
    upload: Upload,
    connect: bool,
    import: bool,
    export: bool,
}

fn line(input: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(8192).read_until(b'\n', &mut bytes).map_err(transport_error)?;
    if bytes.pop() != Some(b'\n') || bytes.iter().any(u8::is_ascii_control) {
        return Err(Error::invalid("invalid remote helper response"));
    }
    Ok(bytes)
}

pub(super) fn start(config: &Config, cwd: &Path, name: &str, address: &OsStr, alias: &[u8]) -> Result<Helper> {
    if alias.starts_with(b"-") || alias.iter().any(u8::is_ascii_control) {
        return Err(Error::invalid("invalid remote helper alias"));
    }
    let mut cmd = Command::new(format!("git-remote-{name}"));
    cmd.current_dir(cwd).arg(OsStr::from_bytes(alias)).arg(address);
    let mut upload =
        Upload::spawn_inherited(cmd, crate::remote_ext::parameters(config).as_deref()).map_err(transport_error)?;
    upload.input.write_all(b"capabilities\n").map_err(transport_error)?;
    let mut input = BufReader::new(upload.output);
    let (mut connect, mut import, mut mapped) = (false, false, false);
    let (mut export, mut no_update, mut heads) = (false, false, false);
    for _ in 0..128 {
        let cap = line(&mut input)?;
        match cap.as_slice() {
            b"" => {
                upload.output = Box::new(input);
                return Ok(Helper { upload, connect, import: import && !mapped, export: export && no_update && heads });
            }
            b"connect" | b"*connect" => connect = true,
            b"import" | b"*import" => import = true,
            b"export" => export = true,
            b"no-private-update" => no_update = true,
            c if c.starts_with(b"refspec refs/heads/*:refs/") && c.ends_with(b"/*") => {
                heads = true;
                mapped = true;
            }
            [b'*', ..] => return Err(Error::unsupported("mandatory remote helper capability")),
            c if c.starts_with(b"refspec ") || c == b"bidi-import" => mapped = true,
            _ => (),
        }
    }
    Err(Error::invalid("too many remote helper capabilities"))
}

impl Helper {
    pub(super) fn import_only(&self) -> bool {
        !self.connect && self.import
    }

    pub(super) fn connect(mut self, push: bool) -> Result<Negotiated> {
        if push && !self.connect && self.export {
            self.upload.input.write_all(b"list for-push\n").map_err(transport_error)?;
            let mut input = BufReader::new(self.upload.output);
            if !line(&mut input)?.is_empty() {
                return Err(Error::unsupported("helper export requires an empty destination"));
            }
            self.upload.output = Box::new(input);
            return Ok(Negotiated::empty_export(self.upload, export_branch));
        }
        if !self.connect {
            return Err(Error::unsupported("remote helper without connect"));
        }
        let request: &[u8] = if push { b"connect git-receive-pack\n" } else { b"connect git-upload-pack\n" };
        self.upload.input.write_all(request).map_err(transport_error)?;
        let mut input = BufReader::new(self.upload.output);
        if !line(&mut input)?.is_empty() {
            return Err(Error::unsupported("remote helper declined connect"));
        }
        self.upload.output = Box::new(input);
        Negotiated::start(self.upload).map_err(transport_error)
    }

    // A marks-free full snapshot goes through the native importer in a private bare repo.
    // Never let stream commands name the caller's refs or choose marks paths.
    pub(super) fn import(mut self) -> Result<bundle::Source> {
        self.upload.input.write_all(b"list\n").map_err(transport_error)?;
        let mut input = BufReader::new(self.upload.output);
        let mut branch = None;
        let mut head = None;
        loop {
            let row = line(&mut input)?;
            match row.as_slice() {
                b"" => break,
                row if row.starts_with(b"? refs/heads/") && branch.is_none() => branch = Some(row[2..].to_vec()),
                row if row.starts_with(b"@refs/heads/") && row.ends_with(b" HEAD") && head.is_none() => {
                    head = Some(row[1..row.len() - 5].to_vec());
                }
                _ => return Err(Error::unsupported("remote import requires a single branch snapshot")),
            }
        }
        let name =
            branch.filter(|b| Some(b) == head.as_ref()).ok_or_else(|| Error::unsupported("remote import HEAD"))?;
        fori_refs::RefName::qualified(&name)?;
        let short = std::str::from_utf8(&name[11..]).map_err(|_| Error::unsupported("non-UTF8 import branch"))?;
        self.upload.input.write_all(&[b"import ".as_slice(), &name, b"\n\n\n"].concat()).map_err(transport_error)?;
        self.upload.output = Box::new(input);
        let scratch = Claimed::scratch(None)?;
        let run = |args: &[&str]| native(&scratch, args, Stdio::null(), |_| Ok(())).map_err(transport_error);
        run(&["init", "--bare", "-q", &format!("--initial-branch={short}"), "."])?;
        native(&scratch, &["fast-import", "--quiet", "--done"], Stdio::null(), |pipe| {
            io::copy(&mut self.upload.output, pipe).map(|_| ())
        })
        .map_err(transport_error)?;
        self.upload.finish().map_err(transport_error)?;
        run(&["bundle", "create", "snapshot.bundle", "--all"])?;
        let source = bundle::Source::open(&scratch.path().join("snapshot.bundle"))?;
        let refs = &source.header.refs;
        if refs.len() != 2 || !refs.iter().any(|(n, _)| n == &name) || !refs.iter().any(|(n, _)| n == b"HEAD") {
            return Err(Error::invalid("imported refs do not match helper list"));
        }
        Ok(source)
    }
}

fn native(
    dir: &Claimed,
    args: &[&str],
    output: Stdio,
    send: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .args(args)
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(output)
        .stderr(Stdio::null())
        .spawn()?;
    let sent = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing snapshot input"))
        .and_then(|mut pipe| send(&mut pipe));
    let status = fori_core::child::wait(&mut child)?;
    sent?;
    if !status.success() {
        return Err(io::Error::other(format!("snapshot {} failed", args[0])));
    }
    Ok(())
}

// Build from the pack selected by the push driver, not a second lookup of mutable refs.
fn export_branch(
    helper: &mut Upload,
    tip: &str,
    name: &[u8],
    pack: fori_net::session::push::PackWriter<'_>,
) -> io::Result<fori_net::session::push::Status> {
    use fori_net::session::push::Status;
    use std::io::Seek;
    let branch = std::str::from_utf8(name).map_err(io::Error::other)?;
    fori_refs::RefName::qualified(name).map_err(io::Error::other)?;
    let dir = Claimed::scratch(None).map_err(io::Error::other)?;
    native(&dir, &["init", "--bare", "-q", "."], Stdio::null(), |_| Ok(()))?;
    native(&dir, &["index-pack", "--stdin"], Stdio::null(), pack)?;
    native(&dir, &["update-ref", branch, tip], Stdio::null(), |_| Ok(()))?;
    let mut data = fori_core::TempFile::new(dir.path(), fori_core::FileMode::Private).map_err(io::Error::other)?;
    native(
        &dir,
        &["fast-export", "--use-done-feature", "--signed-commits=abort", branch],
        data.file().try_clone()?.into(),
        |_| Ok(()),
    )?;
    data.file_mut().rewind()?;
    helper.input.write_all(b"export\n")?;
    io::copy(data.file_mut(), &mut helper.input)?;
    let mut input = BufReader::new(&mut helper.output);
    let status = line(&mut input).map_err(io::Error::other)?;
    if !line(&mut input).map_err(io::Error::other)?.is_empty() {
        return Err(io::Error::other("extra helper export status"));
    }
    helper.input.write_all(b"\n")?;
    if status == format!("ok {branch}").as_bytes() {
        Ok(Status::Accepted)
    } else if status == format!("error {branch}").as_bytes()
        || status.starts_with(format!("error {branch} ").as_bytes())
    {
        Ok(Status::Rejected(b"remote helper rejected update".to_vec()))
    } else {
        Err(io::Error::other("invalid helper export status"))
    }
}
