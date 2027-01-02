//! Project paths from the index or a tree onto the index, worktree, or both.
pub(super) mod conflict;
mod overlay;
pub(crate) mod patch;
use crate::{
    Context, ExitStatus, checkout_index,
    effects::index::{Action, LockedIndex, Updates},
    read_tree, revision,
    stage::Store,
    switch::{PathSource, Source},
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
use fori_diff::Item;
use fori_index::{Comparison, Entry, StatData};
use fori_repo::{Hooks, Pathspec};
use fori_work::checkout::{Change, Decision, Disk, Mode, PathState, Plan, Trees, Worktree, plan};
use std::{ffi::OsString, ops::Range, os::unix::ffi::OsStrExt};

#[derive(Default)]
struct Options<'a> {
    source_kind: Source,
    pinned: Option<PathSource<fori_core::Hex>>,
    source: Option<&'a [u8]>,
    staged: bool,
    work: bool,
    recurse: bool,
    stage: u8,
    overlay: bool,
    reverse_stash: bool,
    /// Stash cleans up with `apply`, which runs no checkout hook.
    unhooked: bool,
    verify_stash: Option<crate::stash::VerifyCleanup<'a>>,
    /// Leave paths alone whose index entry already equals the source.
    changed_only: bool,
    count: bool,
    merge: bool,
    ignore_unmerged: bool,
    ignore_skip: bool,
    quiet: bool,
    style: Option<fori_diff::text::merge::Style>,
    paths: Vec<OsString>,
}

pub(super) fn can_save_inputs<H: HashKind>(plan: &Plan<'_, H>) -> bool {
    !plan.removals.is_empty()
        && plan.expected.len() == plan.removals.len()
        && plan.expected.iter().all(|f| {
            f.is_some_and(|f| match f.mode & 0o170000 {
                0o100000 | 0o040000 => true,
                // Linked inputs require an open pin across each link-count change.
                0o120000 => f.nlink == 1 || cfg!(any(target_os = "linux", target_os = "macos")),
                _ => false,
            })
        })
        && plan.files.iter().all(|(_, item)| matches!(item.mode, 0o100644 | 0o100755 | 0o120000))
}

pub(super) fn finish_inputs(tree: &mut Worktree, publish: bool, result: Result<()>) -> Result<()> {
    if let Err(error) = tree.release_inputs(result.is_ok()) {
        if result.is_ok() {
            if publish {
                eprintln!("warning: checkout index was installed; inspect the worktree before retrying");
            }
            return Err(error);
        }
        eprintln!("error: {error}");
    }
    result
}

// Retirement moves the original inode, not a clean approximation of its bytes.
pub(super) fn save_inputs<H: HashKind>(ctx: &Context<'_>, work: &mut Worktree, plan: &Plan<'_, H>) -> Result<()> {
    save_displaced(ctx, work, plan, [])
}

pub(super) fn save_displaced<'a, H: HashKind>(
    ctx: &Context<'_>,
    work: &mut Worktree,
    plan: &Plan<'_, H>,
    displaced: impl IntoIterator<Item = &'a [u8]>,
) -> Result<()> {
    save_displaced_or_backed(ctx, work, plan, displaced, &[])
}

pub(super) fn save_displaced_or_backed<'a, H: HashKind>(
    ctx: &Context<'_>,
    work: &mut Worktree,
    plan: &Plan<'_, H>,
    displaced: impl IntoIterator<Item = &'a [u8]>,
    blobs: &[bool],
) -> Result<()> {
    if plan.expected.len() != plan.removals.len()
        || plan.expected.iter().any(|f| {
            f.is_none_or(|f| {
                f.nlink > 1
                    && !matches!(f.mode & 0o170000, 0o040000 | 0o100000 | 0o120000)
                    && !cfg!(target_os = "linux")
            })
        })
    {
        return Err(Error::unsupported("unobserved or linked special file in checkout"));
    }
    if plan.removals.len() == blobs.len() && blobs.iter().all(|&blob| blob) {
        work.save_checkout_inputs(None, plan, &[], blobs);
        return Ok(());
    }
    let mut removed: std::collections::HashSet<_> = plan.removals.iter().map(|p| p.as_bytes()).collect();
    let keep: Vec<_> = plan.edits.iter().map(|(p, _)| removed.remove(p.as_bytes())).collect();
    for name in displaced {
        removed.remove(name);
    }
    if !removed.is_empty() {
        return Err(Error::invalid("checkout removal set changed"));
    }
    let dir = crate::effects::claim::Claimed::create(&ctx.repo.layout.git_dir)?;
    let pin = dir.directory_handle()?.try_clone().map_err(|e| Error::io("pin checkout inputs", dir.path(), e))?;
    work.save_checkout_inputs(Some((pin, dir.path().to_owned())), plan, &keep, blobs);
    dir.retain();
    Ok(())
}

pub(super) fn overlay_option(arg: &[u8]) -> Option<bool> {
    match arg {
        b"--overlay" => Some(true),
        b"--no-overlay" => Some(false),
        _ => None,
    }
}

#[derive(Default)]
struct Selection<'a> {
    staged: Option<bool>,
    work: Option<bool>,
    source: Option<&'a [u8]>,
    quiet: bool,
    conflicts: conflict::Choice,
}

const SOURCE: &[u8] = b"source";
const STAGED: &[u8] = b"staged";
const WORKTREE: &[u8] = b"worktree";
const QUIET: &[u8] = b"quiet";

fn selection_option(flag: &[u8]) -> Option<&[u8]> {
    if let Some(name) = flag.strip_prefix(b"--") {
        let name = name.strip_prefix(b"no-").unwrap_or(name);
        return matches!(name, [b's' | b'w' | b'q', ..]).then_some(flag);
    }
    matches!(flag, b"S" | b"W" | b"s" | b"q").then_some(flag)
}

impl<'a> Selection<'a> {
    fn option(&mut self, flag: &'a [u8], next: impl FnOnce() -> Option<&'a [u8]>) -> Result<Option<ExitStatus>> {
        if let Some(long) = flag.strip_prefix(b"--") {
            let names = &[SOURCE, STAGED, WORKTREE, QUIET];
            let Some((name, enabled)) = crate::options::long_option(long, names)? else {
                return Ok(Some(ExitStatus::Usage));
            };
            let value = long.splitn(2, |&c| c == b'=').nth(1);
            if name == SOURCE && enabled {
                let Some(value) = value.or_else(next) else {
                    eprintln!("error: option `source' requires a value");
                    return Ok(Some(ExitStatus::Usage));
                };
                self.source = Some(value);
            } else if value.is_some() {
                return crate::options::no_value(name, enabled).map(Some);
            } else {
                match name {
                    SOURCE => self.source = None,
                    STAGED => self.staged = Some(enabled),
                    WORKTREE => self.work = Some(enabled),
                    QUIET => self.quiet = enabled,
                    _ => return Err(Error::unsupported("restore option")),
                }
            }
        } else {
            match flag {
                b"S" => self.staged = Some(true),
                b"W" => self.work = Some(true),
                b"q" => self.quiet = true,
                b"s" => {
                    self.source = next();
                    if self.source.is_none() {
                        eprintln!("error: switch `s' requires a value");
                        return Ok(Some(ExitStatus::Usage));
                    }
                }
                _ => return Err(Error::unsupported("restore option")),
            }
        }
        Ok(None)
    }

    fn destinations(&self) -> Result<(bool, bool)> {
        // Worktree is the default only when neither destination was mentioned.
        let staged = self.staged.unwrap_or(false);
        let work = self.work.unwrap_or(self.staged.is_none());
        if !staged && !work {
            return Err(Error::invalid("neither '--staged' or '--worktree' is specified"));
        }
        if self.source == Some(b"") {
            return Err(Error::invalid("could not resolve ''"));
        }
        Ok((staged, work))
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    ctx.root()?;
    if let Some(end) = patch::requested(patch::Target::Restore, args) {
        return patch::run(ctx, patch::Target::Restore, args, end);
    }
    if !crate::reset::has_path_file(args) {
        crate::add::patch::check_standalone(args)?;
    }
    parse(ctx, args, None, false)
}

pub(super) fn reverse_stash(
    ctx: &Context<'_>,
    paths: Vec<OsString>,
    verify: crate::stash::VerifyCleanup<'_>,
) -> Result<ExitStatus> {
    let opts = Options { reverse_stash: true, verify_stash: Some(verify), ..stashed(paths) };
    dispatch(ctx, opts)
}

/// Put the paths a stash has saved back to HEAD.
pub(super) fn clear_stashed(
    ctx: &Context<'_>,
    paths: &[OsString],
    verify: crate::stash::VerifyCleanup<'_>,
) -> Result<ExitStatus> {
    let opts = Options { source_kind: Source::Checkout, verify_stash: Some(verify), ..stashed(paths.to_vec()) };
    dispatch(ctx, opts)
}

/// `stash --keep-index` after the cleanup: only staged changes have to come
/// back. A difference elsewhere is an edit made since then.
pub(super) fn keep_index(ctx: &Context<'_>, tree: &[u8], paths: Vec<OsString>) -> Result<ExitStatus> {
    let opts = Options {
        source: Some(tree),
        source_kind: Source::Checkout,
        unhooked: false,
        changed_only: true,
        ..stashed(paths)
    };
    dispatch(ctx, opts)
}

fn stashed(paths: Vec<OsString>) -> Options<'static> {
    Options { source: Some(b"HEAD"), staged: true, work: true, unhooked: true, paths, ..Options::default() }
}

pub(super) fn checkout_paths(ctx: &Context<'_>, before: &[OsString], paths: &[OsString]) -> Result<ExitStatus> {
    checkout_selected(ctx, before, paths, false)
}

pub(super) fn checkout_selected(
    ctx: &Context<'_>,
    before: &[OsString],
    paths: &[OsString],
    count: bool,
) -> Result<ExitStatus> {
    parse(ctx, before, Some(paths), count)
}

fn parse(ctx: &Context<'_>, args: &[OsString], paths: Option<&[OsString]>, count: bool) -> Result<ExitStatus> {
    let checkout = paths.is_some();
    let mut opts = Options {
        source_kind: if checkout { Source::Checkout } else { Source::Restore },
        work: checkout,
        overlay: checkout,
        count,
        paths: paths.unwrap_or_default().to_vec(),
        recurse: ctx.repo.config.boolean("submodule.recurse", false)?,
        ..Options::default()
    };
    let mut selection = Selection::default();
    let mut input = crate::reset::PathInput::default();
    // List checkout passes the whole command, not a pre-split path suffix.
    let list_checkout = count && matches!(paths, Some([]));
    let mut args_has_separator = false;
    let mut literal = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--end-of-options" if !checkout => {
                opts.paths.extend(args.cloned());
                break;
            }
            b"--" => {
                if list_checkout && !opts.paths.is_empty() {
                    return Err(Error::invalid(format!(
                        "only one reference expected, {} given.",
                        opts.paths.len() + 1
                    )));
                }
                args_has_separator = true;
                opts.count = false;
                opts.paths.extend(args.cloned());
                break;
            }
            b"--end-of-options" if !literal => literal = true,
            name if literal && opts.source.is_none() => {
                opts.source = Some(crate::switch::checkout_name(name));
                opts.staged = true;
            }
            _ if literal && list_checkout => opts.paths.push(arg.clone()),
            _ if literal => return Err(Error::unsupported("path checkout option")),
            b"-p" | b"--patch" | b"--no-patch" if !checkout => (),
            raw if let Some(flag) = crate::reset::path_input(raw) => {
                if let Some(status) = input.option(ctx, flag, || args.next().map(|a| a.as_bytes()))? {
                    return Ok(status);
                }
            }
            [b'-', c, ..] if *c != b'-' => {
                use crate::options::{Argument, Flags};
                let mut flags = Flags::new(std::slice::from_ref(arg));
                while let Some(Argument::Flag(flag)) = flags.next() {
                    match flag {
                        flag if selection.conflicts.simple(flag, checkout) => (),
                        b"q" if checkout => (opts.quiet, opts.count) = (true, false),
                        _ if !checkout => {
                            let next = || flags.value().or_else(|| args.next().map(|a| a.as_bytes()));
                            if let Some(status) = selection.option(flag, next)? {
                                return Ok(status);
                            }
                        }
                        _ => return Err(Error::unsupported("path checkout option")),
                    }
                }
            }
            raw if !checkout
                && raw.starts_with(b"--")
                && let Some(flag) = selection_option(raw) =>
            {
                if let Some(status) = selection.option(flag, || args.next().map(|a| a.as_bytes()))? {
                    return Ok(status);
                }
            }
            flag if let Some(overlay) = overlay_option(flag) => opts.overlay = overlay,
            flag if conflict::path_option(flag) => {
                let command = if checkout { conflict::Command::Checkout } else { conflict::Command::Restore };
                if !selection.conflicts.long(flag, command, || args.next().map(|a| a.as_bytes()))? {
                    return Ok(ExitStatus::Usage);
                }
            }
            b"--quiet" if checkout => (opts.quiet, opts.count) = (true, false),
            b"--no-quiet" if checkout => (opts.quiet, opts.count) = (false, count),
            flag if checkout && crate::switch::guess_option(flag).is_some() => (),
            flag if checkout && crate::switch::occupancy_option(flag).is_some() => (),
            flag if checkout && flag.starts_with(b"--") && selection.conflicts.simple(flag, checkout) => (),
            b"--no-progress" if checkout => (),
            b"--no-recurse-submodules" => opts.recurse = false,
            b"--recurse-submodules" => opts.recurse = true,
            name if (name == b"-" || !name.starts_with(b"-")) && !checkout => opts.paths.push(arg.clone()),
            name if (name == b"-" || !name.starts_with(b"-")) && opts.source.is_none() => {
                opts.source = Some(crate::switch::checkout_name(name));
                opts.staged = true;
            }
            name if list_checkout && (name == b"-" || !name.starts_with(b"-")) => opts.paths.push(arg.clone()),
            _ => return Err(Error::unsupported(if checkout { "path checkout option" } else { "restore option" })),
        }
    }
    if !checkout {
        (opts.staged, opts.work) = selection.destinations()?;
        opts.source = selection.source;
        opts.quiet = selection.quiet;
    }
    let choice = selection.conflicts;
    let incompatible = choice.detach.then_some("--detach");
    if opts.overlay && opts.staged && opts.source.is_none() {
        // Selection must retain index-only paths just as with explicit --source=HEAD.
        opts.source = Some(b"HEAD");
    }
    // A list reader can block while a peer moves the source or stages files.
    // Pin the tree and filter metadata together; open the index and a fresh object store afterwards.
    if input.specified
        && let Some(name) = opts.tree_source()
    {
        let implicit = checkout && !args_has_separator;
        let kind = if implicit { Source::BeforeList { detach: choice.detach } } else { opts.source_kind };
        fn pin<H: HashKind>(source: PathSource<Id<H>>) -> PathSource<fori_core::Hex> {
            PathSource { tree: source.tree.hex(), treeish: source.treeish.hex(), reference: source.reference }
        }
        opts.pinned = Some(match ctx.repo.layout.format {
            Format::Sha1 => pin(crate::switch::source_tree(ctx, &ctx.objects::<Sha1>()?, name, kind)?),
            Format::Sha256 => pin(crate::switch::source_tree(ctx, &ctx.objects::<Sha256>()?, name, kind)?),
        });
        if implicit && !opts.paths.is_empty() {
            crate::switch::verify_non_filename(ctx, name)?;
        }
    }
    if choice.detach
        && let Some(path) = opts.paths.first()
    {
        return Err(crate::switch::detach_path(path.as_bytes()));
    }
    // Parse the entire input before selecting the index or starting checkout.
    if let Some(paths) = input.file.read(ctx, &opts.paths, incompatible)? {
        if checkout && paths.is_empty() {
            return Err(Error::unsupported("empty checkout pathspec file"));
        }
        opts.count &= opts.source.is_some();
        opts.paths = paths;
    } else if let Some(option) = incompatible {
        return Err(Error::unsupported(option));
    } else if checkout && opts.paths.is_empty() {
        return Err(Error::unsupported("branch checkout without a pathspec source"));
    }
    // Only a nonempty selection reaches Git's path conflict checks.
    if opts.paths.is_empty() {
        return dispatch(ctx, opts);
    }
    choice.check(!checkout && opts.staged, opts.source.is_some(), false)?;
    opts.merge = choice.merging();
    opts.stage = if opts.merge { 2 } else { choice.stage };
    opts.style = choice.style;
    opts.ignore_unmerged = choice.ignore || choice.force;
    opts.ignore_skip = choice.ignore_skip;
    if opts.ignore_skip && (opts.staged || opts.merge || opts.stage != 0 || opts.recurse) {
        return Err(Error::unsupported("ignore skip bits with staged, conflicted or recursive checkout"));
    }
    dispatch(ctx, opts)
}

impl<'a> Options<'a> {
    fn tree_source(&self) -> Option<&'a [u8]> {
        self.source.or_else(|| self.staged.then_some(b"HEAD".as_slice()))
    }
}

fn dispatch(ctx: &Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    fori_core::trace::mode("path");
    if opts.work {
        ctx.root()?;
    }
    if opts.paths.is_empty() {
        return Err(Error::invalid("you must specify path(s) to restore"));
    }
    if ctx.repo.config.raw("core.fsmonitor").is_some()
        && (opts.work || opts.merge || opts.recurse || ctx.repo.config.boolean("core.sparsecheckout", false)?)
    {
        return Err(Error::unsupported("worktree or sparse restore with fsmonitor"));
    }
    if opts.recurse && ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::unsupported("recursive sparse restore"));
    }
    let hooks = Hooks::new(&ctx.repo)?;
    let _ = hooks.configured("post-checkout")?;
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, opts),
        Format::Sha256 => apply::<Sha256>(ctx, opts),
    }
}

/// Paths share one arena, so the index and tree can be joined by ordinal
/// without allocating or performing a tree lookup for each name.
#[derive(Default)]
pub(super) struct Leaves<H: HashKind> {
    pub(super) cache: Vec<u8>,
    names: Vec<u8>,
    items: Vec<(Range<usize>, Item<H>)>,
    matched_dirs: Vec<bool>,
}
impl<H: HashKind> Leaves<H> {
    pub(super) fn read(store: &impl fori_diff::ReadTrees<H>, tree: Option<Id<H>>) -> Result<Self> {
        let mut leaves = Self::default();
        leaves.cache = read_tree::unpack(store, tree, |path, item| {
            leaves.push(path, item);
            Ok(())
        })?;
        Ok(leaves)
    }
    pub(super) fn explicit(
        store: &impl fori_diff::ReadTrees<H>,
        tree: Option<Id<H>>,
        index: &fori_index::Image<H>,
    ) -> Result<Self> {
        let mut leaves = Self::default();
        let mut cursor = index.cursor();
        read_tree::unpack_except(
            store,
            tree,
            |path, item| {
                leaves.push(path, item);
                Ok(())
            },
            |dir, id| {
                let Some(entry) = cursor.get(dir, 0)? else { return Ok(false) };
                if entry.id != id {
                    return Err(Error::unsupported("checkout changes collapsed directory"));
                }
                Ok(true)
            },
        )?;
        Ok(leaves)
    }
    pub(super) fn push(&mut self, path: &[u8], item: Item<H>) {
        let start = self.names.len();
        self.names.extend_from_slice(path);
        self.items.push((start..self.names.len(), item));
    }
    pub(super) fn first_descendant(&self, path: &[u8]) -> Result<Option<&[u8]>> {
        // A sibling such as sub.txt may sort between sub and sub/file.
        let mut prefix = path.to_vec();
        prefix.push(b'/');
        let position = self
            .items
            .partition_point(|(range, _)| self.names.get(range.clone()).is_some_and(|p| p < prefix.as_slice()));
        Ok(self.get(position)?.map(|(p, _)| p).filter(|p| p.starts_with(&prefix)))
    }
    // Overlay retains unrelated index entries, but a selected incoming
    // file and an existing descendant (or the reverse) cannot coexist.
    fn conflicts_with_selection(&self, path: &[u8], spec: &Pathspec) -> Result<bool> {
        for (i, _) in path.iter().enumerate().filter(|(_, byte)| **byte == b'/') {
            let Some(parent) = path.get(..i) else { continue };
            let position = self
                .items
                .partition_point(|(range, _)| self.names.get(range.clone()).is_some_and(|name| name < parent));
            if self.get(position)?.is_some_and(|(name, _)| name == parent) {
                return spec.matches(parent, None);
            }
        }
        let Some(first) = self.first_descendant(path)? else { return Ok(false) };
        let mut position =
            self.items.partition_point(|(range, _)| self.names.get(range.clone()).is_some_and(|name| name < first));
        while let Some((name, _)) = self.get(position)? {
            if !name.strip_prefix(path).is_some_and(|tail| tail.starts_with(b"/")) {
                break;
            }
            if spec.matches(name, None)? {
                return Ok(true);
            }
            position = position.saturating_add(1);
        }
        Ok(false)
    }
    pub(super) fn get(&self, position: usize) -> Result<Option<(&[u8], Item<H>)>> {
        let Some((range, item)) = self.items.get(position) else { return Ok(None) };
        let path = self.names.get(range.clone()).ok_or_else(|| Error::corrupt("tree path offset"))?;
        Ok(Some((path, *item)))
    }
}

fn value<H: HashKind>(entry: Entry<'_, H>) -> Item<H> {
    Item { id: entry.id, mode: entry.mode }
}

fn select<'a, H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options<'_>,
    index: &'a fori_index::Image<H>,
    source: &'a Leaves<H>,
    objects: &fori_odb::ObjectStore<H>,
) -> Result<Option<Vec<PathState<'a, H>>>> {
    let prefix = &ctx.repo.layout.prefix;
    let spec = ctx.repo.config.pathspec(prefix, &opts.paths)?;
    let mut attrs = crate::check_attr::path_attributes(ctx, index, objects, &spec)?;
    let mut checks = source.matched_dirs.clone();
    checks.resize(opts.paths.len(), false);
    let mut seen = vec![None; if spec.has_icase_exact() { opts.paths.len() } else { 0 }];
    let mut paths = Vec::new();
    let mut failed = false;
    let mut conflicts = Vec::new();
    let mut cursor = index.cursor();
    let mut current = cursor.advance()?;
    let sparse = ctx.repo.config.boolean("core.sparsecheckout", false)?;
    let work = (sparse || opts.ignore_skip).then(|| Worktree::open(ctx.root()?, &ctx.repo.config)).transpose()?;
    let rules = index.extension(b"sdir").map(|_| crate::sparse_checkout::Rules::open(ctx)).transpose()?.flatten();
    let mut candidates = work.as_ref().map(|tree| tree.candidates(true));
    let mut position = 0;
    let mut next = source.get(position)?;
    while let Some(path) = current.map(|entry| entry.path).into_iter().chain(next.map(|(path, _)| path)).min() {
        let mut cached = None;
        let first = current.filter(|entry| entry.path == path);
        let mut conflict = false;
        let mut theirs = false;
        while let Some(entry) = current.filter(|entry| entry.path == path) {
            conflict |= entry.stage != 0;
            theirs |= entry.stage == 3;
            if entry.stage == 0 || entry.stage == opts.stage {
                cached = Some(entry);
            }
            current = cursor.advance()?;
        }
        let mut target = None;
        if let Some((_, item)) = next.filter(|(p, _)| *p == path) {
            target = Some(item);
            position = position.checked_add(1).ok_or_else(|| Error::corrupt("tree path count"))?;
            next = source.get(position)?;
        }
        if let Some(entry) = cached.filter(|e| e.flags.skip_worktree) {
            let Some(probe) = &mut candidates else {
                if spec.matches(path, None)? {
                    return Err(Error::unsupported("restore skip-worktree"));
                }
                continue;
            };
            let name = path.strip_suffix(b"/").unwrap_or(path);
            if probe(RepoPath::new(name)?)?.is_some() {
                return Err(Error::unsupported("materialized sparse restore"));
            }
            if opts.ignore_skip {
                if !spec.matches(path, None)? {
                    continue;
                }
                if entry.mode == fori_diff::DIRECTORY {
                    if opts.source.is_none() {
                        return Err(Error::unsupported("restore collapsed directory from index"));
                    }
                    continue;
                }
                if entry.mode == 0o160000 || target.is_some_and(|item| item.mode == 0o160000) {
                    return Err(Error::unsupported("restore skipped submodule"));
                }
            } else {
                // Only a worktree overlay can displace skipped descendants.
                // Check the D/F selection below, together with ordinary entries.
                if target == Some(value(entry))
                    || target.is_none() && !(opts.overlay && opts.staged && opts.work && rules.is_none())
                    || target.is_some() && !spec.matches(path, None)?
                {
                    continue;
                }
                // Replacing a skipped leaf from a tree clears its skip bit. A
                // worktree-only restore must not change the index this way.
                if !opts.staged || index.extension(b"sdir").is_some() || entry.mode == 0o160000 {
                    return Err(Error::unsupported("restore changed skipped entry"));
                }
            }
        }
        if opts.work && cached.is_some_and(|e| e.mode == 0o160000) && source.first_descendant(path)?.is_some() {
            return Err(Error::unsupported("restore over submodule directory"));
        }
        let directory =
            cached.is_some_and(|entry| entry.mode == 0o160000) || target.is_some_and(|item| item.mode == 0o160000);
        if opts.overlay && opts.source.is_some() && target.is_none() {
            if !source.conflicts_with_selection(path, &spec)? {
                continue;
            }
            if !opts.staged {
                return Err(Error::unsupported("worktree overlay across a file/directory change"));
            }
        } else {
            let rules = attrs.as_mut().map(|attrs| attrs.resolve_entry(&spec, path, directory)).transpose()?;
            let selected = if seen.is_empty() {
                spec.matches_entry(path, directory, rules.as_ref())?
            } else {
                spec.match_index(path, directory, rules.as_ref(), &mut seen)?
            };
            // Laying a tree over the worktree, Git looks only at the paths it
            // took from the tree. An excluded one does not count as a match.
            if selected || !opts.overlay || opts.source.is_none() {
                spec.mark_matches_entry(path, directory, rules.as_ref(), &mut checks)?;
            }
            if !selected {
                continue;
            }
        }
        if let Some(rules) = &rules
            && cached.is_none()
        {
            if !(rules.includes(path) || opts.work && opts.staged && opts.overlay && !conflict) {
                return Err(Error::unsupported("restore excluded sparse addition or conflict"));
            }
            if !conflict {
                index.check_sparse_addition(path)?;
            }
        }
        if target.is_some_and(|item| item.id.is_null()) {
            return Err(Error::unsupported("restore null object id"));
        }
        if opts.source.is_none() && !opts.staged {
            if conflict && opts.ignore_unmerged {
                if !opts.quiet {
                    conflicts.push((path, None));
                }
                if opts.stage == 0 {
                    continue;
                }
            }
            // Merge selects stage two as its target, but needs both sides before fetching blobs.
            if opts.merge && conflict && (cached.is_none() || !theirs) {
                conflicts.push((path, Some("does not have all necessary versions")));
                continue;
            }
            if conflict && cached.is_none() && (opts.overlay || opts.stage == 0) {
                let reason = match opts.stage {
                    2 => "does not have our version",
                    3 => "does not have their version",
                    _ => "is unmerged",
                };
                conflicts.push((path, Some(reason)));
                continue;
            }
            target = cached.map(value);
            // A missing side in no-overlay mode removes only the worktree file.
            cached = cached.or(first);
        }
        if conflict
            && opts.staged
            && (target.is_none()
                || opts.work && (opts.source.is_none() || target.is_some_and(|item| item.mode & 0o170000 != 0o100000)))
        {
            return Err(Error::unsupported("restore conflicted index"));
        }
        paths.push(PathState {
            path: RepoPath::new(path)?,
            trees: Trees::One,
            // An intent entry is not a staged empty blob, even when the IDs match.
            index: cached.filter(|e| !(opts.staged && target.is_some() && e.flags.intent_to_add)).map(value),
            target,
            disk: Disk::Missing,
        });
    }
    for ((arg, matched), excluded) in opts.paths.iter().zip(checks).zip(spec.exclusions()) {
        if !matched && !excluded {
            crate::work_path::unmatched(arg)?;
            failed = true;
        }
    }
    // Unmatched pathspecs abort before Git inspects the selected conflicts.
    if failed {
        return Ok(None);
    }
    if !conflicts.is_empty() {
        use std::io::Write;
        let mut stderr = std::io::stderr().lock();
        for (path, reason) in conflicts {
            failed |= reason.is_some();
            let level = if reason.is_some() { "error" } else { "warning" };
            write!(stderr, "{level}: path '")
                .and_then(|()| stderr.write_all(path))
                .and_then(|()| writeln!(stderr, "' {}", reason.unwrap_or("is unmerged")))
                .map_err(crate::output_error)?;
        }
    }
    Ok((!failed).then_some(paths))
}

fn checked_conversion<'a>(
    ctx: &Context<'_>,
    names: impl Iterator<Item = &'a [u8]>,
    changed: fn() -> Error,
) -> Result<fori_repo::Repository> {
    let fresh = crate::sparse_checkout::current_repo(ctx)?;
    let old = &ctx.repo.policies()?.conversion;
    let new = &fresh.policies()?.conversion;
    if old.auto != new.auto
        || old.input != new.input
        || old.crlf != new.crlf
        || ctx.repo.config.raw("core.attributesfile") != fresh.config.raw("core.attributesfile")
    {
        return Err(changed());
    }
    for name in names {
        let a = old.driver(name).ok_or_else(changed)?;
        let b = new.driver(name).ok_or_else(changed)?;
        if a.required != b.required || a.clean != b.clean || a.smudge != b.smudge || a.process != b.process {
            return Err(changed());
        }
    }
    Ok(fresh)
}

pub(super) struct PathRules<H: HashKind> {
    pub(super) incoming: std::collections::HashMap<Vec<u8>, Id<H>>,
    pub(super) endings: Vec<&'static str>,
}

fn path_rules<H: HashKind>(plan: &Plan<'_, H>, queried: &[Vec<u8>]) -> PathRules<H> {
    let mut incoming = std::collections::HashMap::new();
    let mut previous: Option<&[u8]> = None;
    for (path, item) in &plan.files {
        if item.mode & 0o170000 != 0o100000 {
            continue;
        }
        let name = path.as_bytes();
        // An earlier conversion or racy comparison in this directory already loaded its rules.
        if let Some(prefix) = name.strip_suffix(b".gitattributes")
            && (prefix.is_empty() || prefix.ends_with(b"/"))
            && !previous.is_some_and(|p| p.starts_with(prefix))
        {
            let first = queried.partition_point(|p| p.as_slice() < prefix);
            if !queried.get(first).is_some_and(|p| p.starts_with(prefix) && p.as_slice() <= name) {
                incoming.insert(prefix.strip_suffix(b"/").unwrap_or(prefix).to_vec(), item.id);
            }
        }
        previous = Some(name);
    }
    PathRules { incoming, endings: Vec::new() }
}

pub(super) fn check_path_rules<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    base: &crate::stage::Snapshot<H>,
    plan: &Plan<'_, H>,
    prepared: &checkout_index::Prepared<H>,
    rules: &PathRules<H>,
    installed: Option<&Worktree>,
) -> Result<()> {
    let recipes = prepared.recipes();
    let fresh = checked_conversion(ctx, recipes.iter().filter_map(|r| r.1.as_deref()), || {
        Error::invalid("filter settings changed during path checkout")
    })?;
    let config = &fresh.policies()?.conversion;
    // Replay only the layers displaced by this plan. Other layers must reflect peer changes.
    let mut edited = std::collections::HashSet::new();
    if installed.is_some() {
        for (path, change) in &plan.edits {
            if matches!(change, Change::Replace(_))
                && let Some(dir) = checkout_index::attribute_base(path.as_bytes())
                && !rules.incoming.contains_key(dir)
            {
                edited.insert(dir.to_vec());
            }
        }
    }
    let mut cleaner = fori_work::Cleaner::for_path_checkout(
        &fresh,
        &base.index,
        checkout_index::blobs(prepared.store(objects), "expected attribute blob"),
        &rules.incoming,
        installed.map(|tree| (tree, &edited)),
    )?;
    let mut endings = rules.endings.iter();
    for ((path, item), recipe) in plan.files.iter().zip(recipes) {
        if item.mode & 0o170000 != 0o100000 {
            continue;
        }
        let eol = endings.next().ok_or_else(|| Error::invalid("missing checkout attributes"))?;
        let name = path.as_bytes();
        let attrs = cleaner.indexed_attributes(name)?;
        if fori_work::eol_attr(&attrs) != *eol || checkout_index::recipe(&attrs, config)? != *recipe {
            return Err(Error::invalid("attributes changed during path checkout"));
        }
    }
    Ok(())
}

// A later filter or index write may have given a peer time to replace an earlier output.
pub(super) fn output_check<H: HashKind>(
    plan: &Plan<'_, H>,
    retained: &[RepoPath<'_>],
    partial: bool,
) -> impl Fn(&Worktree, &[StatData]) -> Result<()> + use<H> {
    // Publication consumes the index that owns the path slices.
    let mut names = Vec::new();
    let mut checks = Vec::new();
    for (slot, (path, item)) in plan.files.iter().enumerate() {
        if item.mode != 0o160000 {
            names.extend_from_slice(path.as_bytes());
            checks.push((names.len(), Some(slot)));
        }
    }
    for &(path, change) in &plan.edits {
        if !matches!(change, Change::Replace(None)) || retained.binary_search(&path).is_ok() {
            continue;
        }
        // In a file/directory transition the covering output was checked above.
        let name = path.as_bytes();
        if name.iter().enumerate().any(|(i, &byte)| {
            byte == b'/'
                && name
                    .get(..i)
                    .is_some_and(|parent| plan.files.binary_search_by_key(&parent, |(p, _)| p.as_bytes()).is_ok())
        }) {
            continue;
        }
        let mut prefix = name.to_vec();
        prefix.push(b'/');
        let slot = plan.files.partition_point(|(p, _)| p.as_bytes() < prefix.as_slice());
        if !plan.files.get(slot).is_some_and(|(p, _)| p.as_bytes().starts_with(&prefix)) {
            names.extend_from_slice(name);
            checks.push((names.len(), None));
        }
    }
    move |tree, stats| {
        let mut probe = tree.candidates(true);
        let mut outputs = None;
        let mut start = 0;
        for &(end, slot) in &checks {
            let name = &names[start..end];
            start = end;
            if slot.is_some() && tree.superseded(name)? {
                continue;
            }
            let path = RepoPath::new(name)?;
            let current = match probe(path) {
                // A deleted index child may already have been absent behind
                // an untracked file. The blocker is not a checkout output.
                Err(err)
                    if slot.is_none()
                        && matches!(err.reason(), fori_core::Reason::Io { source, .. }
                        if source.kind() == std::io::ErrorKind::NotADirectory
                            || source.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()))
                        && tree.blocker(path)?.is_some() =>
                {
                    None
                }
                other => other?,
            };
            let valid = match slot {
                // An omitted filter response or missing blob left this slot unwritten.
                Some(i) if partial && stats.get(i) == Some(&StatData::default()) => current.is_none(),
                Some(i) => current.is_some_and(|f| f.nlink == 1 && stats.get(i) == Some(&f.stat)),
                None => match current {
                    None => true,
                    Some(file) => {
                        // A removed spelling can now resolve to a just-written output.
                        let aliases = outputs.get_or_insert_with(|| {
                            let mut start = 0;
                            checks
                                .iter()
                                .filter_map(|&(end, slot)| {
                                    let name = &names[start..end];
                                    start = end;
                                    let stat = stats.get(slot?)?;
                                    (*stat != StatData::default()).then_some(((stat.dev, stat.ino), (name, stat)))
                                })
                                .collect::<std::collections::HashMap<_, _>>()
                        });
                        match aliases.get(&(file.stat.dev, file.stat.ino)) {
                            Some(&(alias, stat)) if *stat == file.stat => {
                                tree.same_file(path, RepoPath::new(alias)?)?
                            }
                            _ => false,
                        }
                    }
                },
            };
            if !valid {
                return Err(Error::invalid(format!(
                    "path '{}' changed before checkout publication",
                    String::from_utf8_lossy(name)
                )));
            }
        }
        tree.verify_saved_inputs()
    }
}

fn apply<H: HashKind>(ctx: &Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let policy = crate::effects::index::policy(ctx)?;
    let head = revision::head::<H>(&ctx.repo.layout)?.id;
    let objects = ctx.objects::<H>()?;
    let from = opts.tree_source();
    let path_source = match &opts.pinned {
        Some(pinned) => {
            let decode = |hex: &fori_core::Hex| {
                Id::from_hex(hex.as_bytes()).ok_or_else(|| Error::invalid("invalid checkout tree"))
            };
            Some(PathSource {
                tree: decode(&pinned.tree)?,
                treeish: decode(&pinned.treeish)?,
                reference: pinned.reference.clone(),
            })
        }
        None => from.map(|name| crate::switch::source_tree(ctx, &objects, name, opts.source_kind)).transpose()?,
    };
    let root = path_source.as_ref().map(|s| s.tree);
    let objects = checkout_index::promised(ctx, &objects, || Ok(root.into_iter().collect()))?.unwrap_or(objects);
    let snapshot = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if opts.merge {
        return conflict::recreate(ctx, &opts, snapshot, &objects, head);
    }
    let sparse = ctx.repo.config.boolean("core.sparsecheckout", false)?;
    let trees = Store(&objects).materialize(ctx)?;
    let materialized_rules = if sparse
        && !opts.ignore_skip
        && snapshot.index.has_sparse_directories()
        && crate::sparse_checkout::materialized_directory(ctx, &snapshot)?
        && root.map_or(Ok(true), |id| {
            fori_diff::merge::staged_paths(&trees, id, &snapshot.index).map(|paths| paths.is_empty())
        })? {
        snapshot.sparse_rules(ctx, true)?
    } else {
        None
    };
    let snapshot =
        if materialized_rules.is_some() { crate::sparse_checkout::expand_snapshot(ctx, snapshot)?.0 } else { snapshot };
    let base = &snapshot;
    let mut directories = Vec::new();
    let mut pending = crate::apply::SparseTrees::new(&objects);
    let mut budget = 256usize * 1024 * 1024;
    let whole = ctx.repo.layout.prefix.is_empty() && matches!(opts.paths.as_slice(), [p] if p == "." || p == ":/");
    let rules = base.sparse_rules(ctx, opts.work && opts.overlay && opts.staged)?;
    let mut project = false;
    let source = if base.index.extension(b"sdir").is_some() {
        if !sparse || base.index.conflicts().len() != 0 && !(opts.work && opts.staged && opts.source.is_some()) {
            return Err(Error::unsupported("restore inactive or unmerged sparse index"));
        }
        let mut leaves = Leaves::default();
        let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, &opts.paths)?;
        let prefixes = spec.literal_prefixes();
        let mut matched_dirs = Vec::new();
        let mut cursor = base.index.cursor();
        read_tree::unpack_except(
            &trees,
            root,
            |path, item| {
                // A new excluded sibling needs no expansion. Only project a
                // colliding ancestor, descendant or skipped leaf.
                if whole
                    && !project
                    && let Some(rules) = &rules
                {
                    project = !base.index.directory(path).is_empty()
                        || !rules.includes(path)
                            && matches!(base.index.check_sparse_addition(path), Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(_)));
                }
                leaves.push(path, item);
                Ok(())
            },
            |dir, id| {
                // Prune disjoint subtrees before reading their objects. A
                // literal directory prefix must end at a component boundary.
                let covers = |p: &[u8]| dir.strip_prefix(p).is_some_and(|rest| rest.starts_with(b"/"));
                if prefixes.as_ref().is_some_and(|paths| !paths.iter().any(|p| covers(p) || p.starts_with(dir))) {
                    return Ok(true);
                }
                let Some(entry) = cursor.get(dir, 0)? else { return Ok(false) };
                if opts.ignore_skip && spec.matches(dir, None)? {
                    if entry.id != id {
                        return Err(Error::unsupported("restore changed collapsed directory into worktree"));
                    }
                    // A matching tree satisfies the pathspec without checking out its children.
                    matched_dirs.resize(opts.paths.len(), false);
                    spec.mark_matches(dir, None, &mut matched_dirs)?;
                }
                if entry.id != id {
                    if !whole {
                        if !opts.paths.iter().all(|p| {
                            !p.as_bytes().starts_with(b":") && !p.as_bytes().iter().any(|c| b"*?[\\".contains(c))
                        }) {
                            return Err(Error::unsupported("partial restore of changed sparse directory"));
                        }
                        // Naming only skipped paths does not select them. An
                        // explicit parent, however, replaces the entire row.
                        if !prefixes.as_ref().is_some_and(|paths| {
                            paths.iter().any(|p| covers(p) && p.len().saturating_add(1) < dir.len())
                        }) {
                            return Ok(true);
                        }
                    }
                    if opts.staged {
                        if objects.header(&id)?.0 != ObjectKind::Tree {
                            return Err(Error::corrupt("invalid restore tree"));
                        }
                        let id = if opts.overlay {
                            if !trees.can_skip_subtrees() {
                                return Err(Error::unsupported("sparse overlay with replacements"));
                            }
                            overlay::union(&Store(&objects), &mut pending, entry.id, id, opts.work, 0, &mut budget)?
                        } else {
                            id
                        };
                        if id != entry.id {
                            directories.push((entry.path.to_vec(), id, entry.flags));
                        }
                    }
                }
                Ok(true)
            },
        )?;
        leaves.matched_dirs = matched_dirs;
        leaves
    } else {
        Leaves::read(&trees, root)?
    };
    // Worktree overlays must expose changed leaves. The logical splice keeps
    // destination-only files skipped, while a staged-only union can stay collapsed.
    let (snapshot, source, recollapse) = if let Some(rules) = &rules
        && (project || !directories.is_empty())
    {
        crate::merge::preflight::index(ctx, &base.index)?;
        if !whole && select(ctx, &opts, &base.index, &source, &objects)?.is_none() {
            return Ok(ExitStatus::Failure);
        }
        let (expanded, _) = crate::sparse_checkout::expand_snapshot(ctx, snapshot)?;
        directories.clear();
        (expanded, Leaves::read(&trees, root)?, Some(rules))
    } else {
        (snapshot, source, materialized_rules.as_ref())
    };
    if materialized_rules.is_some() && crate::sparse_checkout::advise_expansion(ctx)? {
        crate::sparse_checkout::expansion_advice(ctx);
    }
    let base = &snapshot;
    let all = !sparse
        && !opts.ignore_skip
        && root.is_none()
        && !opts.staged
        && base.index.conflicts().len() == 0
        && !base.index.is_empty()
        && ctx.repo.layout.prefix.is_empty()
        && matches!(opts.paths.as_slice(), [path] if path == ".");
    let mut paths = if all {
        Vec::new()
    } else {
        let Some(paths) = select(ctx, &opts, &base.index, &source, &objects)? else { return Ok(ExitStatus::Failure) };
        paths
    };
    let mut tree = opts.work.then(|| Worktree::open(ctx.root()?, &ctx.repo.config)).transpose()?;
    let mut nested = if opts.recurse && opts.work {
        use crate::switch::nested::{Batch, Phase};
        let mut batch = Batch::new(ctx, base, Phase::Root, true)?;
        batch.incoming(ctx, &objects, root)?;
        Some(batch)
    } else {
        None
    };
    let mut updates = Updates::for_image(base);
    let mut filters = fori_work::SmudgeFilters::default();
    let mut observed_files = Vec::new();
    let mut retained = Vec::new();
    let mut queried = Vec::new();
    let mut missing = Vec::new();
    if let Some(tree) = &tree {
        let mut cursor = base.index.cursor();
        let mut cleaner = None;
        let mut data = Vec::new();
        let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
        let mut filtered = false;
        let mut disk = |entry: Option<Entry<'_, H>>, file: Option<fori_work::FileStat>| -> Result<Disk> {
            let Some(file) = file else { return Ok(Disk::Missing) };
            let Some(e) = entry else { return Ok(Disk::Modified) };
            // A racy-index writer can clear just the cached size, even
            // for unchanged files. Verify content rather than rewriting and
            // counting an otherwise matching file in a whole-index checkout.
            let comparison = e.stat.compare(e.mode, &file.stat, file.mode, policy, e.id == empty, false);
            let smudged = all
                && comparison == Comparison::DataChanged
                && e.stat.size == 0
                && e.id != empty
                && StatData { size: file.stat.size, ..e.stat }.matches(&file.stat, policy);
            if comparison != Comparison::Clean && !smudged {
                return Ok(Disk::Modified);
            }
            if (smudged || e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds)) && e.mode != 0o160000 {
                data.clear();
                let reader = match &mut cleaner {
                    Some(reader) => reader,
                    None => cleaner.insert(fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| {
                        objects.read(id, buf).map(|_| ())
                    })?),
                };
                if smudged && reader.would_convert(e.path)? {
                    return Ok(Disk::Modified);
                }
                if e.mode & 0o170000 == 0o100000
                    && e.path.split(|&b| b == b'/').any(|part| part <= b".gitattributes".as_slice())
                {
                    queried.push(e.path.to_vec());
                }
                filtered |= reader.read(e.path, &file, &mut data)?.filter_ran;
                if hash_object::<H>(ObjectKind::Blob, &data)? != e.id {
                    return Ok(Disk::Modified);
                }
            }
            Ok(Disk::Clean)
        };
        if all {
            // In an index-wide restore only dirty and missing paths need a
            // plan entry. Scan in parallel without repeating parent opens.
            use fori_work::{Observation, Selection, Untracked};
            fori_work::scan_pages(&ctx.repo, &base.index, Selection::All(Untracked::No), |page| {
                for (slot, observed) in page.tracked() {
                    let entry = base.index.entry(slot)?;
                    if entry.flags.skip_worktree {
                        return Err(Error::unsupported("restore skip-worktree"));
                    }
                    if entry.mode == 0o160000 {
                        if let Some(batch) = &mut nested {
                            batch.record(ctx, entry.path, Some(value(entry)), Some(value(entry)))?;
                        }
                        if matches!(observed, Observation::Present(f) if f.mode & 0o170000 == 0o040000) {
                            continue;
                        }
                    }
                    let file = match observed {
                        Observation::Missing => None,
                        Observation::Present(f) => Some(f),
                    };
                    let state = disk(Some(entry), file)?;
                    if state != Disk::Clean {
                        let path = RepoPath::new(entry.path)?;
                        if let Some(file) = file {
                            if file.mode & 0o170000 == 0o040000 && !tree.vacant_after(path, |_| false)? {
                                return Err(Error::unsupported(
                                    "restore over a populated directory replacing a tracked file",
                                ));
                            }
                            observed_files.push((path, file));
                        } else if entry.mode != 0o160000 {
                            missing.push(path);
                        }
                        let item = Some(value(entry));
                        paths.push(PathState { path, trees: Trees::One, index: item, target: item, disk: state });
                    }
                }
                Ok(())
            })?;
        } else {
            for pos in 0..paths.len() {
                let (earlier, rest) = paths.split_at_mut(pos);
                let state = rest.first_mut().ok_or_else(|| Error::invalid("restore path"))?;
                let entry = cursor.get(state.path.as_bytes(), 0)?;
                let file = if crate::switch::below_removal(state.path.as_bytes(), earlier) {
                    None
                } else {
                    let actual = tree.stat(state.path)?;
                    if let Some(file) = actual {
                        observed_files.push((state.path, file));
                    } else if state.target.is_some_and(|item| item.mode != 0o160000) {
                        missing.push(state.path);
                    }
                    actual
                };
                if opts.ignore_skip && file.is_some() && entry.is_none_or(|e| e.flags.skip_worktree) {
                    return Err(Error::unsupported("obstructed skip-worktree restore"));
                }
                if file.is_some()
                    && entry.is_none()
                    && rules.as_ref().is_some_and(|r| !r.includes(state.path.as_bytes()))
                {
                    return Err(Error::unsupported("obstructed excluded overlay"));
                }
                let gitlink = state.target.is_some_and(|item| item.mode == 0o160000);
                let old_link = entry.is_some_and(|e| e.mode == 0o160000);
                if let Some(batch) = &mut nested
                    && (gitlink || old_link)
                {
                    batch.record(ctx, state.path.as_bytes(), entry.map(value), state.target)?;
                }
                let directory = file.is_some_and(|f| f.mode & 0o170000 == 0o040000);
                state.disk = if directory && gitlink {
                    // A populated gitlink is left in place unless its target changes.
                    if state.index == state.target { Disk::Clean } else { Disk::Missing }
                } else if directory
                    && state.target.is_some()
                    && (entry.is_some() || opts.overlay && !opts.staged)
                    && !old_link
                    && !tree.vacant_after(state.path, |_| false)?
                {
                    return Err(Error::unsupported("restore over a populated directory replacing a tracked file"));
                } else if old_link && directory && !tree.vacant_after(state.path, |_| false)? {
                    if state.target.is_some() {
                        return Err(Error::unsupported("restore over populated submodule"));
                    }
                    if nested.is_none() && !opts.reverse_stash {
                        retained.push(state.path);
                    }
                    Disk::Missing
                } else {
                    let checked = disk(entry, file)?;
                    // A sparse source checkout can otherwise hash each unchanged racy file twice.
                    if sparse
                        && opts.staged
                        && checked == Disk::Clean
                        && state.index == state.target
                        && entry.is_some_and(|e| {
                            e.mode != 0o160000 && e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds)
                        })
                        && let Some(slot) = cursor.position().checked_sub(1).and_then(|i| base.index.slot(i))
                    {
                        updates.compared(slot);
                    }
                    checked
                };
            }
        }
        updates.filter_ran = filtered;
        if let Some(cleaner) = cleaner {
            filters = cleaner.into_smudge_filters();
        }
    }
    if opts.changed_only {
        paths.retain(|state| state.index != state.target);
    }
    let mode = if opts.work { Mode::Discard } else { Mode::IndexOnly };
    let Decision::Ready(mut plan) = plan(paths, mode)? else { return Err(Error::invalid("restore refused")) };
    plan.expect_removals(observed_files)?;
    if opts.staged || opts.stage != 0 {
        crate::effects::index::check_checkout(ctx, &plan)?;
    }
    if !plan.files.is_empty() {
        // Resolve checkout bytes without replacing the logical IDs in index edits.
        for (_, item) in &mut plan.files {
            if item.mode != 0o160000 {
                item.id = trees.resolve(item.id)?;
            }
        }
    }
    let summary = if opts.count {
        let source = if let Some(id) = root {
            let hex = id.hex();
            String::from_utf8_lossy(revision::abbreviated(
                &objects,
                id,
                &hex,
                revision::minimum(&ctx.repo.config, &objects)?,
            )?)
            .into_owned()
        } else {
            "the index".to_owned()
        };
        Some(source)
    } else {
        None
    };
    let report = |n: usize| -> Result<()> {
        use std::io::Write;
        if let Some(source) = &summary {
            writeln!(std::io::stderr().lock(), "Updated {n} path{} from {source}", if n == 1 { "" } else { "s" })
                .map_err(crate::output_error)?;
        }
        Ok(())
    };
    let mut cleanup = None;
    let mut check = None;
    let mut rules_check = Ok(());
    let (lock, stats, status, updated) = if let Some(tree) = &mut tree {
        let local = nested.is_none() && !opts.reverse_stash && can_save_inputs(&plan);
        let guarded = local || nested.is_none() && !opts.reverse_stash && plan.removals.is_empty();
        let mut inputs = path_rules(&plan, &queried);
        let rules = if guarded {
            checkout_index::Rules::Paths(&inputs.incoming, &mut inputs.endings)
        } else {
            checkout_index::Rules::Indexed
        };
        let mut prepared = checkout_index::prepare_planned(ctx, &objects, base, root, &plan, rules)?;
        if let Some(source) = path_source {
            prepared.source = Some(source.treeish);
            prepared.reference = source.reference;
        }
        updates.filter_ran |= prepared.has_filters();
        if nested.is_some() {
            if prepared.has_filters() {
                return Err(Error::unsupported("recursive restore filters"));
            }
            prepared.check_blobs(&objects, &plan)?;
        }
        if opts.staged || root.is_none() {
            checkout_index::preflight_index(ctx, &objects, base, &plan)?;
        }
        let lock = LockedIndex::reserve(ctx, base)?;
        if let Some(verify) = opts.verify_stash {
            verify(ctx)?;
        }
        if !plan.removals.is_empty() {
            tree.verify_absent(&missing)?;
        }
        if let Some(batch) = &mut nested {
            batch.apply(ctx, false)?;
        }
        for path in &retained {
            use std::io::Write;
            let mut err = std::io::stderr().lock();
            err.write_all(b"warning: unable to rmdir '")
                .and_then(|()| err.write_all(path.as_bytes()))
                .and_then(|()| err.write_all(b"': Directory not empty\n"))
                .map_err(crate::output_error)?;
        }
        if !inputs.endings.is_empty() {
            check_path_rules(ctx, &objects, base, &plan, &prepared, &inputs, None)?;
        }
        if local {
            save_inputs(ctx, tree, &plan)?;
        }
        if guarded {
            prepared.remember_outputs();
        }
        if opts.staged || root.is_none() || local || plan.removals.is_empty() {
            cleanup = Some(prepared.cleanup_paths(base, &plan, false, None, guarded));
        }
        let (stats, status, updated) =
            checkout_index::materialize_paths(ctx, &objects, &prepared, tree, &plan, Some(&mut filters)).inspect_err(
                |_| {
                    tree.restore_unopened();
                    if let Err(error) = tree.release_inputs(false) {
                        eprintln!("error: {error}");
                    }
                },
            )?;
        let partial = status != ExitStatus::Success;
        if !inputs.endings.is_empty() {
            // Route late failures through the same original-index proof as publication errors.
            rules_check = check_path_rules(ctx, &objects, base, &plan, &prepared, &inputs, Some(tree));
        }
        if guarded {
            check = Some(output_check(&plan, &retained, partial));
        }
        if partial && (opts.staged || opts.stage != 0 || nested.is_some()) {
            // This partial batch has no publication callback. Verify before returning its count.
            if let Some(verify) = check.take() {
                rules_check = rules_check.and_then(|()| verify(tree, &stats));
            }
            if rules_check.is_ok() {
                tree.restore_unopened();
                if let Err(error) = tree.release_inputs(false) {
                    eprintln!("error: {error}");
                }
                report(updated)?;
                return Ok(status);
            }
        }
        if let Some(batch) = &mut nested {
            batch.apply(ctx, true)?;
        }
        (lock, stats, status, updated)
    } else {
        let lock = LockedIndex::reserve(ctx, base)?;
        if ctx.repo.config.raw("core.fsmonitor").is_some() {
            // A staged-only restore consumes invalidations but certifies no worktree paths.
            crate::monitor::query(&ctx.repo, base)?.apply(
                &ctx.repo,
                base,
                &fori_work::Scan::default(),
                crate::monitor::Pass::Refresh,
                &mut updates,
            )?;
            if !base.unchanged(&ctx.repo.layout.index_file) {
                return Err(Error::invalid(crate::effects::index::STALE_PLAN));
            }
        }
        (lock, Vec::new(), ExitStatus::Success, 0)
    };
    let publish = opts.staged || root.is_none();
    let union = opts.overlay && !directories.is_empty();
    let edits = (|| {
        rules_check?;
        if !publish {
            return Ok(());
        }
        updates.force_write = true;
        for (path, id, flags) in directories {
            updates.push(&path, Action::Stage(0, id, fori_diff::DIRECTORY, StatData::default(), flags));
        }
        let mut written = stats.iter().copied();
        let mut cursor = base.index.cursor();
        for (path, change) in plan.edits {
            let action = match change {
                Change::Replace(None) if !opts.staged => continue,
                Change::Replace(None) => Action::Remove,
                Change::Replace(Some(item)) => {
                    let stat = if opts.work {
                        written.next().ok_or_else(|| Error::invalid("missing checkout stat"))?
                    } else {
                        StatData::default()
                    };
                    // Missing blobs and omitted filter responses leave their slots unwritten.
                    if status != ExitStatus::Success && stat == StatData::default() {
                        continue;
                    }
                    // Checking out the same source entry onto a dirty file
                    // changes only its stat, not TREE or resolve-undo. Stash
                    // reverses an indexed patch, invalidating its ancestors.
                    if !opts.reverse_stash
                        && opts.staged
                        && opts.work
                        && cursor
                            .get(path.as_bytes(), 0)?
                            .is_some_and(|e| value(e) == item && e.flags == Default::default())
                    {
                        Action::Refresh(stat)
                    } else if opts.staged {
                        Action::Stage(0, item.id, item.mode, stat, Default::default())
                    } else if opts.stage != 0
                        && let Some(entry) = cursor.get(path.as_bytes(), opts.stage)?
                    {
                        Action::Stage(entry.stage, entry.id, entry.mode, stat, entry.flags)
                    } else {
                        Action::Refresh(stat)
                    }
                }
                _ => return Err(Error::invalid("invalid restore plan")),
            };
            updates.push(path.as_bytes(), action);
        }
        Ok(())
    })();
    let verify = || {
        if let Some(tree) = &tree {
            if let Some(check) = check {
                check(tree, &stats)?;
            }
            // Restore skipped originals only after verifying their empty output slots.
            if status != ExitStatus::Success {
                tree.restore_unopened();
            }
        }
        Ok(())
    };
    let result = (|| {
        edits?;
        if !publish {
            // Worktree-only checkout still owns an index reservation.
            verify()?;
            return lock.release_submodule();
        }
        let payload = if union {
            let image = updates.project(ctx, &snapshot)?;
            let plan = image.splice(&[], &Default::default())?.discard_tree();
            Some(fori_diff::trees_for_splice(&pending, &plan)?.1)
        } else {
            None
        };
        let mut checked = lock.bind(snapshot)?.check_with_filters(ctx, updates, Some(filters))?;
        if let Some(rules) = recollapse {
            checked.recollapse(ctx, rules)?;
            checked.publish_after(ctx, verify)
        } else if let Some(payload) = payload {
            checked.prime(ctx, &payload)?;
            checked.publish_after(ctx, || {
                verify()?;
                pending.commit()
            })
        } else {
            checked.publish_after(ctx, verify)
        }
    })()
    .inspect_err(|_| {
        if let (Some(cleanup), Some(tree)) = (cleanup, &tree) {
            cleanup(ctx, tree, &stats);
        }
    });
    if let Some(tree) = &mut tree {
        finish_inputs(tree, publish, result)?;
    } else {
        result?;
    }
    // A failed index publication can roll back every output.
    report(updated)?;
    let hook = if opts.unhooked {
        ExitStatus::Success
    } else {
        crate::switch::post_checkout(ctx, head, head.unwrap_or_else(Id::null), false)?
    };
    Ok(if status == ExitStatus::Success { hook } else { status })
}
