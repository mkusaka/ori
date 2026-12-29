//! Compare filesystem operands without loading the index or writing objects.
//! The labels are the arguments, not paths relative to the worktree root.
use super::{Command, Context, ExitStatus, Options, Render, queue::Pair, render::File};
use crate::{Standalone, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_diff::{
    Item,
    text::{
        is_binary,
        rename::{MAX_SCORE, Signature},
    },
};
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

struct Arguments<'a> {
    flags: Vec<OsString>,
    paths: &'a [OsString],
    explicit: bool,
}
fn split(args: &[OsString]) -> Arguments<'_> {
    let mut flags = Vec::new();
    let mut explicit = false;
    let mut paths = args;
    while let Some((arg, rest)) = paths.split_first() {
        match arg.as_bytes() {
            b"--" => {
                paths = rest;
                break;
            }
            b"--no-index" => explicit = true,
            b"-I"
            | b"-S"
            | b"-G"
            | b"--ignore-matching-lines"
            | b"--output-indicator-new"
            | b"--output-indicator-old"
            | b"--output-indicator-context"
                if !rest.is_empty() =>
            {
                flags.push(arg.clone());
                if let Some((value, tail)) = rest.split_first() {
                    flags.push(value.clone());
                    paths = tail;
                    continue;
                }
            }
            b"-" => break,
            s if s.starts_with(b"-") => flags.push(arg.clone()),
            _ => break,
        }
        paths = rest;
    }
    Arguments { flags, paths, explicit }
}

fn usage() -> ExitStatus {
    eprintln!("usage: git diff --no-index [<options>] <path> <path> [<pathspec>...]");
    ExitStatus::Usage
}

pub(super) fn repository(ctx: &mut Context<'_>, args: &[OsString]) -> Result<Option<ExitStatus>> {
    let mut input = split(args);
    if !input.explicit {
        let Some(root) = ctx.repo.layout.worktree.as_deref() else { return Ok(None) };
        if input.paths.len() != 2
            || !input.paths.iter().any(|name| {
                let path = Path::new(name);
                (path.is_absolute() || path.components().any(|c| c == std::path::Component::ParentDir))
                    && ctx.cwd.join(path).canonicalize().is_ok_and(|p| !p.starts_with(root))
            })
        {
            return Ok(None);
        }
    }
    if input.paths.len() < 2 {
        return Ok(Some(usage()));
    }
    if input.flags.iter().any(|arg| matches!(arg.as_bytes(), b"--cached" | b"--staged" | b"--root")) {
        return Err(Error::unsupported("no-index comparison option"));
    }
    input.flags.push("--".into());
    let (mut opts, _, _) = Options::parse(ctx, &input.flags, Command::Diff)?;
    if opts.prefixes == Some((b"i/", b"w/")) {
        opts.prefixes = Some((b"1/", b"2/"));
    }
    let config = &ctx.repo.config;
    let result = match ctx.repo.layout.format {
        Format::Sha1 => run::<Sha1>(&ctx.cwd, config, ctx.out, opts, input.paths),
        Format::Sha256 => run::<Sha256>(&ctx.cwd, config, ctx.out, opts, input.paths),
    }?;
    Ok(Some(result))
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut input = split(args);
    if input.flags.iter().any(|a| a.as_bytes().starts_with(b"--find-object=")) {
        return Err(Error::invalid("--find-object requires a git repository"));
    }
    if input.flags.iter().any(|a| matches!(a.as_bytes(), b"--cached" | b"--staged" | b"--root")) {
        return Err(Error::unsupported("no-index comparison option"));
    }
    if input.paths.len() < 2 {
        return Ok(usage());
    }
    input.flags.push("--".into());
    let (mut opts, _, _) = Options::configured(None, &ctx.config, &ctx.cwd, &input.flags, Command::Diff)?;
    if opts.prefixes == Some((b"i/", b"w/")) {
        opts.prefixes = Some((b"1/", b"2/"));
    }
    run::<Sha1>(&ctx.cwd, &ctx.config, ctx.out, opts, input.paths)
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

// The object-backed rename queue cannot load arbitrary filesystem operands.
// Keep one signature so a file/directory replacement with disjoint contents
// can still be emitted. Refuse ambiguous sets before flushing any output.
#[derive(Default)]
struct Candidates {
    first: Option<(bool, Signature, bool)>,
    multiple: bool,
    both: bool,
}
impl Candidates {
    fn check(&mut self, addition: bool, data: &[u8]) -> Result<()> {
        let signature = || Signature::new(data, is_binary(data));
        let Some((first, previous, empty)) = &self.first else {
            self.first = Some((addition, signature(), data.is_empty()));
            return Ok(());
        };
        if *first == addition && !self.both {
            self.multiple = true;
            return Ok(());
        }
        if self.multiple || self.both || (*empty && data.is_empty()) || previous.score(&signature()) >= MAX_SCORE / 2 {
            return Err(Error::unsupported("no-index directory rename detection"));
        }
        self.both = true;
        Ok(())
    }
}

struct Comparison {
    candidates: Candidates,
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
impl Comparison {
    fn compare<H: HashKind>(&mut self, left: &Side, right: &Side, relative: &mut PathBuf, depth: usize) -> Result<()> {
        let tree = left.kind == Kind::Tree || right.kind == Kind::Tree;
        let leaf = |kind| !matches!(kind, Kind::Tree | Kind::Missing);
        if (leaf(left.kind) || leaf(right.kind)) && self.spec.matches(relative.as_os_str().as_bytes(), None)? {
            let (a, b) = if self.opts.reverse { (right, left) } else { (left, right) };
            let old = a.read::<H>(&mut self.old)?;
            let new = b.read::<H>(&mut self.new)?;
            if old.mode != new.mode || self.old != self.new {
                if depth != 0 && self.opts.detection != super::Detection::Off {
                    if old.mode == 0 {
                        self.candidates.check(true, &self.new)?;
                    } else if new.mode == 0 {
                        self.candidates.check(false, &self.old)?;
                    }
                }
                let from = a.label.as_os_str().as_bytes();
                let to = b.label.as_os_str().as_bytes();
                if old.mode != 0 && new.mode != 0 && old.mode & 0o170000 != new.mode & 0o170000 {
                    let empty = Item { mode: 0, id: Id::null() };
                    self.emit(old, empty, from, from)?;
                    self.emit(empty, new, to, to)?;
                } else {
                    self.emit(old, new, if old.mode == 0 { to } else { from }, if new.mode == 0 { from } else { to })?;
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
            self.compare::<H>(&left.child(&name)?, &right.child(&name)?, relative, depth.saturating_add(1))?;
            relative.pop();
        }
        Ok(())
    }
    fn emit<H: HashKind>(&mut self, old: Item<H>, new: Item<H>, from: &[u8], path: &[u8]) -> Result<()> {
        let status = if old.mode == 0 {
            b'A'
        } else if new.mode == 0 {
            b'D'
        } else {
            b'M'
        };
        let pair = Pair { path: 0..0, from: None, old, new, status, score: 0, unknown: false, dirty: *b".." };
        let file = File {
            pair: &pair,
            from: (from != path).then_some(from),
            path,
            old: if old.mode == 0 { b"" } else { &self.old },
            new: if new.mode == 0 { b"" } else { &self.new },
            widths: [self.width; 2],
            high: self.high,
        };
        let changed = self.render.file(&self.opts, file, false, None)?;
        if changed
            && let Some(quote) = self.opts.merge_summary
            && old.mode != new.mode
        {
            let mut queue = super::queue::Queue::<H>::default();
            queue.paths.extend_from_slice(path);
            queue.pairs.push(Pair { path: 0..path.len(), ..pair });
            crate::merge::stat::summary(&queue, &mut self.summary, quote)?;
        }
        self.changed |= changed;
        Ok(())
    }
}

fn run<H: HashKind>(
    cwd: &Path,
    config: &Config,
    out: &mut dyn Write,
    mut opts: Options,
    paths: &[OsString],
) -> Result<ExitStatus> {
    // Raw output precedes content hashing, even when a patch follows it.
    if opts.statuses.active() || opts.merge_base || opts.rotate.is_some() {
        return Err(Error::unsupported("filter, merge base or rotation with --no-index"));
    }
    opts.filesystem = true;
    let [a, b, rest @ ..] = paths else { return Ok(usage()) };
    let mut left = Side::new(cwd, a)?;
    let mut right = Side::new(cwd, b)?;
    if !rest.is_empty() && !(left.kind == Kind::Tree && right.kind == Kind::Tree) {
        return Ok(usage());
    }
    let spec = Pathspec::parse(b"", rest)?;
    if spec.needs_attributes() {
        return Err(Error::unsupported("attribute no-index pathspec"));
    }
    if (left.kind == Kind::Tree) != (right.kind == Kind::Tree) {
        let (dir, file) = if left.kind == Kind::Tree { (&mut left, &right) } else { (&mut right, &left) };
        match file.kind {
            Kind::Stdin => return Err(Error::invalid("cannot compare stdin to a directory")),
            Kind::Pipe => return Err(Error::invalid("cannot compare a named pipe to a directory")),
            Kind::Missing => (),
            _ => {
                *dir = dir.child(file.label.file_name().ok_or_else(|| Error::invalid("missing filename"))?)?;
                if dir.kind == Kind::Missing {
                    return Err(Error::invalid(format!("Could not access '{}'", dir.label.display())));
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
    if left.kind == Kind::Tree
        && right.kind == Kind::Tree
        && (opts.detection == super::Detection::Copies || opts.threshold != 0 && opts.threshold != MAX_SCORE / 2)
    {
        return Err(Error::unsupported("no-index directory rename settings"));
    }
    let mut compare = Comparison {
        candidates: Candidates::default(),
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
    compare.compare::<H>(&left, &right, &mut PathBuf::new(), 0)?;
    let render = &mut compare.render;
    if compare.opts.pickaxe_all && !render.picked {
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
