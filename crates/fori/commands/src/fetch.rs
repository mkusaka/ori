use crate::{
    Context, ExitStatus, effects,
    transfer::{self, config, receive, transport_error},
};
use fori_core::{Error, FileMode, Format, HashKind, Id, Result, Sha1, Sha256, TempFile};
use fori_net::block_on;
use fori_refs::{Change, Edit, Expected, Follow, RefName, Target};
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

#[derive(Default)]
struct Options {
    atomic: bool,
    dry_run: bool,
    no_tags: bool,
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
            b"--no-tags" | b"-n" => opts.no_tags = true,
            b"--porcelain" => opts.porcelain = true,
            b"--no-write-fetch-head" => opts.no_head = true,
            b"--no-auto-maintenance" | b"--no-auto-gc" => (),
            b"--quiet" | b"-q" => opts.quiet = true,
            b"--verbose" | b"-v" => opts.verbose = true,
            _ => return Err(Error::unsupported("fetch option")),
        }
    }
    let (Some(remote), Some(spec), None) = (rest.next(), rest.next(), rest.next()) else {
        return Err(Error::unsupported("fetch requires a repository and one branch refspec"));
    };
    let layout = &ctx.repo.layout;
    if layout.partial_clone.is_some()
        || layout.common_dir.join("shallow").try_exists().map_err(|e| Error::io("stat", "shallow", e))?
    {
        return Err(Error::unsupported("shallow or partial fetch"));
    }
    if config::names(&ctx.repo.config).contains(remote) || ctx.repo.config.boolean("fetch.prune", false)? {
        return Err(Error::unsupported("configured fetch mapping or pruning"));
    }
    let url = config::fetch_url(&ctx.repo.config, Some(layout), Some(remote))?;
    let branch = Branch::parse(spec)?;
    match layout.format {
        Format::Sha1 => fetch::<Sha1>(ctx, args, &opts, &url, branch),
        Format::Sha256 => fetch::<Sha256>(ctx, args, &opts, &url, branch),
    }
}

struct Branch {
    source: Vec<u8>,
    destination: Option<Vec<u8>>,
}

impl Branch {
    fn parse(spec: &[u8]) -> Result<Self> {
        let spec = spec.strip_prefix(b"+").unwrap_or(spec);
        let mut parts = spec.splitn(2, |&c| c == b':');
        let src = parts.next().unwrap_or_default();
        if src.is_empty()
            || src == b"HEAD"
            || src.starts_with(b"^")
            || src.contains(&b'*')
            || src.starts_with(b"refs/") && !src.starts_with(b"refs/heads/")
        {
            return Err(Error::unsupported("fetch source other than a branch"));
        }
        let source = qualify(src)?;
        let destination = parts.next().filter(|name| !name.is_empty()).map(qualify).transpose()?;
        Ok(Self { source, destination })
    }
}

fn qualify(name: &[u8]) -> Result<Vec<u8>> {
    let full = if name.starts_with(b"refs/") { name.to_vec() } else { [b"refs/heads/", name].concat() };
    if !full.starts_with(b"refs/heads/") && !full.starts_with(b"refs/remotes/") {
        return Err(Error::unsupported("fetch destination namespace"));
    }
    RefName::qualified(&full)?;
    Ok(full)
}

fn fetch<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    opts: &Options,
    url: &[u8],
    branch: Branch,
) -> Result<ExitStatus> {
    let layout = &ctx.repo.layout;
    let refs = effects::refs::store::<H>(ctx)?;
    let dest = branch.destination.as_deref().map(RefName::qualified).transpose()?;
    let old = if let Some(name) = dest {
        if name.as_bytes().starts_with(b"refs/heads/") && layout.worktree.is_some() {
            if refs.resolve(RefName::new(b"HEAD")?)?.name == name.as_bytes() {
                return Err(Error::invalid("refusing to fetch into checked out branch"));
            }
            if layout.common_dir.join("worktrees").try_exists().map_err(|e| Error::io("stat", "worktrees", e))? {
                return Err(Error::unsupported("fetch into local branch with linked worktrees"));
            }
        }
        match refs.read(name)? {
            Some(Target::Direct(id, _)) => Some(id),
            Some(Target::Symbolic(_)) => return Err(Error::unsupported("symbolic fetch destination")),
            None => None,
        }
    } else {
        None
    };
    let store = ctx.objects::<H>()?;
    let options = receive::options(ctx)?;
    let peer = transfer::open(&ctx.repo.config, &ctx.cwd, url)?;
    let mut tip = None;
    let mut tags = false;
    let session = block_on(peer.list::<H>(|item| {
        if item.name == branch.source {
            if tip.is_some() {
                return Err(io::Error::other("duplicate advertised branch"));
            }
            tip = item.id;
        }
        tags |= item.name.starts_with(b"refs/tags/");
        Ok(())
    }))
    .map_err(transport_error)?;
    let tip = tip.ok_or_else(|| Error::invalid("couldn't find remote ref"))?;
    if tags && !opts.no_tags {
        return Err(Error::unsupported("automatic tag following"));
    }
    if !session.shallow.is_empty() {
        return Err(Error::unsupported("shallow source"));
    }
    if old.is_some_and(|id| id != tip) {
        return Err(Error::unsupported("moving existing fetch destination"));
    }
    let write_head = !opts.dry_run && !opts.no_head;
    if write_head {
        fetch_head(ctx, b"")?;
    }
    let _installed = if old == Some(tip) {
        block_on(session.finish()).map_err(transport_error)?;
        None
    } else {
        Some(receive::branch(session, &store, tip, &options)?)
    };
    let short = branch.source.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("not a branch"))?;
    let description = description(tip, short, url);
    if write_head && !opts.atomic {
        fetch_head(ctx, &description)?;
    }
    if let Some(name) = dest
        && old.is_none()
        && !opts.dry_run
    {
        let message = reflog(args);
        let edit = Edit {
            name,
            change: Change::Set(tip),
            expected: Expected::Missing,
            follow: Follow::NoDeref,
            message: &message,
        };
        effects::refs::publish(ctx, &*refs, &[edit], false)?;
    }
    if write_head && opts.atomic {
        fetch_head(ctx, &description)?;
    }
    if old.is_none() || opts.verbose {
        let dst = branch.destination.as_deref().unwrap_or(b"FETCH_HEAD");
        if opts.porcelain {
            let flag = if old.is_some() { b"= " } else { b"* " };
            ctx.line(
                &[
                    flag.as_slice(),
                    old.unwrap_or_else(Id::null).hex().as_bytes(),
                    b" ",
                    tip.hex().as_bytes(),
                    b" ",
                    dst,
                ]
                .concat(),
            )?;
        } else if !opts.quiet {
            let _ = writeln!(
                io::stderr().lock(),
                "From {}\n * {} -> {}",
                String::from_utf8_lossy(url),
                String::from_utf8_lossy(short),
                String::from_utf8_lossy(dst)
            );
        }
    }
    Ok(ExitStatus::Success)
}

fn description<H: HashKind>(id: Id<H>, branch: &[u8], url: &[u8]) -> Vec<u8> {
    let mut url = url;
    while let Some(shorter) = url.strip_suffix(b"/") {
        url = shorter;
    }
    let url = url.strip_suffix(b".git").unwrap_or(url);
    let mut line = [id.hex().as_bytes(), b"\t\tbranch '", branch, b"' of "].concat();
    for &b in url {
        if b == b'\n' {
            line.extend_from_slice(b"\\n");
        } else {
            line.push(b);
        }
    }
    line.push(b'\n');
    line
}

fn fetch_head(ctx: &Context<'_>, data: &[u8]) -> Result<()> {
    let dir = &ctx.repo.layout.git_dir;
    let path = dir.join("FETCH_HEAD");
    let mut file = TempFile::new(dir, FileMode::Normal)?;
    file.file_mut().write_all(data).map_err(|e| Error::io("write", &path, e))?;
    file.persist(&path)
}

fn reflog(args: &[OsString]) -> Vec<u8> {
    let mut action = if let Some(action) = env::var_os("GIT_REFLOG_ACTION") {
        action.as_bytes().to_vec()
    } else {
        let mut action = b"fetch".to_vec();
        for arg in args {
            action.push(b' ');
            action.extend_from_slice(arg.as_bytes());
        }
        action
    };
    action.extend_from_slice(b": storing head");
    action
}
