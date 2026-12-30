//! Fetch objects and print the requested advertised names. Unlike fetch,
//! this plumbing command never publishes tracking refs or FETCH_HEAD.
use crate::transfer::source::Peer;
use crate::{
    Context, ExitStatus,
    effects::refs,
    transfer::{self, map::Listing, receive, shallow},
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_net::protocol::Depth;
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    io::{self, Read},
    os::unix::ffi::OsStrExt,
};

#[derive(Default)]
struct Options<'a> {
    all: bool,
    include_tag: bool,
    verbose: bool,
    quiet: bool,
    no_progress: bool,
    filter: Option<fori_net::protocol::BlobFilter>,
    keep: bool,
    thin: bool,
    lock: bool,
    cloning: bool,
    depth: Option<Depth>,
    refs: BTreeSet<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut stdin = false;
    let mut diagnostic = false;
    let mut upload = None;
    let mut args = args.iter().map(|s| s.as_bytes()).peekable();
    while let Some(arg) = args.next_if(|a| a.starts_with(b"-")) {
        match arg {
            b"--" => break,
            b"--all" => opts.all = true,
            b"--include-tag" => opts.include_tag = true,
            b"-v" => opts.verbose = true,
            b"--no-filter" => opts.filter = None,
            _ if let Some(value) = arg.strip_prefix(b"--upload-pack=").or_else(|| arg.strip_prefix(b"--exec=")) => {
                if value.is_empty() {
                    return Err(Error::invalid("empty upload service"));
                }
                upload = Some(OsStr::from_bytes(value));
            }
            _ if let Some(value) = arg.strip_prefix(b"--filter=") => {
                let filter = receive::blob_filter(value)?;
                if !value.starts_with(b"blob:") || opts.filter.is_some() {
                    return Err(Error::unsupported("fetch-pack filter combination"));
                }
                opts.filter = Some(filter);
            }
            b"--diag-url" => diagnostic = true,
            b"--stdin" => stdin = true,
            b"--cloning" => opts.cloning = true,
            b"--keep" | b"-k" => opts.keep = true,
            b"--lock-pack" => opts.lock = true,
            b"--thin" => opts.thin = true,
            b"--no-progress" => opts.no_progress = true,
            b"-q" | b"--quiet" => opts.quiet = true,
            _ if let Some(value) = arg.strip_prefix(b"--depth=") => {
                opts.depth = Some(Depth::Absolute(shallow::number(value)?))
            }
            b"--git-completion-helper" | b"--git-completion-helper-all" => {
                return crate::help::usage_error(b"fetch-pack");
            }
            _ => return Err(Error::unsupported("fetch-pack option")),
        }
    }
    let Some(url) = args.next() else { return crate::help::usage_error(b"fetch-pack") };
    if diagnostic {
        return diagnose(ctx, url);
    }
    opts.refs.extend(args);
    let mut data = Vec::new();
    if stdin {
        const MAX: u64 = 64 << 20;
        let size =
            io::stdin().lock().take(MAX + 1).read_to_end(&mut data).map_err(|e| Error::io("read", "stdin", e))?;
        if size as u64 > MAX {
            return Err(Error::invalid("fetch-pack input too large"));
        }
        opts.refs.extend(data.split(|&b| b == b'\n').filter(|line| !line.is_empty()));
    }
    let cwd = transfer::setup_dir(&ctx.repo.layout, &ctx.cwd);
    let mut peer = transfer::open_upload(&ctx.repo.config, cwd, url, upload, None)?;
    // Unlike porcelain, fetch-pack requests server counters even with redirected stderr.
    if let Peer::Wire(wire) = &mut peer {
        wire.set_progress(!opts.no_progress, opts.quiet);
    }
    if matches!(peer, Peer::Bundle(_)) {
        return Err(Error::invalid("fetch-pack requires an upload-pack service"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => fetch::<Sha1>(ctx, opts, peer),
        Format::Sha256 => fetch::<Sha256>(ctx, opts, peer),
    }
}

// Diagnostics accept authorities that the actual transport cannot connect to.
fn diagnose(ctx: &mut Context<'_>, url: &[u8]) -> Result<ExitStatus> {
    use fori_net::endpoint::Endpoint;
    let mut output = [b"Diag: url=".as_slice(), url, b"\nDiag: protocol="].concat();
    if let Some(rest) = url.strip_prefix(b"git://").or_else(|| url.strip_prefix(b"file://")) {
        if rest.contains(&b'%') {
            return Err(Error::unsupported("escaped diagnostic URL"));
        }
        let slash = rest.iter().position(|&c| c == b'/').ok_or_else(|| Error::invalid("missing repository path"))?;
        let (authority, mut path) = rest.split_at(slash);
        if url.starts_with(b"git:") {
            output.extend_from_slice(b"git");
            if path.starts_with(b"/~") {
                path = &path[1..];
            }
        } else {
            output.extend_from_slice(b"file");
        }
        output.extend_from_slice(b"\nDiag: hostandport=");
        output.extend_from_slice(authority);
        output.extend_from_slice(b"\nDiag: path=");
        output.extend_from_slice(path);
    } else {
        match Endpoint::parse(url)? {
            Endpoint::Ssh { host, port, path } => {
                if path.is_empty() {
                    return Err(Error::invalid("missing repository path"));
                }
                output.extend_from_slice(b"ssh\nDiag: userandhost=");
                output.extend_from_slice(host.as_bytes());
                output.extend_from_slice(b"\nDiag: port=");
                output.extend_from_slice(port.as_deref().unwrap_or("NONE").as_bytes());
                output.extend_from_slice(b"\nDiag: path=");
                output.extend_from_slice(path.as_bytes());
            }
            Endpoint::Local(path) => {
                output.extend_from_slice(b"file\nDiag: hostandport=\nDiag: path=");
                output.extend_from_slice(path.as_os_str().as_bytes());
            }
            _ => return Err(Error::unsupported("diagnostic URL scheme")),
        }
    }
    output.push(b'\n');
    ctx.out.write_all(&output).map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

fn fetch<H: HashKind>(ctx: &mut Context<'_>, mut opts: Options<'_>, peer: Peer) -> Result<ExitStatus> {
    let (listing, mut session) = Listing::<H>::read(peer)?;
    if opts.include_tag
        && let transfer::source::Download::Wire(wire) = &mut session
    {
        wire.request_tags();
    }
    let store = ctx.objects::<H>()?;
    let refs = refs::store::<H>(ctx)?;
    let mut options = receive::options::<H>(ctx, opts.keep)?;
    options.explicit_keep(opts.keep);
    options.thin(opts.thin);
    if let Some(filter) = opts.filter {
        if !session.supports_filter() {
            eprintln!("warning: filtering not recognized by server, ignoring");
        } else {
            options.filter = filter;
            options.filtered_plumbing = true;
        }
    }
    if opts.cloning {
        options.clone_source(false);
    }
    let mut selected = Vec::new();
    for (name, id) in listing.advertised() {
        if opts.refs.remove(name) || opts.all {
            selected.push((name, id));
        }
    }
    let mut failed = false;
    for name in opts.refs {
        if let Some(id) = Id::<H>::from_hex(name) {
            if matches!(&session, transfer::source::Download::Wire(peer) if !peer.allows_unadvertised())
                && !listing.advertised().any(|(_, tip)| tip == id)
                && (opts.depth.is_some() || !store.stored(&id)?)
            {
                eprintln!("error: {}", receive::unadvertised(id));
                failed = true;
                continue;
            }
            selected.push((name, id));
        } else {
            eprintln!("error: no such remote ref {}", String::from_utf8_lossy(name));
            failed = true;
        }
    }
    if opts.verbose {
        for (name, id) in &selected {
            receive::report_want(&store, name, id)?;
        }
    }
    let pack = receive::fetch_pack(&options, session, opts.depth, &*refs, &store, &selected)?;
    // Plumbing transfers ownership of the keep to the caller, whereas
    // fetch releases it before publishing its own references.
    if let Some(pack) = pack {
        let label = if let Some(guard) = pack.guard {
            guard.persist();
            if opts.lock {
                let dir = &ctx.repo.layout.objects_dir;
                let root = dir.strip_prefix(&ctx.cwd).unwrap_or(dir);
                let path = root.join("pack").join(format!("pack-{}.keep", pack.checksum));
                for bytes in [b"lock ".as_slice(), path.as_os_str().as_bytes(), b"\n"] {
                    ctx.out.write_all(bytes).map_err(crate::output_error)?;
                }
            }
            "keep"
        } else {
            "pack"
        };
        if !opts.lock {
            writeln!(ctx.out, "{label}\t{}", pack.checksum).map_err(crate::output_error)?;
        }
    }
    if selected.is_empty() {
        return Ok(ExitStatus::Failure);
    }
    for (name, id) in selected {
        for part in [id.hex().as_bytes(), b" ", name, b"\n"] {
            ctx.out.write_all(part).map_err(crate::output_error)?;
        }
    }
    Ok(if failed { ExitStatus::Failure } else { ExitStatus::Success })
}
