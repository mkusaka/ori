mod sort;

use crate::transfer::source::Peer;
use crate::{
    Context, ExitStatus, output_error,
    transfer::{self, config::optional_remote, transport_error},
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_repo::{Config, Pattern};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    ops::Range,
    os::unix::ffi::OsStrExt,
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

pub(crate) fn version_suffixes(config: &Config) -> Vec<&[u8]> {
    let read = |key: &'static str| {
        config.all(key).collect::<Option<Vec<_>>>().unwrap_or_else(|| {
            eprintln!("error: missing value for '{key}'");
            Vec::new()
        })
    };
    let suffixes = read("versionsort.suffix");
    let legacy = read("versionsort.prereleasesuffix");
    if suffixes.is_empty() {
        return legacy;
    }
    if !legacy.is_empty() {
        eprintln!("warning: ignoring versionsort.prereleasesuffix because versionsort.suffix is set");
    }
    suffixes
}

pub(crate) fn version_with_suffixes(a: &[u8], b: &[u8], suffixes: &[&[u8]]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let common = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    if !suffixes.is_empty() {
        // versioncmp.c: earliest suffix crossing the difference wins, longest on ties.
        let rank = |name: &[u8]| {
            let mut best = (usize::MAX, std::cmp::Reverse(0), usize::MAX);
            for (index, suffix) in suffixes.iter().enumerate() {
                let mut starts = common.saturating_sub(suffix.len())..=common.min(best.0);
                if let Some(at) = starts.find(|&at| name[at..].starts_with(suffix)) {
                    best = best.min((at, std::cmp::Reverse(suffix.len()), index));
                }
            }
            best.2
        };
        let order = rank(a).cmp(&rank(b));
        if order != Ordering::Equal {
            return order;
        }
    }
    // Integer runs compare by length before digits. Runs starting in zero
    // are fractional, with additional leading zeros first.
    let (prefix, left) = a.split_at(common);
    let (_, right) = b.split_at(common);
    let run = prefix.iter().rev().take_while(|c| c.is_ascii_digit()).count();
    let digits = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
    let leading = |s: &[u8]| s.first().is_some_and(u8::is_ascii_digit);
    if run == 0 {
        if leading(left) && leading(right) && !left.starts_with(b"0") && !right.starts_with(b"0") {
            return digits(left).cmp(&digits(right)).then_with(|| left.cmp(right));
        }
    } else {
        let start = prefix.len() - run;
        if prefix.get(start) != Some(&b'0') {
            return digits(left).cmp(&digits(right)).then_with(|| left.cmp(right));
        }
        if prefix[start..].iter().all(|&c| c == b'0') {
            match (leading(left), leading(right)) {
                (true, false) => return Ordering::Less,
                (false, true) => return Ordering::Greater,
                _ => (),
            }
        }
    }
    left.cmp(right)
}

#[derive(Clone)]
struct Row<H: HashKind> {
    name: Range<usize>,
    target: Option<Range<usize>>,
    id: Id<H>,
    width: usize,
}

fn list<H: HashKind>(
    peer: Peer,
    opts: &Options,
    mut location: Location<'_, '_>,
    keys: Result<Vec<sort::Key>>,
) -> io::Result<bool> {
    let mut arena = Vec::new();
    let mut rows = Vec::new();
    let session = peer.list::<H>(|item| {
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
            rows.push(Row { name: name_start..arena.len(), target, id, width: 0 });
        }
        if let Some(id) = item.peeled {
            arena.extend_from_slice(b"^{}");
            if opts.matches(&arena[start..]) {
                rows.push(Row { name: name_start..arena.len(), target: None, id, width: 0 });
            }
        }
        Ok(())
    })?;
    session.finish()?;
    if opts.format {
        writeln!(location.out(), "object-format: {}", H::FORMAT.name())?;
    }
    let mut keys = keys.map_err(io::Error::other)?;
    let (config, ctx) = match &location {
        Location::Repository(ctx) => (&ctx.repo.config, Some(&**ctx)),
        Location::Standalone(ctx) => (&ctx.config, None),
    };
    sort::apply(config, ctx, &mut keys, &mut rows, &arena).map_err(io::Error::other)?;
    let out = location.out();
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
    execute(Location::Repository(ctx), args)
}

pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(Location::Standalone(ctx), args)
}

enum Location<'a, 'b> {
    Repository(&'a mut Context<'b>),
    Standalone(&'a mut crate::Standalone<'b>),
}

impl Location<'_, '_> {
    fn out(&mut self) -> &mut dyn Write {
        match self {
            Self::Repository(ctx) => ctx.out,
            Self::Standalone(ctx) => ctx.out,
        }
    }
}

fn execute(mut location: Location<'_, '_>, args: &[OsString]) -> Result<ExitStatus> {
    let (config, layout, cwd, out) = match &mut location {
        Location::Repository(ctx) => {
            let layout = &ctx.repo.layout;
            (&ctx.repo.config, Some(layout), transfer::setup_dir(layout, &ctx.cwd), &mut *ctx.out)
        }
        Location::Standalone(ctx) => (&ctx.config, None, ctx.cwd.as_path(), &mut *ctx.out),
    };
    let mut args = args.iter().map(|s| s.as_bytes()).peekable();
    let mut opts = Options::default();
    let mut sorts = Vec::new();
    let mut server = Vec::new();
    let mut upload = None;
    while let Some(arg) = args.next_if(|a| a.starts_with(b"-") && *a != b"-") {
        match arg {
            b"--" => break,
            b"--upload-pack" | b"--exec" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                upload = Some(OsStr::from_bytes(value));
            }
            _ if let Some(value) = arg.strip_prefix(b"--upload-pack=").or_else(|| arg.strip_prefix(b"--exec=")) => {
                upload = Some(OsStr::from_bytes(value));
            }
            b"-o" | b"--server-option" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                server.push(value.to_vec());
            }
            _ if let Some(value) = arg.strip_prefix(b"--server-option=").or_else(|| arg.strip_prefix(b"-o")) => {
                server.push(value.to_vec());
            }
            b"--no-upload-pack" | b"--no-exec" => upload = None,
            b"--no-server-option" => server.clear(),
            b"--heads" | b"--branches" => opts.branches = true,
            b"--no-heads" | b"--no-branches" => opts.branches = false,
            b"--tags" | b"--no-tags" => opts.tags = arg == b"--tags",
            b"--refs" | b"--no-refs" => opts.refs = arg == b"--refs",
            b"--symref" | b"--no-symref" => opts.symref = arg == b"--symref",
            b"--show-object-format" | b"--no-show-object-format" => opts.format = arg == b"--show-object-format",
            b"--get-url" | b"--no-get-url" => opts.get_url = arg == b"--get-url",
            b"--quiet" | b"--no-quiet" => opts.quiet = arg == b"--quiet",
            b"--exit-code" | b"--no-exit-code" => opts.exit_code = arg == b"--exit-code",
            b"--no-sort" => sorts.clear(),
            _ if arg == b"--sort" || arg.starts_with(b"--sort=") => {
                let Some(sort) = arg.strip_prefix(b"--sort=").or_else(|| args.next()) else {
                    return Ok(ExitStatus::Usage);
                };
                sorts.push(sort);
            }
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
    let remote = optional_remote(config, layout, requested)?.ok_or_else(|| match requested {
        Some(name) => Error::invalid(format!("bad repository '{}'", String::from_utf8_lossy(name))),
        None => Error::invalid("No remote configured to list refs from."),
    })?;
    if opts.get_url {
        out.write_all(&remote.url).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    // Git validates the final sort list after --get-url and the format header.
    // Reject unimplemented keys before starting any transport or helper.
    let keys = sorts.into_iter().map(|key| sort::Key::parse(key, layout.is_some())).collect::<Result<Vec<_>>>();
    let keys = match keys {
        Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(_)) => return Err(e),
        other => other,
    };
    opts.patterns = args.map(|arg| Pattern::new(&[b"*/", arg].concat(), false, false)).collect();
    let server = transfer::server::Options::select(config, remote.name, &server)?;
    let configured = remote.field(config, b".uploadpack")?;
    let upload = upload.or_else(|| configured.last().copied().map(OsStr::from_bytes));
    let peer = transfer::contact(config, cwd, (remote.name, &remote.url), upload, None, None, transfer::Request::List)?
        .ok_or_else(|| Error::invalid(transfer::INITIAL_CONTACT))?;
    let mut peer = server.apply(peer)?;
    if let Peer::Wire(wire) = &mut peer {
        if opts.tags {
            wire.ref_prefix(b"refs/tags/").map_err(transport_error)?;
        }
        if opts.branches {
            wire.ref_prefix(b"refs/heads/").map_err(transport_error)?;
        }
    }
    if requested.is_none() && !opts.quiet {
        let _ = writeln!(io::stderr().lock(), "From {}", String::from_utf8_lossy(&remote.url));
    }
    let found = match peer.format() {
        Format::Sha1 => list::<Sha1>(peer, &opts, location, keys),
        Format::Sha256 => list::<Sha256>(peer, &opts, location, keys),
    }
    .map_err(transport_error)?;
    Ok(if opts.exit_code && !found { ExitStatus::NoMatch } else { ExitStatus::Success })
}
