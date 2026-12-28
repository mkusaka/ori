//! Shared tree and index comparison driver. Only rename selection and aggregate
//! output require a complete queue; raw and patch output can drain by page.
mod batch;
mod options;
mod queue;
mod render;
mod stats;
mod worktree;

use crate::{Context, ExitStatus, output_error, revision, stage};
use batch::Batches;
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::{Change, Intent, TreeIter, base_name_compare, staged, tree_to_tree};
use fori_history::{Commit, Peel, peel};
use fori_odb::ObjectStore;
use fori_repo::Pathspec;
use options::{Detection, Names, Options};
use queue::Queue;
use render::Render;
use std::{cmp::Ordering, ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq)]
enum Command {
    Tree,
    Index,
    Files,
    Diff,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx, args, Command::Tree)
}
pub(crate) fn files(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx, args, Command::Files)
}
pub(crate) fn index(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx, args, Command::Index)
}

pub(crate) fn diff(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if args.iter().any(|a| matches!(a.as_bytes(), b"--cached" | b"--staged"))
        && args.iter().all(|a| {
            matches!(
                a.as_bytes(),
                b"--cached"
                    | b"--staged"
                    | b"--raw"
                    | b"--name-only"
                    | b"--name-status"
                    | b"-z"
                    | b"--no-abbrev"
                    | b"--quiet"
                    | b"--exit-code"
            )
        })
        && args.iter().any(|a| matches!(a.as_bytes(), b"--raw" | b"--name-only" | b"--name-status" | b"--quiet"))
    {
        return crate::diff::run(ctx, args);
    }
    dispatch(ctx, args, Command::Diff)
}

fn dispatch(ctx: &mut Context<'_>, args: &[OsString], command: Command) -> Result<ExitStatus> {
    let (opts, revs, paths) = Options::parse(ctx, args, command)?;
    match ctx.repo.layout.format {
        Format::Sha1 => compare::<Sha1>(ctx, command, &opts, &revs, &paths),
        Format::Sha256 => compare::<Sha256>(ctx, command, &opts, &revs, &paths),
    }
}

struct Output<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    opts: &'a Options,
    paths: &'a Pathspec,
    batches: Batches<'a, H>,
    queue: Queue<H>,
    render: Render,
    out: &'a mut dyn Write,
    header: Option<Id<H>>,
    changed: bool,
}
impl<H: HashKind> Output<'_, H> {
    fn push(&mut self, c: Change<'_, H>) -> Result<()> {
        if !self.paths.matches(c.path, None)? {
            return Ok(());
        }
        self.selected(c, false)
    }
    fn selected(&mut self, c: Change<'_, H>, unknown: bool) -> Result<()> {
        if c.unmerged && self.opts.bodies() {
            return Err(Error::unsupported("unmerged patch"));
        }
        self.queue.add(c, self.opts.reverse);
        if let Some(p) = self.queue.pairs.last_mut() {
            p.unknown = unknown;
        }
        if self.opts.detection == Detection::Off
            && !self.opts.summary()
            && !(self.opts.patch && self.opts.names != Names::None)
            && self.queue.pairs.len() >= 64
        {
            self.flush()?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        if self.queue.pairs.is_empty() {
            return Ok(());
        }
        let opts = self.opts;
        self.queue.detect(self.store, opts.detection, opts.threshold, opts.limit)?;
        if let Some(id) = self.header.take() {
            self.out
                .write_all(id.hex().as_bytes())
                .and_then(|()| self.out.write_all(&[opts.term()]))
                .map_err(output_error)?;
        }
        self.changed |= self.batches.render(&self.queue, opts, &mut self.render)?;
        if !opts.quiet {
            if opts.summary() {
                self.render.stats.render(opts, &mut self.render.raw)?;
            }
            if !self.render.raw.is_empty() && !self.render.patch.is_empty() {
                self.render.raw.push(opts.term());
            }
            self.out
                .write_all(&self.render.raw)
                .and_then(|()| self.out.write_all(&self.render.patch))
                .map_err(output_error)?;
        }
        self.queue.clear();
        self.render.raw.clear();
        self.render.patch.clear();
        Ok(())
    }
}

fn compare<H: HashKind>(
    ctx: &mut Context<'_>,
    command: Command,
    opts: &Options,
    revs: &[&[u8]],
    paths: &Pathspec,
) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut buf = Vec::new();
    let resolve = |name: &[u8]| revision::resolve::<H>(ctx, name).map(|r| r.id);
    let mut tree = |id| peel(&store, id, Peel::To(ObjectKind::Tree), &mut buf).map(|r| r.0);
    let mut header = None;
    let (before, after) = match (command, revs, opts.cached) {
        (Command::Tree, [name], _) => {
            let id = peel(&store, resolve(name)?, Peel::To(ObjectKind::Commit), &mut Vec::new())?.0;
            let mut data = Vec::new();
            store.read(&id, &mut data)?;
            let commit = Commit::<H>::parse(&data)?;
            let mut parents = commit.parents();
            let parent = parents.next();
            if parents.next().is_some() || parent.is_none() && !opts.root {
                return Ok(ExitStatus::Success);
            }
            if !opts.no_id {
                header = Some(id);
            }
            (parent.map(&mut tree).transpose()?, Some(commit.tree))
        }
        (Command::Tree | Command::Diff, [old, new], false) => (Some(tree(resolve(old)?)?), Some(tree(resolve(new)?)?)),
        (Command::Index | Command::Diff, [old], _) => (Some(tree(resolve(old)?)?), None),
        (Command::Diff, [], true) => (revision::head::<H>(&ctx.repo.layout)?.id.map(&mut tree).transpose()?, None),
        (Command::Files | Command::Diff, [], false) => (None, None),
        _ => return Ok(ExitStatus::Usage),
    };
    let full_raw = command != Command::Diff && opts.abbrev.is_none();
    let minimum = match opts.abbrev {
        Some(n) if n != 0 => n,
        _ => revision::minimum(&ctx.repo.config, &store)?,
    };
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let policy = if !opts.cached && after.is_none() { Some(crate::working::policy(ctx)?) } else { None };
    let mut output = Output {
        store: &store,
        opts,
        paths,
        batches: Batches::new(&store, minimum, full_raw, high),
        queue: Queue::default(),
        render: Render::default(),
        out: ctx.out,
        header,
        changed: false,
    };
    if let Some(policy) = policy {
        worktree::compare(&mut output, &ctx.repo, policy, command, before)?;
    } else if opts.cached {
        let index = stage::Snapshot::read(&ctx.repo.layout.index_file)?;
        let intent = if command == Command::Diff { Intent::Hide } else { Intent::Show };
        staged(&stage::Store(&store), before, &index.index, intent, |c| output.push(c))?;
    } else if opts.recursive {
        tree_to_tree(&stage::Store(&store), before, after, |c| output.push(c))?;
    } else {
        top_level(&store, before, after, |c| output.push(c))?;
    }
    output.flush()?;
    Ok(if opts.exit && output.changed { ExitStatus::Failure } else { ExitStatus::Success })
}

pub(crate) struct LogDiff {
    opts: Options,
    paths: Pathspec,
    high: bool,
}
impl LogDiff {
    pub(crate) fn parse(ctx: &Context<'_>, args: &[OsString]) -> Result<Self> {
        let (opts, _, paths) = Options::parse(ctx, args, Command::Diff)?;
        Ok(Self { opts, paths, high: ctx.repo.config.boolean("core.quotepath", true)? })
    }
    pub(crate) fn render<H: HashKind>(
        &self,
        store: &ObjectStore<H>,
        minimum: usize,
        parent: Option<Id<H>>,
        tree: Id<H>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let before = parent.map(|p| revision::tree(store, p, &mut Vec::new())).transpose()?;
        let mut output = Output {
            store,
            opts: &self.opts,
            paths: &self.paths,
            batches: Batches::new(store, minimum, false, self.high),
            queue: Queue::default(),
            render: Render::default(),
            out,
            header: None,
            changed: false,
        };
        tree_to_tree(&stage::Store(store), before, Some(tree), |c| output.push(c))?;
        output.flush()
    }
}

fn top_level<H: HashKind>(
    store: &ObjectStore<H>,
    old: Option<Id<H>>,
    new: Option<Id<H>>,
    mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    let mut a = Vec::new();
    let mut b = Vec::new();
    if let Some(id) = old {
        store.read(&id, &mut a)?;
    }
    if let Some(id) = new {
        store.read(&id, &mut b)?;
    }
    let mut left = TreeIter::<H>::new(&a);
    let mut right = TreeIter::<H>::new(&b);
    let mut x = left.next().transpose()?;
    let mut y = right.next().transpose()?;
    while let Some(item) = x.or(y) {
        let order = match (x, y) {
            (Some(a), Some(b)) => base_name_compare(a.name, a.item.mode, b.name, b.item.mode),
            (None, _) => Ordering::Greater,
            _ => Ordering::Less,
        };
        let mut path = item.name;
        let before = if order != Ordering::Greater {
            let entry = x.take();
            x = left.next().transpose()?;
            entry.map(|e| e.item)
        } else {
            None
        };
        let after = if order != Ordering::Less {
            let entry = y.take();
            y = right.next().transpose()?;
            entry.map(|e| {
                path = e.name;
                e.item
            })
        } else {
            None
        };
        if before != after {
            emit(Change { path, before, after, unmerged: false })?;
        }
    }
    Ok(())
}
