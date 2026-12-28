use crate::{
    Context, ExitStatus, effects,
    transfer::{
        self,
        config::{self, Remote},
        map::{Entry, Listing, Plan, Tags},
        receive,
        refspec::Spec,
        updates::{self, Action, Update},
    },
};
use fori_core::{Error, FileMode, Format, HashKind, Id, Result, Sha1, Sha256, TempFile};
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

#[derive(Default)]
struct Options {
    atomic: bool,
    dry_run: bool,
    tags: Tags,
    force: bool,
    prune: Option<bool>,
    porcelain: bool,
    quiet: bool,
    verbose: bool,
    no_head: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut rest = args.iter().map(|s| s.as_bytes()).peekable();
    while let Some(opt) = rest.next_if(|s| s.starts_with(b"-")) {
        match opt {
            b"--" => break,
            b"--atomic" => opts.atomic = true,
            b"--dry-run" => opts.dry_run = true,
            b"--no-tags" | b"-n" => opts.tags = Tags::None,
            b"--tags" | b"-t" => opts.tags = Tags::All,
            b"--force" | b"-f" => opts.force = true,
            b"--prune" | b"-p" => opts.prune = Some(true),
            b"--no-prune" => opts.prune = Some(false),
            b"--porcelain" => opts.porcelain = true,
            b"--no-write-fetch-head" => opts.no_head = true,
            b"--no-auto-maintenance" | b"--no-auto-gc" => (),
            b"--quiet" | b"-q" => opts.quiet = true,
            b"--verbose" | b"-v" => opts.verbose = true,
            _ => return Err(Error::unsupported("fetch option")),
        }
    }
    let layout = &ctx.repo.layout;
    if layout.partial_clone.is_some()
        || layout.common_dir.join("shallow").try_exists().map_err(|e| Error::io("stat", "shallow", e))?
    {
        return Err(Error::unsupported("shallow or partial fetch"));
    }
    let config = &ctx.repo.config;
    let remote = config::fetch_remote(config, Some(layout), rest.next())?;
    if opts.prune.is_none() {
        let default = config.boolean("fetch.prune", false)?;
        opts.prune = Some(if let Ok(name) = std::str::from_utf8(remote.name) {
            config.boolean(&format!("remote.{name}.prune"), default)?
        } else {
            default
        });
    }
    if opts.tags == Tags::Auto
        && let Some(value) = remote.field(config, b".tagopt")?.last()
    {
        opts.tags = match *value {
            b"--tags" => Tags::All,
            b"--no-tags" => Tags::None,
            _ => return Err(Error::unsupported("remote tag policy")),
        };
    }
    let specs = rest.map(Spec::fetch).collect::<Result<Vec<_>>>()?;
    let configured = remote.field(config, b".fetch")?.into_iter().map(Spec::fetch).collect::<Result<Vec<_>>>()?;
    let peer = transfer::open(config, &ctx.cwd, &remote.url)?;
    let request = Request { args, opts, remote, specs, configured };
    let mut output = Vec::new();
    let status = match layout.format {
        Format::Sha1 => fetch::<Sha1>(ctx, request, peer, &mut output),
        Format::Sha256 => fetch::<Sha256>(ctx, request, peer, &mut output),
    }?;
    ctx.out.write_all(&output).map_err(crate::output_error)?;
    Ok(status)
}

struct Request<'a> {
    args: &'a [OsString],
    opts: Options,
    remote: Remote<'a>,
    specs: Vec<Spec<'a>>,
    configured: Vec<Spec<'a>>,
}

fn fetch<H: HashKind>(
    ctx: &Context<'_>,
    request: Request<'_>,
    peer: fori_net::session::Negotiated,
    out: &mut Vec<u8>,
) -> Result<ExitStatus> {
    let Request { args, opts, remote, specs, configured } = request;
    let refs = effects::refs::store::<H>(ctx)?;
    let store = ctx.objects::<H>()?;
    let (list, session) = Listing::<H>::read(peer)?;
    if !session.shallow.is_empty() {
        return Err(Error::unsupported("shallow source"));
    }
    let plan = Plan::select(&list, &remote, &specs, &configured, opts.tags)?;
    let mut rows = updates::prepare(ctx, &*refs, &plan, opts.force)?;
    let stale = if opts.prune == Some(true) {
        list.stale(&*refs, if specs.is_empty() { &configured } else { &specs })?
    } else {
        Vec::new()
    };
    let mut deletions = Vec::with_capacity(stale.len());
    for (name, id) in &stale {
        let name = RefName::qualified(name)?;
        deletions.push(Edit {
            name,
            change: Change::Delete,
            // Pruning names is unconditional; the observed ID is for display only.
            expected: Expected::Any,
            follow: Follow::NoDeref,
            message: b"fetch: prune",
        });
        if !opts.quiet {
            if opts.porcelain {
                porcelain(out, b'-', *id, Id::null(), name.as_bytes());
            } else {
                let _ = writeln!(io::stderr().lock(), " - [deleted] {}", String::from_utf8_lossy(name.as_bytes()));
            }
        }
    }
    let write_head = !opts.dry_run && !opts.no_head;
    // Ordinary pruning has its own transaction, before pack negotiation.
    if !opts.atomic && !opts.dry_run && !deletions.is_empty() {
        if write_head {
            fetch_head::<H>(ctx, &[], &remote.url)?;
        }
        effects::refs::publish(ctx, &*refs, &deletions, false)?;
        deletions.clear();
    }
    let _installed = receive::fetch(ctx, session, &*refs, &store, rows.iter().map(|row| row.new))?;
    let rejected = updates::decide(ctx, &store, &mut rows)?;
    if write_head {
        fetch_head(ctx, if opts.atomic { &[] } else { &rows }, &remote.url)?;
    }
    if !(rejected && opts.atomic) {
        updates::publish(ctx, &*refs, args, &rows, &deletions, opts.dry_run)?;
        if write_head && opts.atomic {
            fetch_head(ctx, &rows, &remote.url)?;
        }
    }
    if !rejected
        && !opts.dry_run
        && !configured.is_empty()
        && let Some(head) = list.head.as_deref()
    {
        updates::remote_head(ctx, &*refs, remote.name, head)?;
    }
    report(out, &opts, &rows, &remote.url);
    Ok(if rejected { ExitStatus::Failure } else { ExitStatus::Success })
}

fn porcelain<H: HashKind>(out: &mut Vec<u8>, flag: u8, old: Id<H>, new: Id<H>, dst: &[u8]) {
    for part in [&[flag, b' '][..], old.hex().as_bytes(), b" ", new.hex().as_bytes(), b" ", dst, b"\n"] {
        out.extend_from_slice(part);
    }
}

fn report<H: HashKind>(out: &mut Vec<u8>, opts: &Options, rows: &[Update<'_, H>], url: &[u8]) {
    let mut displayed = false;
    for row in rows {
        if row.action == Action::Same && !opts.verbose || row.dest.is_none() && opts.no_head && !opts.dry_run {
            continue;
        }
        let dst = row.dest.map_or(b"FETCH_HEAD".as_slice(), |name| name.as_bytes());
        let flag = row.action.flag();
        if opts.porcelain {
            porcelain(out, flag, row.old.unwrap_or_else(Id::null), row.new, dst);
        } else if !opts.quiet {
            let mut err = io::stderr().lock();
            if !displayed {
                let _ = writeln!(err, "From {}", String::from_utf8_lossy(url));
                displayed = true;
            }
            let _ = writeln!(
                err,
                " {} {} -> {}",
                char::from(flag),
                String::from_utf8_lossy(row.source),
                String::from_utf8_lossy(dst)
            );
        }
    }
}

fn fetch_head<H: HashKind>(ctx: &Context<'_>, rows: &[Update<'_, H>], mut url: &[u8]) -> Result<()> {
    let dir = &ctx.repo.layout.git_dir;
    let path = dir.join("FETCH_HEAD");
    let mut file = TempFile::new(dir, FileMode::Normal)?;
    while let Some(shorter) = url.strip_suffix(b"/") {
        url = shorter;
    }
    let url = url.strip_suffix(b".git").unwrap_or(url);
    let mut data = Vec::new();
    for row in rows.iter().filter(|r| r.entry != Entry::Tracking) {
        data.extend_from_slice(row.new.hex().as_bytes());
        data.extend_from_slice(if row.entry == Entry::Merge { b"\t\t" } else { b"\tnot-for-merge\t" });
        if row.source != b"HEAD" {
            let (prefix, name) = if let Some(branch) = row.source.strip_prefix(b"refs/heads/") {
                (b"branch ".as_slice(), branch)
            } else if let Some(tag) = row.source.strip_prefix(b"refs/tags/") {
                (b"tag ".as_slice(), tag)
            } else {
                (b"".as_slice(), row.source)
            };
            data.extend_from_slice(prefix);
            data.push(b'\'');
            data.extend_from_slice(name);
            data.extend_from_slice(b"' of ");
        }
        for &b in url {
            if b == b'\n' {
                data.extend_from_slice(b"\\n");
            } else {
                data.push(b);
            }
        }
        data.push(b'\n');
    }
    file.file_mut().write_all(&data).map_err(|e| Error::io("write", &path, e))?;
    file.persist(&path)
}
