use crate::{Context, ExitStatus, output_error};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_odb::{Connectivity, ReceiveOptions, ReceivePhase};

#[derive(Clone, Copy)]
enum Verify {
    Quiet,
    Details,
    Summary,
}

#[derive(Default)]
struct Mode {
    shallow: Option<std::path::PathBuf>,
    header: Vec<u8>,
    report_end: bool,
    midx: bool,
    verify: Option<Verify>,
    reverse: bool,
    verbose: bool,
    connected: bool,
}

/// receive-pack reads the header to choose between unpacking and indexing.
/// The checksum and offsets must still include those twelve bytes.
pub(crate) fn pack_header(raw: &[u8]) -> Result<Vec<u8>> {
    let bad = || Error::invalid("invalid pack header");
    let text = std::str::from_utf8(raw).map_err(|_| bad())?;
    let (version, count) = text.split_once(',').ok_or_else(bad)?;
    let mut header = Vec::with_capacity(12);
    header.extend_from_slice(b"PACK");
    for number in [version, count] {
        header.extend_from_slice(&number.parse::<u32>().map_err(|_| bad())?.to_be_bytes());
    }
    Ok(header)
}

use std::collections::BTreeSet;

fn local_cut<H: HashKind>(ctx: &Context<'_>) -> Result<BTreeSet<Id<H>>> {
    use std::io::BufRead;
    let path = match ctx.repo.local_env("GIT_SHALLOW_FILE") {
        Some(path) if path.is_empty() => return Ok(BTreeSet::new()),
        Some(path) => ctx.cwd.join(path),
        None => ctx.repo.layout.common_dir.join("shallow"),
    };
    let read = |e| Error::io("read shallow file", &path, e);
    let file = match fori_core::open_regular(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        result => result.map_err(read)?.0,
    };
    io::BufReader::new(file)
        .split(b'\n')
        .map(|line| Id::from_hex(&line.map_err(read)?).ok_or_else(|| Error::corrupt("invalid shallow boundary")))
        .collect()
}

struct Links<'a, H: HashKind> {
    cut: BTreeSet<Id<H>>,
    history: fori_history::History<'a, H>,
    external: bool,
    promisor: bool,
    tag: bool,
    local: Vec<Id<H>>,
}
impl<H: HashKind> Connectivity<H> for Links<'_, H> {
    fn received(&mut self, _: Id<H>, kind: ObjectKind, _: Option<&[u8]>) {
        self.tag = kind == ObjectKind::Tag;
    }
    fn local_link(&mut self, id: &Id<H>) {
        self.local.push(*id);
    }
    fn shallow_cut(&self, commit: &Id<H>) -> bool {
        self.cut.contains(commit)
    }
    fn check_parent(&mut self, commit: &Id<H>, parent: &Id<H>) -> Result<()> {
        if self.shallow_cut(commit) {
            return Ok(());
        }
        self.check(parent, ObjectKind::Commit)
    }
    fn check(&mut self, id: &Id<H>, kind: ObjectKind) -> Result<()> {
        match self.history.check(id, kind) {
            Err(e) if self.promisor && matches!(e.reason(), Reason::Missing(_)) => return Ok(()),
            result => result?,
        }
        self.external = true;
        // Like index-pack, follow tag targets, parents and trees, not direct tree-to-blob edges.
        if self.promisor && (self.tag || kind != ObjectKind::Blob) {
            self.local.push(*id);
        }
        Ok(())
    }
}

// Protect local dependencies before exposing an incoming promise. Never turn an
// ordinary source pack into a promise or grant permission to retire it.
pub(crate) fn protect_links<H: HashKind>(
    store: &fori_odb::ObjectStore<H>,
    incoming: fori_odb::VerifiedIds<'_, H>,
    local: Vec<Id<H>>,
    opts: &ReceiveOptions,
    midx: bool,
) -> Result<Option<fori_odb::ReceivedPack<H>>> {
    protect_links_at(store, incoming, local, opts, midx, &BTreeSet::new())
}

pub(crate) fn protect_links_at<H: HashKind>(
    store: &fori_odb::ObjectStore<H>,
    incoming: fori_odb::VerifiedIds<'_, H>,
    local: Vec<Id<H>>,
    opts: &ReceiveOptions,
    midx: bool,
    cut: &BTreeSet<Id<H>>,
) -> Result<Option<fori_odb::ReceivedPack<H>>> {
    if local.is_empty() {
        return Ok(None);
    }
    let source = incoming.source();
    let mut fresh = std::collections::BTreeMap::new();
    let Some(ids) = crate::pack_objects::local_dependencies(store, incoming, local, midx, cut, &mut fresh)? else {
        return Ok(None);
    };
    let options = ReceiveOptions {
        keep: Some(Vec::new()),
        promisor: Some(Vec::new()),
        private_markers: opts.private_markers,
        fsync_method: opts.fsync_method,
        fsync_pack: opts.fsync_pack,
        fsync_index: opts.fsync_index,
        no_reverse_index: opts.no_reverse_index,
        index_v1: opts.index_v1,
        ..Default::default()
    };
    store.install_protection(&ids, &options, source, &fresh).map(Some)
}
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;

/// Git accepts decimal, octal and hexadecimal inclusive cutoffs. The
/// offset table's high bit must remain available to address the 64-bit table.
pub(super) fn index_version(raw: &[u8], packing: bool, limit: &mut Option<u32>) -> Result<bool> {
    let text = String::from_utf8_lossy(raw);
    let bad = || {
        if packing {
            Error::invalid(format!("bad index version '{text}'"))
        } else {
            Error::invalid(format!("bad --index-version={text}"))
        }
    };
    let (version, cutoff) = text.split_once(',').map_or((text.as_ref(), None), |(v, c)| (v, Some(c)));
    let v1 = match version {
        "0" | "1" => true,
        "2" => false,
        _ if packing && version.parse::<u64>().is_ok_and(|v| v > 2) => {
            return Err(Error::invalid(format!("unsupported index version {text}")));
        }
        _ => return Err(bad()),
    };
    if let Some(value) = cutoff {
        let (digits, radix) = if let Some(hex) = value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")) {
            (hex, 16)
        } else if value.starts_with('0') {
            (value, 8)
        } else if value.is_empty() && !packing {
            ("0", 10)
        } else {
            (value, 10)
        };
        *limit = Some(u32::from_str_radix(digits, radix).ok().filter(|&n| n < 0x8000_0000).ok_or_else(bad)?);
    }
    Ok(v1)
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run_with_boundary(ctx, args, None)
}

pub(super) fn run_with_boundary(
    ctx: &mut Context<'_>,
    args: &[OsString],
    shallow: Option<&std::path::Path>,
) -> Result<ExitStatus> {
    dispatch(Location::Repository(ctx), args, shallow)
}

pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(Location::Standalone(ctx), args, None)
}

enum Location<'a, 'b> {
    Repository(&'a mut Context<'b>),
    Standalone(&'a mut crate::Standalone<'b>),
}

impl<'a> Location<'a, '_> {
    fn output(self) -> &'a mut dyn io::Write {
        match self {
            Self::Repository(ctx) => ctx.out,
            Self::Standalone(ctx) => ctx.out,
        }
    }
}

fn dispatch(location: Location<'_, '_>, args: &[OsString], shallow: Option<&std::path::Path>) -> Result<ExitStatus> {
    let (cwd, config, default_format) = match &location {
        Location::Repository(ctx) => (&ctx.cwd, &ctx.repo.config, ctx.repo.layout.format),
        Location::Standalone(ctx) => (&ctx.cwd, &ctx.config, Format::Sha1),
    };
    let storage = fori_repo::Storage::new(config)?;
    let mut opts = ReceiveOptions {
        private_markers: true,
        fsync_method: storage.fsync_method,
        fsync_pack: storage.fsync_pack,
        fsync_index: storage.fsync_pack_metadata,
        compression: Some(storage.loose_compression),
        workers: storage.pack_threads,
        no_reverse_index: !storage.write_reverse_index,
        index_v1: match config.integer("pack.indexversion", 2)? {
            0 | 1 => true,
            2 => false,
            _ => return Err(Error::invalid("invalid pack.indexVersion")),
        },
        ..Default::default()
    };
    let mut mode = Mode { shallow: shallow.map(|file| cwd.join(file)), ..Default::default() };
    let mut stdin = false;
    let mut format = None;
    let mut fsck = Vec::new();
    let mut progress_title = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let bytes = arg.as_bytes();
        match bytes {
            b"--stdin" => stdin = true,
            b"--report-end-of-input" => mode.report_end = true,
            b"--promisor" => opts.promisor = Some(Vec::new()),
            _ if let Some(message) = bytes.strip_prefix(b"--promisor=") => {
                let mut marker = message.to_vec();
                if !marker.is_empty() {
                    marker.push(b'\n');
                }
                opts.promisor = Some(marker);
            }
            _ if let Some(raw) = bytes.strip_prefix(b"--pack_header=") => mode.header = pack_header(raw)?,
            b"--verify" => mode.verify = Some(Verify::Quiet),
            b"--verify-stat" => mode.verify = Some(Verify::Details),
            b"--verify-stat-only" => mode.verify = Some(Verify::Summary),
            b"-v" => mode.verbose = true,
            b"--progress-title" => {
                if progress_title.is_some() {
                    return crate::help::usage_error(b"index-pack");
                }
                progress_title = args.next();
                if progress_title.is_none() {
                    return crate::help::usage_error(b"index-pack");
                }
            }
            b"--check-self-contained-and-connected" => mode.connected = true,
            _ if let Some(limit) = bytes.strip_prefix(b"--max-input-size=") => {
                opts.max_input_size = crate::revision::number(limit)? as u64;
            }
            b"--fix-thin" => opts.fix_thin = true,
            b"--strict" => opts.strict = true,
            b"--fsck-objects" => opts.fsck_objects = true,
            _ if bytes.starts_with(b"--strict=") || bytes.starts_with(b"--fsck-objects=") => {
                opts.strict |= bytes.starts_with(b"--strict=");
                opts.fsck_objects = true;
                let settings = bytes.splitn(2, |&b| b == b'=').nth(1).unwrap_or_default();
                for setting in settings.split(|&b| matches!(b, b',' | b' ' | b'|')).filter(|s| !s.is_empty()) {
                    let mut pair = setting.splitn(2, |&b| matches!(b, b'=' | b':'));
                    let key = pair.next().unwrap_or_default();
                    let value = pair.next().ok_or_else(|| Error::invalid("invalid fsck option"))?;
                    fsck.push((key, value));
                }
            }
            b"--keep" => {
                opts.keep = Some(Vec::new());
                opts.explicit_keep = true;
            }
            b"--rev-index" => {
                mode.reverse = true;
                opts.no_reverse_index = false;
            }
            _ if let Some(raw) = bytes.strip_prefix(b"--index-version=") => {
                opts.index_v1 = index_version(raw, false, &mut opts.index_offset_limit)?;
            }
            b"--no-rev-index" => {
                mode.reverse = false;
                opts.no_reverse_index = true;
            }
            b"-o" => opts.output = Some(cwd.join(args.next().ok_or_else(|| Error::invalid("missing index path"))?)),
            _ if let Some(message) = bytes.strip_prefix(b"--keep=") => {
                opts.keep = Some(message.to_vec());
                opts.explicit_keep = true;
            }
            _ if bytes.starts_with(b"--object-format=") => {
                format = Some(Format::from_name(&bytes[16..]).ok_or_else(|| Error::invalid("unknown object format"))?)
            }
            _ if bytes.starts_with(b"--threads=") => {
                let n = crate::revision::number(&bytes[10..])?;
                opts.workers = (n != 0).then_some(n);
            }
            b"--git-completion-helper" | b"--git-completion-helper-all" => {
                return crate::help::usage_error(b"index-pack");
            }
            _ if bytes.starts_with(b"-") => return Err(Error::unsupported("index-pack option")),
            _ if opts.pack_path.is_none() => opts.pack_path = Some(cwd.join(OsStr::from_bytes(bytes))),
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if opts.promisor.is_some() {
        mode.midx = config.boolean("core.multipackindex", true)?;
        if !stdin || opts.pack_path.is_some() {
            return Err(Error::invalid("--promisor requires --stdin without a pack name"));
        }
        if opts.output.is_some() || mode.shallow.is_some() || mode.connected || opts.strict {
            return Err(Error::unsupported("promisor index-pack with custom output, shallow or strict connectivity"));
        }
    }
    if mode.verify.is_some() && (stdin || opts.keep.is_some() || opts.output.is_some()) {
        return Err(Error::invalid("incompatible options for --verify"));
    }
    if !stdin && !mode.header.is_empty() {
        return Err(Error::invalid("--pack_header requires --stdin"));
    }
    if !stdin && opts.fix_thin {
        return Err(Error::invalid("--fix-thin requires --stdin"));
    }
    if !opts.no_reverse_index && opts.output.as_ref().is_some_and(|path| path.extension().is_none_or(|e| e != "idx")) {
        return Err(Error::invalid("index file name must end with .idx"));
    }
    if !stdin && opts.pack_path.is_none() {
        return Ok(ExitStatus::Usage);
    }
    if stdin && matches!(location, Location::Standalone(_)) {
        return Err(Error::invalid("--stdin requires a git repository"));
    }
    if stdin && format.is_some() {
        return Err(Error::invalid("--object-format cannot be used with --stdin"));
    }
    if opts.output.is_none() && opts.pack_path.as_ref().is_some_and(|p| p.extension().is_none_or(|e| e != "pack")) {
        return Err(Error::invalid("packfile name must end with .pack"));
    }
    let format = format.unwrap_or(default_format);
    opts.fsck.modules = Some(modules);
    for (key, value) in fsck {
        match format {
            Format::Sha1 => opts.fsck.setting::<Sha1>(key, value, cwd)?,
            Format::Sha256 => opts.fsck.setting::<Sha256>(key, value, cwd)?,
        }
    }
    match format {
        Format::Sha1 => receive::<Sha1>(location, opts, stdin, mode),
        Format::Sha256 => receive::<Sha256>(location, opts, stdin, mode),
    }
}
pub(crate) fn modules(bytes: &[u8], policy: &fori_odb::Fsck) -> Result<()> {
    let mut config = fori_repo::Config::default();
    if config.parse(fori_repo::Source { scope: fori_repo::Scope::Local, file: None }, bytes).is_err() {
        return policy.issue("gitmodulesparse");
    }
    for (_, key, value) in config.entries() {
        let Some(key) = key.strip_prefix(b"submodule.") else { continue };
        let Some(at) = key.iter().rposition(|&b| b == b'.') else { continue };
        let (name, attr) = key.split_at(at);
        if name.is_empty() || name.split(|&b| matches!(b, b'/' | b'\\')).any(|part| part == b"..") {
            policy.issue("gitmodulesname")?;
        }
        let Some(value) = value else { continue };
        match attr {
            b".path" if value.starts_with(b"-") => policy.issue("gitmodulespath")?,
            b".update" if value.starts_with(b"!") => policy.issue("gitmodulesupdate")?,
            b".url" if invalid_url(value) => policy.issue("gitmodulesurl")?,
            _ => (),
        }
    }
    Ok(())
}
fn invalid_url(mut url: &[u8]) -> bool {
    if url.starts_with(b"-") {
        return true;
    }
    let curl = [b"http:".as_slice(), b"https:", b"ftp:", b"ftps:"].into_iter().find_map(|scheme| {
        let tail = url.strip_prefix(scheme)?;
        tail.strip_prefix(b":").or_else(|| tail.starts_with(b"//").then_some(url))
    });
    let newline = url.contains(&b'\n') || url.windows(3).any(|w| w.eq_ignore_ascii_case(b"%0a"));
    if let Some(curl) = curl {
        return newline || !valid_curl_url(curl);
    }
    // Git validates both separator spellings even on Unix: the same
    // .gitmodules can later be checked out on a different platform.
    let mut parent = false;
    let mut relative = false;
    loop {
        match url {
            [b'.', b'.', b'/' | b'\\', tail @ ..] => {
                parent = true;
                url = tail;
            }
            [b'.', b'/' | b'\\', tail @ ..] => url = tail,
            _ => break,
        }
        relative = true;
    }
    (parent && matches!(url.first(), Some(b':' | b'/'))) || ((relative || url.starts_with(b"git://")) && newline)
}
// Structural checks in Git urlmatch.c:url_normalize, used only by curl transports.
fn valid_curl_url(url: &[u8]) -> bool {
    let Some(n) = url.iter().position(|&c| c == b':') else { return false };
    let (scheme, tail) = url.split_at(n);
    let Some(rest) = tail.strip_prefix(b"://") else { return false };
    if !scheme.first().is_some_and(u8::is_ascii_alphabetic)
        || !scheme.iter().all(|c| c.is_ascii_alphanumeric() || b"+.-".contains(c))
    {
        return false;
    }
    if rest.split(|&c| c == b'%').skip(1).any(|s| !s.get(..2).is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)))
    {
        return false;
    }
    let end = rest.iter().position(|c| b"/?#".contains(c)).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let host = authority.splitn(2, |&c| c == b'@').last().unwrap_or_default();
    let empty = host.is_empty() || host.starts_with(b":");
    if empty && !scheme.eq_ignore_ascii_case(b"file") {
        return false;
    }
    if !host.iter().all(|c| c.is_ascii_alphanumeric() || b".-_[:]".contains(c)) {
        return false;
    }
    if let Some(n) = host.iter().rposition(|&c| matches!(c, b':' | b']'))
        && let Some(port) = host.split_at(n).1.strip_prefix(b":")
        && !port.is_empty()
        && (empty
            || !port.iter().all(u8::is_ascii_digit)
            || std::str::from_utf8(port).ok().and_then(|s| s.parse::<u16>().ok()).unwrap_or_default() == 0)
    {
        return false;
    }
    let path = path.split(|c| matches!(c, b'?' | b'#')).next().unwrap_or_default();
    let mut depth = 0usize;
    for mut component in path.strip_prefix(b"/").unwrap_or(path).split(|&c| c == b'/') {
        let mut dots = 0;
        while !component.is_empty() && dots < 3 {
            if let Some(tail) = component
                .strip_prefix(b".")
                .or_else(|| component.strip_prefix(b"%2e"))
                .or_else(|| component.strip_prefix(b"%2E"))
            {
                component = tail;
                dots += 1;
            } else {
                break;
            }
        }
        match (component.is_empty(), dots) {
            (true, 1) => (),
            (true, 2) => {
                let Some(parent) = depth.checked_sub(1) else { return false };
                depth = parent;
            }
            _ => depth += 1,
        }
    }
    true
}
fn receive<H: HashKind>(
    location: Location<'_, '_>,
    mut opts: ReceiveOptions,
    stdin: bool,
    mode: Mode,
) -> Result<ExitStatus> {
    let cut = match &location {
        Location::Repository(ctx) if opts.promisor.is_some() => local_cut(ctx)?,
        _ => BTreeSet::new(),
    };
    let store = match &location {
        Location::Repository(ctx) => ctx.objects::<H>()?,
        Location::Standalone(_) => fori_odb::ObjectStore::<H>::standalone()?,
    };
    let boundary = match mode.shallow {
        Some(path) if stdin && !mode.connected => Some(crate::transfer::shallow::Boundary::<H>::from_file(path, None)?),
        Some(_) => return Err(Error::unsupported("index-pack boundary outside streaming verification")),
        None => None,
    };
    opts.progress = mode.verbose.then_some(report_progress);
    let progress = mode
        .verbose
        .then(|| fori_core::trace::region("progress", if stdin { "Receiving objects" } else { "Indexing objects" }));
    let received = if stdin {
        opts.pipe = std::fs::metadata("/dev/stdin").is_ok_and(|m| m.file_type().is_fifo() || m.file_type().is_socket());
        use std::io::Read;
        store.receive(mode.header.as_slice().chain(io::stdin().lock()), &opts)?
    } else {
        store.receive_file(&opts)?
    };
    drop(progress);
    if mode.report_end {
        // Signal the parent after the trailer, before delta resolution.
        io::Write::write_all(&mut io::stderr().lock(), b"\0").map_err(output_error)?;
    }
    let status = |external| if mode.connected && external { ExitStatus::Failure } else { ExitStatus::Success };
    if let Some(verify) = mode.verify {
        let mut out = location.output();
        return received.inspect(mode.connected, |verified, external, missing_modules| {
            let path = opts.pack_path.as_deref().ok_or_else(|| Error::invalid("missing pack path"))?;
            let index = crate::verify_pack::index::<H>(path)?;
            // --rev-index verifies a sidecar if present; it does not require one.
            let validation =
                if mode.reverse && std::fs::metadata(path.with_extension("rev")).is_ok_and(|m| !m.is_file()) {
                    Err(Error::invalid("reverse index validation error"))
                } else {
                    verified.verify_index(&index).map_err(|e| Error::invalid(format!("index validation error: {e}")))
                };
            if !matches!(verify, Verify::Quiet) {
                // Git prints the physical scan before comparing the generated sidecars.
                let rows = match &validation {
                    Ok(rows) => rows,
                    Err(_) => &verified.stats()?,
                };
                crate::verify_pack::report(&mut out, rows, matches!(verify, Verify::Summary)).map_err(output_error)?;
            }
            validation?;
            for id in missing_modules {
                writeln!(out, "{id}").map_err(output_error)?;
            }
            Ok(status(external))
        });
    }
    let mut links = Links {
        cut,
        history: fori_history::History::new(&store, Default::default()),
        external: false,
        promisor: opts.promisor.is_some(),
        tag: false,
        local: Vec::new(),
    };
    let (verified, missing_modules) = if let Some(boundary) = boundary {
        (received.verify(&mut boundary.links(&store))?, Vec::new())
    } else if mode.connected {
        (received.verify_tips(&mut links, &[])?, Vec::new())
    } else if opts.fsck_objects && !opts.strict {
        received.verify_for_index(&mut links, || match &location {
            Location::Repository(ctx) => crate::fsck::has_promisor(ctx),
            Location::Standalone(_) => Ok(false),
        })?
    } else {
        (received.verify(&mut links)?, Vec::new())
    };
    let status = status(links.external);
    let _protection = if links.cut.is_empty() {
        protect_links(&store, verified.ids(), links.local, &opts, mode.midx)?
    } else {
        protect_links_at(&store, verified.ids(), links.local, &opts, mode.midx, &links.cut)?
    };
    let result = verified.install()?;
    if let Some(guard) = result.guard {
        guard.persist();
    }
    let out = location.output();
    if stdin {
        out.write_all(if result.kept { b"keep\t" } else { b"pack\t" }).map_err(output_error)?;
    }
    writeln!(out, "{}", result.checksum).map_err(output_error)?;
    out.write_all(&result.tail).map_err(output_error)?;
    for id in missing_modules {
        writeln!(out, "{id}").map_err(output_error)?;
    }
    Ok(status)
}

fn report_progress(phase: ReceivePhase, count: u64, total: u64, done: bool) {
    use std::io::Write;
    let err = io::stderr();
    if !done && rustix::termios::tcgetpgrp(&err).is_ok_and(|pgid| pgid != rustix::process::getpgrp()) {
        return;
    }
    let title = match phase {
        ReceivePhase::Receiving => "Receiving objects",
        ReceivePhase::Indexing => "Indexing objects",
        ReceivePhase::Resolving => "Resolving deltas",
    };
    let suffix = if done { ", done.\n" } else { "\r" };
    let _ = write!(err.lock(), "{title}: {:3}% ({count}/{total}){suffix}", count * 100 / total);
}
