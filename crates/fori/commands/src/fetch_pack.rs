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
    collections::{BTreeMap, HashSet},
    ffi::{OsStr, OsString},
    io::{self, Read},
    os::unix::ffi::OsStrExt,
};

#[derive(Default)]
struct Options {
    all: bool,
    include_tag: bool,
    verbose: bool,
    quiet: bool,
    no_progress: bool,
    filter: Option<(fori_net::protocol::BlobFilter, receive::Omissions)>,
    keep: bool,
    thin: bool,
    lock: bool,
    report_lock: bool,
    connected: bool,
    from_promisor: bool,
    cloning: bool,
    depth: Option<Depth>,
    refetch: bool,
    update_shallow: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut stdin = false;
    let mut diagnostic = false;
    let mut upload = None;
    let mut depth = None;
    let mut relative = false;
    let mut since = None;
    let mut exclusions = Vec::new();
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
                let next = receive::blob_filter(value)?;
                let filter = match opts.filter {
                    Some(_) if value.starts_with(b"combine:") => {
                        return Err(Error::unsupported("nested fetch-pack filter"));
                    }
                    Some((previous, _)) => previous.combine(next)?,
                    None => next,
                };
                opts.filter = Some((filter, receive::Omissions::parse(filter)?));
            }
            b"--diag-url" => diagnostic = true,
            b"--stdin" => stdin = true,
            b"--cloning" => opts.cloning = true,
            b"--from-promisor" => opts.from_promisor = true,
            b"--keep" | b"-k" => {
                opts.lock = opts.keep;
                opts.keep = true;
            }
            b"--lock-pack" => {
                opts.report_lock = true;
                opts.lock = true;
            }
            b"--check-self-contained-and-connected" => opts.connected = true,
            b"--thin" => opts.thin = true,
            b"--no-progress" => opts.no_progress = true,
            b"-q" | b"--quiet" => opts.quiet = true,
            b"--refetch" => opts.refetch = true,
            b"--update-shallow" => opts.update_shallow = true,
            b"--deepen-relative" => relative = true,
            _ if let Some(value) = arg.strip_prefix(b"--depth=") => depth = Some(value),
            _ if let Some(value) = arg.strip_prefix(b"--shallow-since=") => since = Some(value),
            _ if let Some(value) = arg.strip_prefix(b"--shallow-exclude=") => exclusions.push(value),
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
    if let Some(raw) = depth {
        // Unlike fetch, fetch-pack accepts base-zero integers and a zero reset.
        let n = fori_repo::config_integer(raw)
            .ok()
            .filter(|n| (0..=i64::from(i32::MAX)).contains(n) && raw.last().is_some_and(u8::is_ascii_hexdigit))
            .ok_or_else(|| Error::invalid("invalid fetch-pack depth"))?;
        opts.depth = std::num::NonZeroU32::new(n as u32).map(if relative { Depth::Relative } else { Depth::Absolute });
    }
    if since.is_some() || !exclusions.is_empty() {
        if opts.depth.is_some() || relative {
            return Err(Error::invalid("incompatible depth options"));
        }
        opts.depth = Some(shallow::revisions(since, &exclusions)?);
    }
    let mut data = Vec::new();
    if stdin {
        const MAX: u64 = 64 << 20;
        let size =
            io::stdin().lock().take(MAX + 1).read_to_end(&mut data).map_err(|e| Error::io("read", "stdin", e))?;
        if size as u64 > MAX {
            return Err(Error::invalid("fetch-pack input too large"));
        }
    }
    let lines = data.split_inclusive(|&b| b == b'\n').map(|line| line.strip_suffix(b"\n").unwrap_or(line));
    let requested = args.chain(lines);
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
        Format::Sha1 => fetch::<Sha1>(ctx, opts, peer, requested),
        Format::Sha256 => fetch::<Sha256>(ctx, opts, peer, requested),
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

fn fetch<'a, H: HashKind>(
    ctx: &mut Context<'_>,
    opts: Options,
    peer: Peer,
    requested: impl Iterator<Item = &'a [u8]>,
) -> Result<ExitStatus> {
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
    let can_pin = options.plumbing_keep(opts.lock);
    options.connectivity = opts.connected.then(Default::default);
    options.thin(opts.thin);
    options.refetch = opts.refetch;
    if let Some((filter, omissions)) = opts.filter {
        if !session.supports_filter() {
            eprintln!("warning: filtering not recognized by server, ignoring");
        } else {
            options.filter = filter;
            options.filtered_plumbing = Some(omissions);
        }
    }
    if opts.cloning {
        options.clone_source(false);
    } else if opts.update_shallow {
        options.update_shallow();
    }
    // An optional leading OID describes the request, not a pin on the advertised name.
    let mut sought = BTreeMap::new();
    for record in requested {
        let record = record.split(|&b| b == 0).next().unwrap_or_default();
        let (name, hint) = match record.split_at_checked(H::LEN * 2) {
            Some((hex, [b' ', name @ ..])) if hex.iter().all(u8::is_ascii_hexdigit) => (name, Some(hex)),
            _ => (record, None),
        };
        sought.entry(name).or_insert(hint);
    }
    if opts.from_promisor {
        // A lock receipt describes the sorted requests, not the resolved advertisement.
        let mut marker = Vec::new();
        if opts.report_lock && can_pin {
            for (&name, &hint) in &sought {
                if name.contains(&b'\n') {
                    return Err(Error::invalid("newline in promisor request"));
                }
                let id = Id::<H>::from_hex(hint.unwrap_or(name)).unwrap_or_else(Id::null);
                marker.extend_from_slice(id.hex().as_bytes());
                marker.push(b' ');
                marker.extend_from_slice(name);
                marker.push(b'\n');
            }
        }
        options.from_promisor = true;
        options.promisor(marker);
    }
    let mut selected = Vec::new();
    for (name, id) in listing.advertised() {
        let implicit = opts.all && (opts.depth.is_none() || !name.starts_with(b"refs/tags/"));
        if sought.remove(name).is_some() || implicit {
            selected.push((name, id));
        }
    }
    let mut failed = false;
    let strict = matches!(&session, transfer::source::Download::Wire(peer) if !peer.allows_unadvertised());
    let mut tips = None;
    for (name, hint) in sought {
        if let Some(id) = Id::<H>::from_hex(name)
            && hint.is_none_or(|hex| hex.eq_ignore_ascii_case(name))
        {
            if strict
                && !tips
                    .get_or_insert_with(|| listing.advertised().map(|(_, id)| id).collect::<HashSet<_>>())
                    .contains(&id)
            {
                eprintln!("error: {}", receive::unadvertised(id));
                failed = true;
                continue;
            }
            selected.push((name, id));
        } else {
            eprintln!("error: no such remote ref {}", transfer::refspec::diagnostic_name(name));
            failed = true;
        }
    }
    if opts.verbose && !opts.refetch {
        for (name, id) in &selected {
            receive::report_want(&store, name, id)?;
        }
    }
    let pack = receive::fetch_pack(&options, session, opts.depth, &*refs, &store, &selected)?;
    let report_pack = !opts.report_lock && !options.strict();
    let connected = options.connectivity.is_some_and(|result| result.get());
    // Plumbing transfers ownership of the keep to the caller, whereas
    // fetch releases it before publishing its own references.
    if let Some(pack) = pack {
        let label = if let Some(guard) = pack.guard {
            guard.persist();
            if opts.report_lock {
                let dir = &ctx.repo.layout.objects_dir;
                let cwd = transfer::setup_dir(&ctx.repo.layout, &ctx.cwd);
                let root = dir.strip_prefix(cwd).unwrap_or(dir);
                let path = root.join("pack").join(format!("pack-{}.keep", pack.checksum));
                for bytes in [b"lock ".as_slice(), path.as_os_str().as_bytes(), b"\n"] {
                    ctx.out.write_all(bytes).map_err(crate::output_error)?;
                }
            }
            "keep"
        } else {
            "pack"
        };
        if report_pack {
            writeln!(ctx.out, "{label}\t{}", pack.checksum).map_err(crate::output_error)?;
        }
    }
    if connected {
        ctx.out.write_all(b"connectivity-ok\n").map_err(crate::output_error)?;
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
