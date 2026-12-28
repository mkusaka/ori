use crate::{
    Context, ExitStatus, output_error,
    transfer::{self, config::fetch_url, transport_error},
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_net::session::Negotiated;
use fori_repo::{Config, Layout, Pattern};
use std::{
    ffi::OsString,
    io::{self, Write},
    ops::Range,
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[derive(Default)]
struct Options {
    branches: bool,
    tags: bool,
    refs: bool,
    symref: bool,
    format: bool,
    get_url: bool,
    quiet: bool,
    exit_code: bool,
    descending: bool,
    patterns: Vec<Pattern>,
}

impl Options {
    fn matches(&self, path: &[u8]) -> bool {
        let Some(name) = path.strip_prefix(b"/") else { return false };
        if self.refs && (!name.starts_with(b"refs/") || name.ends_with(b"^{}")) {
            return false;
        }
        if (self.branches || self.tags)
            && !(self.branches && name.starts_with(b"refs/heads/") || self.tags && name.starts_with(b"refs/tags/"))
        {
            return false;
        }
        self.patterns.is_empty() || self.patterns.iter().any(|pattern| pattern.matches(path))
    }
}

struct Row<H: HashKind> {
    name: Range<usize>,
    target: Option<Range<usize>>,
    id: Id<H>,
}

async fn list<H: HashKind>(peer: Negotiated, opts: &Options, out: &mut dyn Write) -> io::Result<bool> {
    let mut arena = Vec::new();
    let mut rows = Vec::new();
    let session = peer
        .list::<H>(|item| {
            let Some(id) = item.id else { return Ok(()) };
            let target = item.symref.map(|target| {
                let start = arena.len();
                arena.extend_from_slice(target);
                start..arena.len()
            });
            let start = arena.len();
            arena.push(b'/');
            let name_start = arena.len();
            arena.extend_from_slice(item.name);
            if opts.matches(&arena[start..]) {
                rows.push(Row { name: name_start..arena.len(), target, id });
            }
            if let Some(id) = item.peeled {
                arena.extend_from_slice(b"^{}");
                if opts.matches(&arena[start..]) {
                    rows.push(Row { name: name_start..arena.len(), target: None, id });
                }
            }
            Ok(())
        })
        .await?;
    session.finish().await?;
    rows.sort_unstable_by(|a, b| {
        let order = arena[a.name.clone()].cmp(&arena[b.name.clone()]);
        if opts.descending { order.reverse() } else { order }
    });
    if opts.format {
        writeln!(out, "object-format: {}", H::FORMAT.name())?;
    }
    for row in &rows {
        let name = &arena[row.name.clone()];
        if opts.symref
            && let Some(target) = &row.target
        {
            out.write_all(b"ref: ")?;
            out.write_all(&arena[target.clone()])?;
            out.write_all(b"\t")?;
            out.write_all(name)?;
            out.write_all(b"\n")?;
        }
        out.write_all(row.id.hex().as_bytes())?;
        out.write_all(b"\t")?;
        out.write_all(name)?;
        out.write_all(b"\n")?;
    }
    Ok(!rows.is_empty())
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.repo.config, Some(&ctx.repo.layout), &ctx.cwd, ctx.out, args)
}

fn execute(
    config: &Config,
    layout: Option<&Layout>,
    cwd: &Path,
    out: &mut dyn Write,
    args: &[OsString],
) -> Result<ExitStatus> {
    let mut args = args.iter().map(|s| s.as_bytes()).peekable();
    let mut opts = Options::default();
    while let Some(arg) = args.next_if(|a| a.starts_with(b"-") && *a != b"-") {
        match arg {
            b"--" => break,
            b"--heads" | b"--branches" => opts.branches = true,
            b"--tags" => opts.tags = true,
            b"--refs" => opts.refs = true,
            b"--symref" => opts.symref = true,
            b"--show-object-format" => opts.format = true,
            b"--get-url" => opts.get_url = true,
            b"--quiet" => opts.quiet = true,
            b"--exit-code" => opts.exit_code = true,
            b"--sort=refname" => opts.descending = false,
            b"--sort=-refname" => opts.descending = true,
            [b'-', flags @ ..] if !flags.starts_with(b"-") => {
                for flag in flags {
                    match flag {
                        b'h' | b'b' => opts.branches = true,
                        b't' => opts.tags = true,
                        b'q' => opts.quiet = true,
                        _ => return Ok(ExitStatus::Usage),
                    }
                }
            }
            _ => return Err(Error::unsupported("ls-remote option")),
        }
    }
    let requested = args.next();
    let url = fetch_url(config, layout, requested)?;
    if opts.get_url {
        out.write_all(&url).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    opts.patterns = args.map(|arg| Pattern::new(&[b"*/", arg].concat(), false, false)).collect();
    let peer = transfer::open(config, cwd, &url)?;
    if requested.is_none() && !opts.quiet {
        let _ = writeln!(io::stderr().lock(), "From {}", String::from_utf8_lossy(&url));
    }
    let found = match peer.format() {
        Format::Sha1 => fori_net::block_on(list::<Sha1>(peer, &opts, out)),
        Format::Sha256 => fori_net::block_on(list::<Sha256>(peer, &opts, out)),
    }
    .map_err(transport_error)?;
    Ok(if opts.exit_code && !found { ExitStatus::NoMatch } else { ExitStatus::Success })
}
