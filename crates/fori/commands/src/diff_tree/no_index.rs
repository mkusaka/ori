//! Compare filesystem operands without loading the index or writing objects.
//! The labels are the arguments, not paths relative to the worktree root.
use super::{
    Command, Context, ExitStatus, Options, Render,
    queue::{Pair, Queue, name},
    render::File,
};
use crate::{Standalone, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_diff::Item;
use fori_repo::{Config, Pathspec};
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

// Unlike revision parsing, parse-options accepts flags between and after paths.
fn parse(
    ctx: Option<&Context<'_>>,
    config: &Config,
    cwd: &Path,
    args: &[OsString],
) -> Result<(Options, Vec<OsString>)> {
    let mut flags = Vec::new();
    let mut paths = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_bytes() {
            b"--" => {
                paths.extend_from_slice(iter.as_slice());
                break;
            }
            b"--no-index" | b"--no-exit-code" => (),
            b"--cached" | b"--staged" | b"--root" | b"--merge-base" => {
                return Err(Error::invalid(format!("invalid option: {}", arg.to_string_lossy())));
            }
            b"-I" | b"-S" | b"-G" | b"-O" | b"-l" => {
                // Only empty short values remain separate after argument binding.
                flags.push(arg.clone());
                flags.extend(iter.next().cloned());
            }
            s if let Some(value) = s.strip_prefix(b"--max-depth=") => {
                // Validate the option, but filesystem recursion has no tree depth limit.
                if fori_repo::config_integer(value).ok().and_then(|n| i32::try_from(n).ok()).is_none() {
                    return Err(Error::invalid(format!("invalid value for '--max-depth': '{}'", value.escape_ascii())));
                }
            }
            s if let Some(value) = s.strip_prefix(b"--abbrev=") => {
                let n = std::str::from_utf8(value)
                    .ok()
                    .and_then(|v| v.trim_ascii_start().parse::<i32>().ok())
                    .ok_or_else(|| Error::invalid("option `abbrev' expects a numerical value"))?;
                flags.push(if n == 0 { "--no-abbrev".into() } else { format!("--abbrev={}", n.max(4)).into() });
            }
            s if ctx.is_none() && s.starts_with(b"--find-object=") => {
                return Err(Error::invalid("--find-object requires a git repository"));
            }
            s if s.starts_with(b"-") && s != b"-" => flags.push(arg.clone()),
            _ => paths.push(arg.clone()),
        }
    }
    flags.push("--".into());
    let (mut opts, _, _) = Options::configured(ctx, config, cwd, &flags, Command::Diff)?;
    if opts.prefixes == Some((b"i/", b"w/")) {
        opts.prefixes = Some((b"1/", b"2/"));
    }
    Ok((opts, paths))
}

fn diagnostic(error: Error) -> Result<ExitStatus> {
    let fori_core::Reason::Invalid(message) = error.reason() else { return Err(error) };
    let Some(arg) = message.strip_prefix("invalid option: ") else { return super::option_error(error) };
    if arg == "--no-rename" {
        eprintln!("error: ambiguous option: no-rename (could be --no-renames or --no-rename-empty)");
    } else if let Some(name) = arg.strip_prefix("--") {
        eprintln!("error: unknown option `{name}'");
    } else if let Some(ch) = arg.chars().nth(1) {
        eprintln!("error: unknown switch `{ch}'");
    }
    Ok(usage())
}

fn usage() -> ExitStatus {
    eprintln!("{}", include_str!("no-index-usage.txt"));
    ExitStatus::Usage
}

pub(super) fn repository(ctx: &mut Context<'_>, args: &[OsString]) -> Result<Option<ExitStatus>> {
    let leading = args.iter().take_while(|a| *a != "--" && *a != "-" && a.as_bytes().starts_with(b"-"));
    if !leading.clone().any(|a| a == "--no-index") {
        let Some(root) = ctx.repo.layout.worktree.as_deref() else { return Ok(None) };
        let paths = &args[leading.count()..];
        let paths = if paths.first().is_some_and(|a| a == "--") { &paths[1..] } else { paths };
        if paths.len() != 2
            || !paths.iter().any(|name| {
                let path = Path::new(name);
                (path.is_absolute() || path.components().any(|c| c == std::path::Component::ParentDir))
                    && ctx.cwd.join(path).canonicalize().is_ok_and(|p| !p.starts_with(root))
            })
        {
            return Ok(None);
        }
    }
    let config = &ctx.repo.config;
    let (opts, paths) = match parse(Some(ctx), config, &ctx.cwd, args) {
        Ok(parsed) => parsed,
        Err(error) => return diagnostic(error).map(Some),
    };
    let result = match ctx.repo.layout.format {
        Format::Sha1 => run::<Sha1>(&ctx.cwd, config, ctx.out, opts, &paths),
        Format::Sha256 => run::<Sha256>(&ctx.cwd, config, ctx.out, opts, &paths),
    }?;
    Ok(Some(result))
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let parsed = super::options::arguments(args, true).and_then(|args| parse(None, &ctx.config, &ctx.cwd, &args));
    let (opts, paths) = match parsed {
        Ok(parsed) => parsed,
        Err(error) => return diagnostic(error),
    };
    if paths.len() < 2 && !args.iter().any(|a| a == "--no-index") {
        eprintln!("warning: Not a git repository. Use --no-index to compare two paths outside a working tree");
    }
    run::<Sha1>(&ctx.cwd, &ctx.config, ctx.out, opts, &paths)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Tree,
    Regular(u32),
    Link,
    Stdin,
    Pipe,
    Missing,
}

fn kind(path: &Path, top: bool) -> Result<Kind> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(err) if !top && matches!(err.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
            return Ok(Kind::Missing);
        }
        Err(err) => return Err(Error::io("access", path, err)),
    };
    if metadata.is_dir() {
        return Ok(Kind::Tree);
    }
    if metadata.is_file() {
        return Ok(Kind::Regular(if metadata.permissions().mode() & 0o100 != 0 { 0o100755 } else { 0o100644 }));
    }
    if top
        && (metadata.file_type().is_fifo()
            || metadata.is_symlink() && fs::metadata(path).is_ok_and(|m| m.file_type().is_fifo()))
    {
        return Ok(Kind::Pipe);
    }
    if metadata.is_symlink() {
        return Ok(Kind::Link);
    }
    Err(Error::unsupported("special no-index file"))
}

struct Side {
    label: PathBuf,
    path: PathBuf,
    kind: Kind,
}
impl Side {
    fn new(cwd: &Path, name: &OsStr) -> Result<Self> {
        let path = cwd.join(name);
        let kind = match name.as_bytes() {
            b"-" => Kind::Stdin,
            b"/dev/null" => Kind::Missing,
            _ => kind(&path, true)?,
        };
        Ok(Self { label: name.into(), path, kind })
    }
    fn child(&self, name: &OsStr) -> Result<Self> {
        let path = self.path.join(name);
        let kind = if self.kind == Kind::Tree { kind(&path, false)? } else { Kind::Missing };
        Ok(Self { path, label: self.label.join(name), kind })
    }
    fn read<H: HashKind>(&self, data: &mut Vec<u8>) -> Result<Item<H>> {
        data.clear();
        let fail = |e| Error::io("read", &self.path, e);
        let mode = match self.kind {
            Kind::Tree | Kind::Missing => return Ok(Item { mode: 0, id: Id::null() }),
            Kind::Link => {
                data.extend_from_slice(fs::read_link(&self.path).map_err(fail)?.as_os_str().as_bytes());
                0o120000
            }
            Kind::Stdin => {
                std::io::stdin().lock().read_to_end(data).map_err(fail)?;
                return Ok(Item { mode: 0o100644, id: Id::null() });
            }
            Kind::Pipe => {
                fs::File::open(&self.path).map_err(fail)?.read_to_end(data).map_err(fail)?;
                return Ok(Item { mode: 0o100644, id: Id::null() });
            }
            Kind::Regular(mode) => {
                let fd = rustix::fs::open(
                    &self.path,
                    rustix::fs::OFlags::RDONLY
                        | rustix::fs::OFlags::NOFOLLOW
                        | rustix::fs::OFlags::CLOEXEC
                        | rustix::fs::OFlags::NONBLOCK,
                    rustix::fs::Mode::empty(),
                )
                .map_err(|e| fail(e.into()))?;
                let mut file = fs::File::from(fd);
                if !file.metadata().map_err(fail)?.is_file() {
                    return Err(Error::invalid("no-index input changed type"));
                }
                file.read_to_end(data).map_err(fail)?;
                mode
            }
        };
        Ok(Item { mode, id: hash_object(ObjectKind::Blob, data)? })
    }
}

struct Comparison<H: HashKind> {
    queue: Queue<H>,
    budget: crate::bounded::Budget,
    summary: Vec<u8>,
    opts: Options,
    spec: Pathspec,
    high: bool,
    width: usize,
    render: Render,
    changed: bool,
    old: Vec<u8>,
    new: Vec<u8>,
}
impl<H: HashKind> Comparison<H> {
    fn compare(&mut self, left: &Side, right: &Side, relative: &mut PathBuf, depth: usize) -> Result<()> {
        let tree = left.kind == Kind::Tree || right.kind == Kind::Tree;
        let leaf = |kind| !matches!(kind, Kind::Tree | Kind::Missing);
        if (leaf(left.kind) || leaf(right.kind)) && self.spec.matches(relative.as_os_str().as_bytes(), None)? {
            let (a, b) = if self.opts.reverse { (right, left) } else { (left, right) };
            let old = a.read::<H>(&mut self.old)?;
            let new = b.read::<H>(&mut self.new)?;
            if old.mode != new.mode || self.old != self.new {
                if depth != 0 {
                    for (item, data) in [(old, &self.old), (new, &self.new)] {
                        if item.mode != 0 && self.queue.content(item.id).is_none() {
                            self.budget.charge(data.len())?;
                            self.queue.remember(item.id, data);
                        }
                    }
                }
                let from = a.label.as_os_str().as_bytes();
                let to = b.label.as_os_str().as_bytes();
                if old.mode != 0 && new.mode != 0 && old.mode & 0o170000 != new.mode & 0o170000 {
                    let empty = Item { mode: 0, id: Id::null() };
                    self.push(old, empty, from, from);
                    self.push(empty, new, to, to);
                } else {
                    self.push(old, new, if old.mode == 0 { to } else { from }, if new.mode == 0 { from } else { to });
                }
            }
        }
        if !tree {
            return Ok(());
        }
        if depth >= 256 {
            return Err(Error::unsupported("deep no-index directory"));
        }
        let mut names = BTreeSet::new();
        for side in [left, right].into_iter().filter(|s| s.kind == Kind::Tree) {
            let fail = |e| Error::io("list", &side.path, e);
            for entry in fs::read_dir(&side.path).map_err(fail)? {
                names.insert(entry.map_err(fail)?.file_name());
            }
        }
        for name in names {
            relative.push(&name);
            self.compare(&left.child(&name)?, &right.child(&name)?, relative, depth.saturating_add(1))?;
            relative.pop();
        }
        Ok(())
    }
    fn push(&mut self, old: Item<H>, new: Item<H>, from: &[u8], path: &[u8]) {
        let status = if old.mode == 0 {
            b'A'
        } else if new.mode == 0 {
            b'D'
        } else {
            b'M'
        };
        let mut save = |label: &[u8]| {
            let start = self.queue.paths.len();
            self.queue.paths.extend_from_slice(label);
            start..self.queue.paths.len()
        };
        let from = (from != path).then(|| save(from));
        let mut pair = Pair { path: save(path), from, old, new, status, score: 0, unknown: false, dirty: *b".." };
        if self.opts.break_rewrites && pair.rewrite_candidate() {
            pair.score = super::rewrite::score(&self.old, &self.new, self.opts.break_scores).unwrap_or_default();
        }
        self.queue.pairs.push(pair);
    }
    fn emit(&mut self, directories: bool) -> Result<()> {
        let q = &mut self.queue;
        let needed = if directories {
            // Filesystem candidates have no object ID when Git tests for empty blobs.
            q.detect_with(None, self.opts.detection, self.opts.threshold, self.opts.limit, false)?
        } else {
            None
        };
        self.opts.filesystem_renames = needed.is_some();
        super::warn_limit("diff.renameLimit", needed.unwrap_or_default());
        let destination = |p: &Pair<H>| {
            if p.new.mode == 0 { b"/dev/null".as_slice() } else { q.paths.get(p.path.clone()).unwrap_or_default() }
        };
        if self.opts.order.is_some() {
            q.pairs.sort_by_cached_key(|p| self.opts.rank(destination(p)));
        }
        if let Some((path, skip, _)) = &self.opts.rotate
            && let Some(pos) = q.pairs.iter().position(|p| destination(p) >= path.as_slice())
        {
            if *skip {
                q.pairs.drain(..pos);
            } else {
                q.pairs.rotate_left(pos);
            }
        }
        q.filter(&self.opts);
        for pair in &q.pairs {
            let file = File {
                pair,
                from: pair.from.clone().map(|span| name(&q.paths, span)).transpose()?,
                path: name(&q.paths, pair.path.clone())?,
                old: if pair.old.mode == 0 { b"" } else { q.content(pair.old.id).unwrap_or(&self.old) },
                new: if pair.new.mode == 0 { b"" } else { q.content(pair.new.id).unwrap_or(&self.new) },
                widths: [self.width; 2],
                high: self.high,
            };
            self.changed |= self.render.file(&self.opts, file, false, None)?;
        }
        if let Some(quote) = self.opts.merge_summary {
            q.pairs.retain(|p| !self.render.omitted.contains(&p.path.start));
            crate::merge::stat::summary(q, &mut self.summary, quote)?;
        }
        Ok(())
    }
}

fn pathspec(config: &Config, paths: &[OsString]) -> Result<Pathspec> {
    let literal = config.pathspec_defaults.resolved()?.literal == Some(true);
    for path in paths {
        let raw = path.as_bytes();
        let mut pattern = raw;
        // Filesystem comparisons have neither a repository root nor attributes.
        if !literal && let Some(magic) = raw.strip_prefix(b":") {
            let (top, attr) = if let Some(long) = magic.strip_prefix(b"(") {
                let (mut top, mut attr) = (false, false);
                let mut start = 0;
                let mut bytes = long.iter().enumerate();
                while let Some((i, &byte)) = bytes.next() {
                    match byte {
                        b'\\' => {
                            bytes.next();
                        }
                        b',' | b')' => {
                            let word = &long[start..i];
                            top |= word == b"top";
                            attr |= word.starts_with(b"attr:");
                            start = i + 1;
                            if byte == b')' {
                                pattern = &long[start..];
                                break;
                            }
                        }
                        _ => (),
                    }
                }
                (top, attr)
            } else {
                let n = magic.iter().take_while(|b| matches!(b, b'/' | b'!' | b'^')).count();
                let (short, rest) = magic.split_at(n);
                pattern = rest.strip_prefix(b":").unwrap_or(rest);
                (short.contains(&b'/'), false)
            };
            let unsupported = match (top, attr) {
                (true, true) => "'top' (mnemonic: '/'), 'attr'",
                (true, false) => "'top' (mnemonic: '/')",
                (false, true) => "'attr'",
                _ => "",
            };
            if !unsupported.is_empty() {
                return Err(Error::invalid(format!(
                    "{}: pathspec magic not supported by this command: {unsupported}",
                    path.to_string_lossy()
                )));
            }
        }
        let pattern = Path::new(OsStr::from_bytes(pattern));
        let mut depth = 0usize;
        for part in pattern.components() {
            match part {
                std::path::Component::CurDir => (),
                std::path::Component::Normal(_) => depth += 1,
                std::path::Component::ParentDir if depth > 0 => depth -= 1,
                _ => return Err(Error::invalid(format!("'{}' is outside the directory tree", pattern.display()))),
            }
        }
    }
    config.pathspec(b"", paths)
}

fn run<H: HashKind>(
    cwd: &Path,
    config: &Config,
    out: &mut dyn Write,
    mut opts: Options,
    paths: &[OsString],
) -> Result<ExitStatus> {
    opts.filesystem = true;
    let [a, b, rest @ ..] = paths else { return Ok(usage()) };
    let inaccessible = |label: &OsStr| {
        eprintln!("error: Could not access '{}'", label.to_string_lossy());
        ExitStatus::Failure
    };
    let operand = |label: &OsStr| match Side::new(cwd, label) {
        Ok(side) => Ok(Some(side)),
        Err(e) if matches!(e.reason(), fori_core::Reason::Io { .. }) => Ok(None),
        Err(e) => Err(e),
    };
    let Some(mut left) = operand(a)? else { return Ok(inaccessible(a)) };
    let Some(mut right) = operand(b)? else { return Ok(inaccessible(b)) };
    if !rest.is_empty() && !(left.kind == Kind::Tree && right.kind == Kind::Tree) {
        eprintln!("warning: Limiting comparison with pathspecs is only supported if both paths are directories.");
        return Ok(usage());
    }
    let spec = pathspec(config, rest)?;
    if left.kind == Kind::Stdin && right.kind == Kind::Stdin {
        return Ok(ExitStatus::Success);
    }
    if spec.needs_attributes() {
        return Err(Error::unsupported("attribute no-index pathspec"));
    }
    if (left.kind == Kind::Tree) != (right.kind == Kind::Tree) {
        let (dir, file) = if left.kind == Kind::Tree { (&mut left, &right) } else { (&mut right, &left) };
        match file.kind {
            Kind::Stdin => return Err(Error::invalid("cannot compare stdin to a directory")),
            Kind::Pipe => return Err(Error::invalid("cannot compare a named pipe to a directory")),
            _ => {
                *dir = dir.child(file.label.file_name().ok_or_else(|| Error::invalid("missing filename"))?)?;
                if dir.kind == Kind::Missing {
                    return Ok(inaccessible(dir.label.as_os_str()));
                }
            }
        }
    }
    let width = match opts.abbrev {
        Some(n) if n != 0 => n,
        _ => match config.get("core.abbrev") {
            None | Some(b"auto") => 7,
            Some(b"no") => usize::MAX,
            Some(n) => revision::number(n)?.max(4),
        },
    };
    let mut compare = Comparison {
        queue: Queue::<H>::default(),
        budget: crate::bounded::Budget::new(128 << 20),
        summary: Vec::new(),
        opts,
        spec,
        high: config.boolean("core.quotepath", true)?,
        width,
        render: Render::default(),
        changed: false,
        old: Vec::new(),
        new: Vec::new(),
    };
    compare.compare(&left, &right, &mut PathBuf::new(), 0)?;
    compare.emit(left.kind == Kind::Tree || right.kind == Kind::Tree)?;
    let render = &mut compare.render;
    if render.discard(&compare.opts) {
        return Ok(ExitStatus::Success);
    }
    render.finish_patch(&compare.opts);
    if !compare.opts.quiet {
        render.stats.render(&compare.opts, &mut render.raw)?;
        if let Some(settings) = compare.opts.dirstat {
            render.directories.render(settings, &mut render.raw)?;
        }
        render.raw.extend_from_slice(&compare.summary);
        if !render.raw.is_empty() && !render.patch.is_empty() {
            render.raw.push(compare.opts.term());
        }
        compare.opts.write_output(out, &render.raw)?;
        compare.opts.write_output(out, &render.patch)?;
    }
    Ok(if render.check_failed {
        ExitStatus::Code(3)
    } else if compare.changed {
        ExitStatus::Failure
    } else {
        ExitStatus::Success
    })
}
