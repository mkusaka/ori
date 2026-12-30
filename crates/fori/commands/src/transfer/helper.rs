//! Explicit third-party helpers. Keep the control reader attached when switching to pack bytes.
use super::{source::Peer, transport_error};
use crate::{bundle, effects::claim::Claimed};
mod batch;
pub(crate) use batch::{Batch, Controls, Operation};
use fori_core::{Error, Format, Result};
use fori_net::{
    process::{Upload, Version},
    session::Negotiated,
};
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
    if !super::user_transport() {
        return Err(Error::invalid("remote helper requires a user transport"));
    }
    let permitted = grant
        .and_then(|(_, _, value)| value)
        .is_some_and(|value| value.eq_ignore_ascii_case(b"always") || value.eq_ignore_ascii_case(b"user"));
    if std::env::var_os("GIT_ALLOW_PROTOCOL").is_none() && !permitted {
        return Err(Error::unsupported("remote helper requires explicit protocol permission"));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Connect {
    Duplex,
    Stateless,
}

pub(super) struct Helper {
    upload: Upload,
    connect: Option<Connect>,
    import: bool,
    mapped: bool,
    export: bool,
    fetch: bool,
    push: bool,
    option: bool,
    object_format: bool,
    initial_config: Vec<u8>,
    dir: Claimed,
}

// Connect and export can still use GIT_DIR after negotiation returns.
struct ScopedOutput {
    output: Box<dyn Read + Send>,
    _dir: Claimed,
}
impl Read for ScopedOutput {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.output.read(out)
    }
}

fn line(input: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(8192).read_until(b'\n', &mut bytes).map_err(transport_error)?;
    if bytes.pop() != Some(b'\n') || bytes.iter().any(u8::is_ascii_control) {
        return Err(Error::invalid("invalid remote helper response"));
    }
    Ok(bytes)
}

pub(super) fn start(
    cwd: &Path,
    name: &str,
    address: &OsStr,
    alias: &[u8],
    objects: Option<&Path>,
    version: Version,
) -> Result<Helper> {
    if alias.starts_with(b"-") || alias.iter().any(u8::is_ascii_control) {
        return Err(Error::invalid("invalid remote helper alias"));
    }
    let mut cmd = Command::new(format!("git-remote-{name}"));
    cmd.current_dir(cwd).arg(OsStr::from_bytes(alias)).arg(address);
    let dir = Claimed::scratch(None)?;
    native(&dir, &["init", "--bare", "-q", "."], Stdio::null(), |_| Ok(())).map_err(transport_error)?;
    // Pin the scratch config before the helper can modify it during discovery.
    let initial_config = std::fs::read(dir.path().join("config")).map_err(transport_error)?;
    for key in [
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_SHALLOW_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_GRAFT_FILE",
        "GIT_QUARANTINE_PATH",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("GIT_DIR", dir.path());
    if let Some(objects) = objects {
        if objects.as_os_str().as_bytes().contains(&b':') {
            return Err(Error::unsupported("ambiguous object directory"));
        }
        cmd.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects);
    }
    let mut upload = Upload::spawn_inherited(cmd, None).map_err(transport_error)?;
    let aborted = || Error::invalid(format!("remote helper '{name}' aborted session"));
    upload
        .input
        .write_all(b"capabilities\n")
        .map_err(|e| if e.kind() == io::ErrorKind::BrokenPipe { aborted() } else { transport_error(e) })?;
    let mut input = BufReader::new(upload.output);
    let (mut connect, mut import, mut mapped) = (None, false, false);
    let (mut export, mut no_update, mut heads) = (false, false, false);
    let (mut fetch, mut push, mut option) = (false, false, false);
    let mut object_format = false;
    for _ in 0..128 {
        if input.fill_buf().map_err(transport_error)?.is_empty() {
            return Err(aborted());
        }
        let cap = line(&mut input)?;
        match cap.as_slice() {
            b"" => {
                upload.output = Box::new(input);
                return Ok(Helper {
                    upload,
                    dir,
                    connect,
                    fetch,
                    push: push && (!mapped || no_update),
                    option,
                    object_format,
                    initial_config,
                    import,
                    mapped,
                    export: export && no_update && heads,
                });
            }
            b"fetch" | b"*fetch" => fetch = true,
            b"push" | b"*push" => push = true,
            b"option" | b"*option" => option = true,
            b"object-format" => object_format = true,
            b"connect" | b"*connect" => connect = Some(Connect::Duplex),
            b"stateless-connect" | b"*stateless-connect" => {
                // Duplex takes precedence in either order. Never request a stateless receive-pack.
                if objects.is_none() && matches!(version, Version::V2) {
                    connect.get_or_insert(Connect::Stateless);
                }
            }
            b"import" | b"*import" => import = true,
            b"export" => export = true,
            b"no-private-update" => no_update = true,
            c if let Some(raw) = c.strip_prefix(b"refspec ") => {
                super::refspec::Spec::fetch(raw).map_err(|_| Error::invalid("invalid remote helper refspec"))?;
                heads |= raw.starts_with(b"refs/heads/*:refs/") && raw.ends_with(b"/*");
                mapped = true;
            }
            [b'*', ..] => return Err(Error::unsupported("mandatory remote helper capability")),
            b"bidi-import" => mapped = true,
            _ => (),
        }
    }
    Err(Error::invalid("too many remote helper capabilities"))
}

/// Archive starts directly with the argument batch, not upload-pack discovery.
pub(crate) fn archive(
    cwd: &Path,
    name: &str,
    address: &OsStr,
    alias: &[u8],
    version: Version,
) -> Result<(Upload, bool)> {
    let mut helper = start(cwd, name, address, alias, None, version)?;
    helper.standard_options(&Controls::default(), None)?;
    let unavailable = || Error::invalid("can't connect to subservice git-upload-archive");
    let request: &[u8] = match helper.connect {
        Some(Connect::Duplex) => b"connect git-upload-archive\n",
        Some(Connect::Stateless) => b"stateless-connect git-upload-archive\n",
        None => return Err(unavailable()),
    };
    if !helper.connect_service(request)? {
        return Err(unavailable());
    }
    let stateless = matches!(helper.connect, Some(Connect::Stateless));
    Ok((helper.into_upload(), stateless))
}

impl Helper {
    fn into_upload(mut self) -> Upload {
        self.upload.output = Box::new(ScopedOutput { output: self.upload.output, _dir: self.dir });
        self.upload
    }

    pub(super) fn open(
        mut self,
        operation: Operation,
        controls: Controls<'_>,
        family: Option<fori_net::process::Family>,
    ) -> Result<Peer> {
        let push = operation == Operation::Push;
        let batch = match operation {
            Operation::List => self.fetch || self.import,
            Operation::Clone | Operation::Fetch { .. } => self.fetch,
            Operation::Push => self.push,
        };
        let snapshot = matches!(operation, Operation::Clone | Operation::Fetch { .. }) && self.import && !self.mapped;
        if self.connect.is_some() || batch || family.is_some() {
            let accepted = self.standard_options(&controls, family)?;
            if self.try_connect(operation)? {
                let peer = match self.connect {
                    Some(Connect::Stateless) => Negotiated::stateless(self.into_upload()),
                    _ => Negotiated::start(self.into_upload()),
                };
                return peer.map(Peer::Wire).map_err(transport_error);
            }
            if !accepted {
                return Err(Error::unsupported("remote helper declined requested option"));
            }
            if batch {
                return self.list(operation, controls).map(Peer::Helper);
            }
            if self.connect.is_some() && !snapshot {
                return Err(Error::unsupported("remote helper declined connect"));
            }
        } else if snapshot {
            // Plain import has always supported quiet helpers without a verbosity option.
            if !self.standard_options(&controls, None)? && (controls.progress.is_some() || controls.verbose != 0) {
                return Err(Error::unsupported("helper progress or verbosity without fetch capability"));
            }
        }
        if snapshot {
            if controls.depth.is_some() {
                return Err(Error::unsupported("shallow helper snapshot"));
            }
            return self.list(operation, controls)?.snapshot().map(Peer::Bundle);
        }
        if push && self.export {
            self.upload.input.write_all(b"list for-push\n").map_err(transport_error)?;
            let mut input = BufReader::new(self.upload.output);
            if !line(&mut input)?.is_empty() {
                return Err(Error::unsupported("helper export requires an empty destination"));
            }
            self.upload.output = Box::new(input);
            return Ok(Peer::Wire(Negotiated::empty_export(self.into_upload(), export_branch)));
        }
        Err(Error::unsupported("remote helper without connect"))
    }

    fn try_connect(&mut self, operation: Operation) -> Result<bool> {
        let request: &[u8] = match (self.connect, operation) {
            (None, _) => return Ok(false),
            (Some(Connect::Duplex), Operation::Push) => b"connect git-receive-pack\n",
            (Some(Connect::Duplex), _) => b"connect git-upload-pack\n",
            (Some(Connect::Stateless), _) => b"stateless-connect git-upload-pack\n",
        };
        self.connect_service(request)
    }

    // transport-helper.c:run_connect. A blank line can share a read with the wire greeting.
    fn connect_service(&mut self, request: &[u8]) -> Result<bool> {
        self.upload.input.write_all(request).map_err(transport_error)?;
        let mut input = BufReader::new(std::mem::replace(&mut self.upload.output, Box::new(io::empty())));
        match line(&mut input)?.as_slice() {
            b"" => {
                self.upload.output = Box::new(input);
                Ok(true)
            }
            b"fallback" if input.buffer().is_empty() => {
                self.upload.output = input.into_inner();
                Ok(false)
            }
            _ => Err(Error::invalid("unexpected helper connect response")),
        }
    }

    fn import(mut self, name: &[u8], expected: &[u8], format: Format) -> Result<bundle::Source> {
        // Only the stream may supply the tip, never refs left in the helper's GIT_DIR.
        let scratch = Claimed::scratch(None)?;
        // Reftable preserves branch bytes even on filesystems that require UTF-8 paths.
        let short = name.strip_prefix(b"refs/heads/").ok_or_else(|| Error::unsupported("remote import branch"))?;
        let args = [
            b"init".as_slice(),
            b"--bare",
            b"-q",
            b"--ref-format=reftable",
            b"--object-format",
            format.name().as_bytes(),
            b"-b",
            short,
            b".",
        ]
        .map(OsStr::from_bytes);
        native(&scratch, &args, Stdio::null(), |_| Ok(())).map_err(transport_error)?;
        self.upload.input.write_all(&[b"import ".as_slice(), name, b"\n\n\n"].concat()).map_err(transport_error)?;
        native(&scratch, &["fast-import", "--quiet", "--done"], Stdio::null(), |pipe| {
            io::copy(&mut self.upload.output, pipe).map(|_| ())
        })
        .map_err(transport_error)?;
        self.upload.finish().map_err(transport_error)?;
        native(&scratch, &["bundle", "create", "snapshot.bundle", "--all"], Stdio::null(), |_| Ok(()))
            .map_err(transport_error)?;
        let source = bundle::Source::open(&scratch.path().join("snapshot.bundle"))?;
        let refs = &source.header.refs;
        let branch = refs.iter().find(|(n, _)| n == name);
        if source.header.format != format
            || refs.len() != 2
            || !branch.is_some_and(|(_, tip)| {
                (expected.is_empty() || tip.eq_ignore_ascii_case(expected))
                    && refs.iter().any(|(n, id)| n == b"HEAD" && id == tip)
            })
        {
            return Err(Error::invalid("imported refs do not match helper list"));
        }
        Ok(source)
    }
}

fn native(
    dir: &Claimed,
    args: &[impl AsRef<OsStr>],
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
        return Err(io::Error::other(format!("snapshot {} failed", args[0].as_ref().to_string_lossy())));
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
