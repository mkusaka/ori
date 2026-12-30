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

// Keep parse-options order, including hidden spellings: ambiguity reports the
// last two candidates, and --ex must never select a program over --exit-code.
const NAMES: &[&[u8]] = &[
    b"quiet",
    b"upload-pack",
    b"exec",
    b"tags",
    b"branches",
    b"heads",
    b"refs",
    b"get-url",
    b"sort",
    b"exit-code",
    b"symref",
    b"show-object-format",
    b"server-option",
];

fn takes_value(name: &[u8]) -> bool {
    matches!(name, b"upload-pack" | b"exec" | b"sort" | b"server-option")
}

fn complete(out: &mut dyn Write, all: bool) -> Result<ExitStatus> {
    let mut words = Vec::new();
    let mut negative = Vec::new();
    for &name in NAMES {
        if !all && matches!(name, b"exec" | b"heads" | b"exit-code") {
            continue;
        }
        let suffix = if takes_value(name) { "=" } else { "" };
        let name = String::from_utf8_lossy(name);
        words.push(format!("--{name}{suffix}"));
        negative.push(format!("--no-{name}"));
        // Git's completion protocol puts the separator after the first negation.
        if negative.len() == 1 {
            negative.push("--".into());
        }
    }
    writeln!(out, "{} {}", words.join(" "), negative.join(" ")).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

fn long_option(arg: &[u8]) -> Result<Option<(&'static [u8], bool)>> {
    let name = arg.split(|&b| b == b'=').next().unwrap_or_default();
    let negative = name.starts_with(b"no-") || matches!(arg, b"n" | b"no");
    let prefix = if negative { name.strip_prefix(b"no-").unwrap_or_default() } else { name };
    let mut candidates = NAMES.iter().copied().rev().filter(|n| n.starts_with(prefix));
    let Some(found) = candidates.next() else {
        eprintln!("error: unknown option `{}'", String::from_utf8_lossy(name));
        return Ok(None);
    };
    if found != prefix {
        if let Some(flag) = std::env::var_os("GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS")
            && fori_repo::config_boolean(Some(flag.as_bytes()))?
        {
            return Err(Error::invalid(format!(
                "disallowed abbreviated or ambiguous option '{}'",
                String::from_utf8_lossy(name)
            )));
        }
        if let Some(other) = candidates.next() {
            let other = if arg == b"no-" { found } else { other };
            let neg = if negative { "no-" } else { "" };
            eprintln!(
                "error: ambiguous option: {} (could be --{neg}{} or --{neg}{})",
                String::from_utf8_lossy(name),
                String::from_utf8_lossy(other),
                String::from_utf8_lossy(found)
            );
            return Ok(None);
        }
    }
    Ok(Some((found, !negative)))
}

fn execute(mut location: Location<'_, '_>, args: &[OsString]) -> Result<ExitStatus> {
    let (config, layout, cwd, out) = match &mut location {
        Location::Repository(ctx) => {
            let layout = &ctx.repo.layout;
            (&ctx.repo.config, Some(layout), transfer::setup_dir(layout, &ctx.cwd), &mut *ctx.out)
        }
        Location::Standalone(ctx) => (&ctx.config, None, ctx.cwd.as_path(), &mut *ctx.out),
    };
    if let [arg] = args
        && matches!(arg.as_bytes(), b"--git-completion-helper" | b"--git-completion-helper-all")
    {
        return complete(out, arg == "--git-completion-helper-all");
    }
    let mut args = args.iter().map(|s| s.as_bytes()).peekable();
    let mut opts = Options::default();
    let mut sorts = Vec::new();
    let mut server = Vec::new();
    let mut upload = None;
    while let Some(arg) = args.next_if(|a| a.starts_with(b"-") && *a != b"-") {
        if matches!(arg, b"--" | b"--end-of-options") {
            break;
        }
        let Some(long) = arg.strip_prefix(b"--") else {
            let short = &arg[1..];
            if short.len() >= 3 && (short.starts_with(b"no-") || NAMES.iter().any(|n| n.starts_with(short))) {
                let name = short.split(|&b| b == b'=').next().unwrap_or_default();
                eprintln!("error: did you mean `--{}` (with two dashes)?", String::from_utf8_lossy(name));
                return Ok(ExitStatus::Usage);
            }
            let mut flags = short.iter();
            while let Some(&flag) = flags.next() {
                match flag {
                    b'h' | b'b' => opts.branches = true,
                    b't' => opts.tags = true,
                    b'q' => opts.quiet = true,
                    b'o' => {
                        let value = match flags.as_slice() {
                            [] => args.next(),
                            rest => Some(rest),
                        };
                        let Some(value) = value else {
                            eprintln!("error: switch `o' requires a value");
                            return Ok(ExitStatus::Usage);
                        };
                        server.push(value.to_vec());
                        break;
                    }
                    _ => {
                        eprintln!("error: unknown switch `{}'", char::from(flag));
                        return crate::help::usage_error(b"ls-remote");
                    }
                }
            }
            continue;
        };
        let Some((name, enabled)) = long_option(long)? else { return crate::help::usage_error(b"ls-remote") };
        let attached = long.splitn(2, |&b| b == b'=').nth(1);
        if enabled && takes_value(name) {
            let Some(value) = attached.or_else(|| args.next()) else {
                eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(name));
                return Ok(ExitStatus::Usage);
            };
            match name {
                b"sort" => sorts.push(value),
                b"server-option" => server.push(value.to_vec()),
                _ => upload = Some(OsStr::from_bytes(value)),
            }
            continue;
        }
        if attached.is_some() {
            let neg = if enabled { "" } else { "no-" };
            eprintln!("error: option `{neg}{}' takes no value", String::from_utf8_lossy(name));
            return Ok(ExitStatus::Usage);
        }
        match name {
            b"upload-pack" | b"exec" => upload = None,
            b"server-option" => server.clear(),
            b"sort" => sorts.clear(),
            b"heads" | b"branches" => opts.branches = enabled,
            b"tags" => opts.tags = enabled,
            b"refs" => opts.refs = enabled,
            b"symref" => opts.symref = enabled,
            b"show-object-format" => opts.format = enabled,
            b"get-url" => opts.get_url = enabled,
            b"quiet" => opts.quiet = enabled,
            b"exit-code" => opts.exit_code = enabled,
            _ => return Ok(ExitStatus::Usage),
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
    let upload = match upload {
        Some(program) => Some(program),
        None => remote.service(config, b".uploadpack")?,
    };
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
