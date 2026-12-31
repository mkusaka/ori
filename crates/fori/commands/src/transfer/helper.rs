//! Explicit third-party helpers. Keep the control reader attached when switching to pack bytes.
use super::{Snapshot, source::Peer, transport_error};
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
    marks: bool,
    private: Vec<Vec<u8>>,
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

const LINE_LIMIT: usize = 8192;

fn push_name(name: &[u8]) -> Result<()> {
    fori_refs::RefName::qualified(name)?;
    // Never dispatch an update whose shortest successful status cannot fit in the reader.
    if name.len() > LINE_LIMIT - b"ok \n".len() {
        return Err(Error::unsupported("remote helper push name too long"));
    }
    Ok(())
}

fn line(input: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(LINE_LIMIT as u64).read_until(b'\n', &mut bytes).map_err(transport_error)?;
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
    let mut marks = false;
    let mut private = Vec::new();
    const MAPPING_LIMIT: usize = 64 * 1024;
    let mut private_bytes = 0;
    let mut bidi = false;
    for _ in 0..128 {
        if input.fill_buf().map_err(transport_error)?.is_empty() {
            return Err(aborted());
        }
        let cap = line(&mut input)?;
        let required = cap.strip_prefix(b"*");
        match required.unwrap_or(&cap) {
            b"" if required.is_none() => {
                if private.is_empty() && (import || bidi || export) {
                    eprintln!("warning: this remote helper should implement refspec capability");
                }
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
                    marks,
                    private: if marks || bidi || private_bytes > MAPPING_LIMIT {
                        Vec::new()
                    } else {
                        private_specs(private)
                    },
                    export: export && no_update && heads && !marks,
                });
            }
            b"fetch" => fetch = true,
            b"push" => push = true,
            b"option" => option = true,
            b"object-format" => object_format = true,
            b"connect" => connect = Some(Connect::Duplex),
            b"stateless-connect" => {
                // Duplex takes precedence in either order. Never request a stateless receive-pack.
                if objects.is_none() && matches!(version, Version::V2) {
                    connect.get_or_insert(Connect::Stateless);
                }
            }
            b"import" => import = true,
            b"export" => export = true,
            b"no-private-update" => no_update = true,
            c if let Some(raw) = c.strip_prefix(b"refspec ") => {
                super::refspec::Spec::fetch(raw).map_err(|_| Error::invalid("invalid remote helper refspec"))?;
                heads |= raw.starts_with(b"refs/heads/*:refs/") && raw.ends_with(b"/*");
                // Never use a truncated prefix of the advertised mappings.
                private_bytes += raw.len();
                if private_bytes <= MAPPING_LIMIT {
                    private.push(raw.to_vec());
                }
                mapped = true;
            }
            // Marks and bidirectional import are recognized only to disable unsupported transfers.
            _ if required.is_some() => return Err(Error::unsupported("mandatory remote helper capability")),
            c if c.starts_with(b"export-marks ") || c.starts_with(b"import-marks ") => marks = true,
            b"bidi-import" => {
                mapped = true;
                bidi = true;
            }
            _ => (),
        }
    }
    Err(Error::invalid("too many remote helper capabilities"))
}

// Preserve source precedence while requiring disjoint private destinations.
fn private_specs(mut specs: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    // Preserve branch-first planning for the two wildcard namespaces.
    if specs.len() == 2 && specs[0].starts_with(b"refs/tags/*:") && specs[1].starts_with(b"refs/heads/") {
        specs.swap(0, 1);
    }
    let mut sources = std::collections::HashSet::new();
    let mut destinations = Vec::new();
    let mut keep = Vec::new();
    let mut heads = false;
    let mut tag_pattern = false;
    for raw in &specs {
        let mut fields = raw.splitn(2, |&b| b == b':');
        let source = fields.next().unwrap_or_default();
        let Some(dst) = fields.next().filter(|name| name.starts_with(b"refs/private/")) else {
            return Vec::new();
        };
        let covered = if source.starts_with(b"refs/heads/") {
            heads = true;
            sources.contains(b"refs/heads/*".as_slice())
        } else if source.starts_with(b"refs/tags/") {
            tag_pattern |= source.contains(&b'*');
            sources.contains(b"refs/tags/*".as_slice())
        } else if source == b"HEAD" {
            false
        } else {
            return Vec::new();
        };
        // The first applicable helper mapping wins. Validate even fully shadowed destinations.
        keep.push(!covered && sources.insert(source));
        // Compare whole namespace roots, including exact names that would block a directory.
        if raw.contains(&b'*') {
            if !dst.ends_with(b"/*") {
                return Vec::new();
            }
            destinations.push(dst[..dst.len() - 1].to_vec());
        } else {
            destinations.push([dst, b"/"].concat());
        }
    }
    if (tag_pattern && !heads) || !disjoint(&mut destinations) {
        return Vec::new();
    }
    specs.into_iter().zip(keep).filter(|(_, keep)| *keep).map(|(spec, _)| spec).collect()
}

// Slash-terminated names put an ancestor before its descendants even with a sibling like `a-alt`.
fn disjoint(destinations: &mut [Vec<u8>]) -> bool {
    destinations.sort_unstable();
    !destinations.windows(2).any(|pair| pair[1].starts_with(&pair[0]))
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
    helper.standard_options(&Controls::default(), None, None)?;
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
        selection: Option<Snapshot<'_>>,
    ) -> Result<Peer> {
        let thin = match operation {
            Operation::Push { thin, .. } => Some(thin),
            _ => None,
        };
        let batch = match operation {
            Operation::List => self.fetch || self.import,
            Operation::Clone | Operation::Fetch { .. } => self.fetch,
            Operation::Push { .. } => self.push,
        };
        // Bare clones already map branches to themselves. Only add distinct private destinations.
        let private_import = self.import && !batch && !self.private.is_empty();
        let selection = selection.filter(|intent| match intent {
            Snapshot::Revision { bare, .. } => private_import || !bare && !self.mapped && !self.marks,
            Snapshot::All { bare, .. } | Snapshot::Single { bare, .. } => !bare || private_import,
        });
        let snapshot = matches!(operation, Operation::Clone | Operation::Fetch { .. })
            && self.import
            && (!self.mapped || selection.is_some() && !self.private.is_empty());
        let export = thin.is_some() && self.export;
        let negotiate = self.connect.is_some() || batch || family.is_some();
        let accepted = if negotiate || snapshot || export && self.option {
            self.standard_options(&controls, family, thin)?
        } else {
            true
        };
        if matches!(selection, Some(Snapshot::Single { .. })) {
            self.option("followtags true", false)?;
        }
        if negotiate {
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
            if self.connect.is_some() && !snapshot && !export {
                return Err(Error::unsupported("remote helper declined connect"));
            }
        } else if !accepted && (controls.progress.is_some() || controls.verbose != 0) {
            return Err(Error::unsupported("helper snapshot progress or verbosity"));
        }
        if snapshot {
            if controls.depth.is_some() {
                return Err(Error::unsupported("shallow helper snapshot"));
            }
            return self.list(operation, controls)?.snapshot(selection).map(Peer::Bundle);
        }
        if export {
            let (helper, format) = self.list(operation, controls)?.empty_export()?;
            let options = helper.option;
            let mut peer = Negotiated::empty_export(helper.into_upload(), format, export_branches);
            if options && let Operation::Push { quote_high, .. } = operation {
                peer = peer.with_export_options(quote_high, batch::push_options);
            }
            return Ok(Peer::Wire(peer));
        }
        Err(Error::unsupported("remote helper without connect"))
    }

    fn try_connect(&mut self, operation: Operation) -> Result<bool> {
        let request: &[u8] = match (self.connect, operation) {
            (None, _) => return Ok(false),
            (Some(Connect::Duplex), Operation::Push { .. }) => b"connect git-receive-pack\n",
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

    fn import(mut self, name: &[u8], request: &[u8], format: Format) -> Result<bundle::Source> {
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
        let mut input = std::mem::replace(&mut self.upload.input, Box::new(io::sink()));
        std::thread::scope(|scope| -> io::Result<()> {
            // A helper may start streaming after the first command, before reading the rest.
            let writer = if request.len() > 4096 {
                Some(std::thread::Builder::new().spawn_scoped(scope, move || input.write_all(request))?)
            } else {
                input.write_all(request)?;
                drop(input);
                None
            };
            let imported = native(&scratch, &["fast-import", "--quiet", "--done"], Stdio::null(), |pipe| {
                io::copy(&mut self.upload.output, pipe).map(|_| ())
            });
            // Retire a failed helper before joining a writer blocked on its input.
            let finished = imported.and_then(move |()| self.upload.finish());
            if let Some(writer) = writer {
                let sent = writer.join().map_err(|_| io::Error::other("import request writer panicked"))?;
                finished?;
                return sent;
            }
            finished
        })
        .map_err(|error| {
            // Only a broken stdout should make the CLI raise SIGPIPE, not a rejected import.
            if error.kind() == io::ErrorKind::BrokenPipe {
                Error::invalid("helper snapshot import pipe closed")
            } else {
                transport_error(error)
            }
        })?;
        native(&scratch, &["bundle", "create", "snapshot.bundle", "--all"], Stdio::null(), |_| Ok(()))
            .map_err(transport_error)?;
        bundle::Source::open(&scratch.path().join("snapshot.bundle"))
    }
}

fn native(
    dir: &Claimed,
    args: &[impl AsRef<OsStr>],
    output: Stdio,
    send: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    // A private child may reject its input before the last write. Suppress SIGPIPE on this channel.
    let (stdin, mut input) = fori_core::child::socket_input()?;
    let mut child = Command::new(std::env::current_exe()?)
        .args(args)
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("LC_ALL", "C")
        .stdin(stdin)
        .stdout(output)
        .stderr(Stdio::null())
        .spawn()?;
    let sent = send(&mut input);
    drop(input);
    let status = fori_core::child::wait(&mut child)?;
    sent?;
    if !status.success() {
        return Err(io::Error::other(format!("snapshot {} failed", args[0].as_ref().to_string_lossy())));
    }
    Ok(())
}

// Build from the pack selected by the push driver, not a second lookup of mutable refs.
fn export_branches(
    helper: &mut Upload,
    format: Format,
    branches: &[(&[u8], fori_core::Hex)],
    pack: fori_net::session::push::PackWriter<'_>,
) -> io::Result<Vec<fori_net::session::push::Status>> {
    use std::io::Seek;
    let mut pending = std::collections::HashMap::new();
    for (i, &(name, _)) in branches.iter().enumerate() {
        push_name(name).map_err(io::Error::other)?;
        if pending.insert(name, i).is_some() {
            return Err(io::Error::other("duplicate helper export destination"));
        }
    }
    let dir = Claimed::scratch(None).map_err(io::Error::other)?;
    let init = ["init", "--bare", "-q", "--ref-format=reftable", "--object-format", format.name(), "."];
    native(&dir, &init, Stdio::null(), |_| Ok(()))?;
    native(&dir, &["index-pack", "--stdin"], Stdio::null(), pack)?;
    // Create the entire ref set in one private transaction before sending the export command.
    native(&dir, &["update-ref", "--stdin", "-z"], Stdio::null(), |pipe| {
        for (name, tip) in branches {
            pipe.write_all(b"create ")?;
            pipe.write_all(name)?;
            pipe.write_all(b"\0")?;
            pipe.write_all(tip.as_bytes())?;
            pipe.write_all(b"\0")?;
        }
        Ok(())
    })?;
    let mut data = fori_core::TempFile::new(dir.path(), fori_core::FileMode::Private).map_err(io::Error::other)?;
    native(
        &dir,
        &["fast-export", "--use-done-feature", "--signed-commits=abort", "--branches"],
        data.file().try_clone()?.into(),
        |_| Ok(()),
    )?;
    data.file_mut().rewind()?;
    helper.input.write_all(b"export\n")?;
    io::copy(data.file_mut(), &mut helper.input)?;
    let statuses = batch::push_statuses(helper, pending, true).map_err(io::Error::other)?;
    helper.end_helper()?;
    Ok(statuses)
}
