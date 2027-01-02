//! Collect before locking (Git builtin/commit.c:1628). A stale optional refresh is discarded,
//! never recomputed: a filter may already have observed the first scan.
mod columns;
pub(crate) mod long;
mod progress;
mod renames;
pub(crate) mod submodules;
use crate::{
    Context, ExitStatus, advice, output_error, revision,
    stage::{self, Snapshot},
    working::{self, Action, Updates},
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_diff::{Item, quote_path};
use fori_index::Comparison;
use fori_work::{Cleaner, Ignored, Untracked, scan};
use std::{ffi::OsString, io::Write, ops::Range, os::unix::ffi::OsStrExt};
use submodules::Ignore;

struct Options {
    progress: progress::Progress,
    short_submodules: bool,
    v2: bool,
    long: bool,
    hints: bool,
    ignored: Option<Ignored>,
    ignore: Option<Ignore>,
    preview: bool,
    draft: bool,
    stash_refresh: bool,
    removing_worktree: bool,
    amend: bool,
    paths: Option<fori_repo::Pathspec>,
    included: Option<fori_repo::Pathspec>,
    stage_all: bool,
    verbose: u8,
    colours: crate::colour::Palette,
    columns: columns::Columns,
    nul: bool,
    branch: bool,
    ahead_behind: bool,
    stash: bool,
    prefix: Vec<u8>,
    untracked: Untracked,
    quote: bool,
    renames: renames::Renames,
}

fn untracked(value: &[u8]) -> Result<Untracked> {
    match value {
        b"normal" => Ok(Untracked::Normal),
        b"all" => Ok(Untracked::All),
        _ => match fori_repo::config_boolean(Some(value)) {
            Ok(false) => Ok(Untracked::No),
            Ok(true) => Ok(Untracked::Normal),
            Err(_) => Err(Error::invalid(format!("Invalid untracked files mode '{}'", String::from_utf8_lossy(value)))),
        },
    }
}

enum Layout {
    Default,
    Long,
    Short,
    V1,
    V2,
}

enum Report<'a> {
    Status,
    WorktreeRemoval,
    Preview,
    EmptyInclude(&'a [OsString]),
    Stash,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    report(ctx, args, Report::Status, false, false, None, None)
}

pub(crate) fn for_removal(ctx: &mut Context<'_>) -> Result<ExitStatus> {
    let args = ["--porcelain".into(), "--ignore-submodules=none".into()];
    report(ctx, &args, Report::WorktreeRemoval, false, false, None, None)
}

/// `stash apply` writes the current tree even if the merge is refused.
/// Refresh skip bits and that tree together, retaining normal status output.
pub(super) fn stash_refresh(ctx: &mut Context<'_>) -> Result<ExitStatus> {
    report(ctx, &[], Report::Stash, false, false, None, None)
}

pub(super) fn preview(ctx: &mut Context<'_>, args: &[OsString], all: bool, amend: bool) -> Result<ExitStatus> {
    report(ctx, args, Report::Preview, all, amend, None, None)
}

pub(super) fn partial_preview(
    ctx: &mut Context<'_>,
    args: &[OsString],
    paths: &[OsString],
    include: bool,
) -> Result<ExitStatus> {
    report(ctx, args, Report::Preview, false, false, None, Some((paths, include)))
}

pub(super) fn empty_commit(ctx: &mut Context<'_>, args: &[OsString], included: Option<&[OsString]>) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mode = included.map_or(Report::Preview, Report::EmptyInclude);
    report(ctx, args, mode, false, false, Some((&mut output, true)), None)?;
    Ok(output)
}

pub(super) fn draft(
    ctx: &mut Context<'_>,
    args: &[OsString],
    all: bool,
    amend: bool,
    prefix: &[u8],
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut comments = long::Comments { out: &mut output, prefix: prefix.to_vec(), start: true };
    report(ctx, args, Report::Preview, all, amend, Some((&mut comments, false)), None)?;
    Ok(output)
}

fn report(
    ctx: &mut Context<'_>,
    args: &[OsString],
    mode: Report<'_>,
    stage_all: bool,
    amend: bool,
    capture: Option<(&mut dyn std::io::Write, bool)>,
    partial: Option<(&[OsString], bool)>,
) -> Result<ExitStatus> {
    if matches!(mode, Report::Status | Report::WorktreeRemoval)
        && ctx.repo.layout.common_dir.join("info/grafts").is_file()
    {
        crate::ranges::graft_advice(ctx)?;
    }
    let hints = capture.as_ref().is_none_or(|(_, hints)| *hints);
    let draft = capture.map(|(output, _)| output);
    let preview = matches!(mode, Report::Preview | Report::EmptyInclude(_));
    let include_paths = match mode {
        Report::EmptyInclude(paths) => Some(paths),
        _ => partial.filter(|(_, include)| *include).map(|(paths, _)| paths),
    };
    // Git validates each occurrence before applying command-line overrides.
    let boolean = |key: &str, default| {
        ctx.repo.config.all(key).try_fold(default, |_, value| {
            fori_repo::config_boolean(value).map_err(|_| {
                let raw = String::from_utf8_lossy(value.unwrap_or_default());
                Error::invalid(format!("bad boolean config value '{raw}' for '{key}'"))
            })
        })
    };
    let configured_short = boolean("status.short", false)? && !preview;
    let configured_branch = boolean("status.branch", false)?;
    let configured_ahead = boolean("status.aheadbehind", true)?;
    let relative = boolean("status.relativepaths", true)?;
    let mut opts = Options {
        preview,
        draft: draft.is_some() && !hints,
        stash_refresh: matches!(mode, Report::Stash),
        removing_worktree: matches!(mode, Report::WorktreeRemoval),
        amend,
        paths: None,
        included: include_paths.map(|paths| ctx.repo.config.pathspec(&ctx.repo.layout.prefix, paths)).transpose()?,
        stage_all,
        verbose: 0,
        progress: Default::default(),
        short_submodules: false,
        v2: false,
        long: false,
        hints: true,
        ignored: None,
        ignore: None,
        colours: Default::default(),
        columns: Default::default(),
        nul: false,
        branch: false,
        ahead_behind: true,
        stash: boolean("status.showstash", false)?,
        prefix: Vec::new(),
        untracked: ctx
            .repo
            .config
            .all("status.showuntrackedfiles")
            .try_fold(Untracked::Normal, |_, value| untracked(value.unwrap_or(b"normal")))?,
        quote: ctx.repo.config.boolean("core.quotepath", true)?,
        renames: renames::Renames::configured(&ctx.repo.config)?,
    };
    for key in ["column.ui", "column.status"] {
        if let Some(value) = ctx.repo.config.get(key) {
            opts.columns.parse(value, false)?;
        }
    }
    let mut layout = None;
    let mut rename_score = None;
    let mut untracked_mode = None;
    let mut ignored = None;
    let mut ignore = None;
    let mut branch = None;
    let mut ahead_behind = None;
    let mut paths = Vec::new();
    let mut literal = false;
    const LONG: &[&[u8]] = &[
        b"--short",
        b"--long",
        b"--porcelain",
        b"--null",
        b"--verbose",
        b"--ignored",
        b"--column",
        b"--show-stash",
        b"--ahead-behind",
        b"--renames",
        b"--find-renames",
        b"--branch",
        b"--untracked-files",
        b"--ignore-submodules",
    ];
    for arg in args {
        let raw = arg.as_bytes();
        let (word, value) = if literal { (raw, None) } else { crate::options::long_spelling(raw, LONG)? };
        match word {
            word if word.starts_with(b"/") => {
                let path = std::path::Path::new(arg)
                    .strip_prefix(ctx.root()?)
                    .map_err(|_| Error::invalid("path outside repository"))?;
                let mut spec = OsString::from(":(top)");
                spec.push(path);
                paths.push(spec);
            }
            word if literal || !word.starts_with(b"-") || word == b"-" => paths.push(arg.clone()),
            b"--" | b"--end-of-options" => literal = true,
            b"--porcelain" => {
                layout = Some(match value {
                    None | Some(b"v1" | b"1") => Layout::V1,
                    Some(b"v2" | b"2") => Layout::V2,
                    Some(v) => {
                        return Err(Error::invalid(format!(
                            "unsupported porcelain version '{}'",
                            String::from_utf8_lossy(v)
                        )));
                    }
                });
            }
            flag if value.is_some()
                && LONG.contains(&flag)
                && !matches!(
                    flag,
                    b"--ignored" | b"--column" | b"--find-renames" | b"--untracked-files" | b"--ignore-submodules"
                ) =>
            {
                return crate::options::no_value(flag.strip_prefix(b"--").unwrap_or(flag), true);
            }
            b"--short" => layout = Some(Layout::Short),
            b"--long" => layout = Some(Layout::Long),
            b"--no-short" | b"--no-long" | b"--no-porcelain" => layout = Some(Layout::Default),
            b"--null" => opts.nul = true,
            b"--no-null" => opts.nul = false,
            b"--verbose" => opts.verbose = opts.verbose.saturating_add(1),
            b"--no-verbose" => opts.verbose = 0,
            b"--ignored" => ignored = Some(value.unwrap_or(b"traditional")),
            b"--no-ignored" => ignored = None,
            b"--column" => opts.columns.parse(value.unwrap_or(b"always"), true)?,
            b"--no-column" => opts.columns.parse(b"never", true)?,
            b"--show-stash" => opts.stash = true,
            b"--no-show-stash" => opts.stash = false,
            b"--ahead-behind" => ahead_behind = Some(true),
            b"--no-ahead-behind" => ahead_behind = Some(false),
            b"--no-renames" => opts.renames.mode = crate::diff_tree::options::Detection::Off,
            b"--renames" => opts.renames.mode = crate::diff_tree::options::Detection::Renames,
            b"--find-renames" => rename_score = Some(value.unwrap_or_default()),
            b"--branch" => branch = Some(true),
            b"--no-branch" => branch = Some(false),
            b"--untracked-files" => untracked_mode = Some(value.unwrap_or(b"all")),
            b"--no-untracked-files" => untracked_mode = None,
            b"--ignore-submodules" => ignore = Some(value.unwrap_or(b"all")),
            b"--no-ignore-submodules" => ignore = None,
            [b'-', flags @ ..] if !flags.starts_with(b"-") => {
                for (i, flag) in flags.iter().enumerate() {
                    let rest = &flags[i + 1..];
                    match flag {
                        b's' => layout = Some(Layout::Short),
                        b'b' => branch = Some(true),
                        b'z' => opts.nul = true,
                        b'v' => opts.verbose = opts.verbose.saturating_add(1),
                        b'u' => {
                            untracked_mode = Some(if rest.is_empty() { b"all" } else { rest });
                            break;
                        }
                        b'M' => {
                            rename_score = Some(rest);
                            break;
                        }
                        _ => return Err(Error::unsupported("status option")),
                    }
                }
            }
            _ => return Err(Error::unsupported("status option")),
        }
    }
    // An explicit negation cancels status.short, but unlike --long it still permits -z.
    let layout = match layout {
        Some(Layout::Long) if opts.nul => {
            return Err(Error::invalid("options '--long' and '-z' cannot be used together"));
        }
        None | Some(Layout::Default) if opts.nul => Layout::V1,
        None if configured_short => Layout::Short,
        other => other.unwrap_or(Layout::Default),
    };
    let porcelain = matches!(layout, Layout::V1 | Layout::V2);
    opts.v2 = matches!(layout, Layout::V2);
    opts.long = matches!(layout, Layout::Long | Layout::Default);
    opts.short_submodules = matches!(layout, Layout::Short);
    if let Some(value) = untracked_mode {
        opts.untracked = untracked(value)?;
    }
    opts.ignored = match ignored {
        None | Some(b"no") => None,
        Some(b"traditional") => Some(Ignored::Traditional),
        Some(b"matching") if opts.untracked == Untracked::No => {
            return Err(Error::invalid("Unsupported combination of ignored and untracked-files arguments"));
        }
        Some(b"matching") => Some(Ignored::Matching),
        Some(mode) => return Err(Error::invalid(format!("Invalid ignored mode '{}'", String::from_utf8_lossy(mode)))),
    };
    if let Some(value) = ignore {
        opts.ignore = Some(Ignore::parse(value).map_err(|_| {
            Error::invalid(format!("bad --ignore-submodules argument: {}", String::from_utf8_lossy(value)))
        })?);
    }
    // Git applies -M after --[no-]renames without downgrading copy detection.
    if let Some(score) = rename_score {
        if opts.renames.mode == crate::diff_tree::options::Detection::Off {
            opts.renames.mode = crate::diff_tree::options::Detection::Renames;
        }
        opts.renames.minimum = renames::score(score.strip_prefix(b"=").unwrap_or(score));
    }
    if !paths.is_empty() {
        let paths = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, &paths)?;
        if paths.needs_attributes()
            && (preview
                || opts.verbose != 0
                || ctx.repo.config.boolean("core.sparsecheckout", false)?
                || std::env::var_os("GIT_ATTR_SOURCE").is_some()
                || ctx.repo.config.raw("attr.tree").is_some())
        {
            return Err(Error::unsupported("attribute pathspec outside ordinary status"));
        }
        opts.paths = Some(paths);
    }
    opts.branch = branch.unwrap_or(!porcelain && !opts.nul && configured_branch);
    opts.ahead_behind = ahead_behind.unwrap_or(porcelain || opts.nul || configured_ahead);
    opts.hints = hints && advice(&ctx.repo.config, "advice.statushints")?;
    if opts.long {
        opts.progress = progress::Progress::detect(ctx)?;
    }
    if draft.is_none() && !porcelain {
        opts.colours = ctx.colour("status")?;
    }
    if !opts.nul && (opts.v2 || !porcelain) && relative {
        opts.prefix.clone_from(&ctx.repo.layout.prefix);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => collect::<Sha1>(ctx, &opts, draft, partial),
        Format::Sha256 => collect::<Sha256>(ctx, &opts, draft, partial),
    }
}

struct Record<H: HashKind> {
    name: Range<usize>,
    x: u8,
    y: u8,
    head: Item<H>,
    index: Item<H>,
    disk: u32,
    stages: Option<[Item<H>; 3]>,
    rename: Option<(Range<usize>, u8, u16)>,
    sub: [u8; 4],
}

pub(super) fn sparse_heading<H: HashKind>(
    base: &Snapshot<H>,
    observed: &fori_work::Scan,
    collapsing: bool,
) -> Result<String> {
    if collapsing || base.index.extension(b"sdir").is_some() {
        return Ok("You are in a sparse checkout.".into());
    }
    // Git wt-status.c truncates the *missing* percentage.
    let mut skipped = 0u64;
    let mut cursor = base.index.cursor();
    while let Some(entry) = cursor.advance()? {
        let present = observed.tracked.get(cursor.position().saturating_sub(1)).is_some_and(Option::is_some);
        skipped += u64::from(entry.flags.skip_worktree && !present);
    }
    let percent = 100 - skipped.saturating_mul(100) / (base.index.len() as u64);
    Ok(format!("You are in a sparse checkout with {percent}% of tracked files present."))
}

fn path_filter<'a, H: HashKind>(
    ctx: &'a Context<'_>,
    base: &'a Snapshot<H>,
    store: &'a fori_odb::ObjectStore<H>,
    paths: Option<&'a fori_repo::Pathspec>,
) -> Result<impl FnMut(&[u8], bool, bool) -> Result<bool> + 'a> {
    let mut source = paths
        .filter(|s| s.needs_attributes())
        .map(|_| {
            crate::check_attr::PathAttributes::new(&ctx.repo, &ctx.overrides, &base.index, move |id, data| {
                crate::merge::read_blob(store, *id, data)
            })
        })
        .transpose()?;
    Ok(move |path: &[u8], untracked: bool, gitlink: bool| {
        let Some(spec) = paths else { return Ok(true) };
        if untracked
            && let Some(source) = &mut source
            && !source.reachable(spec, path)?
        {
            return Ok(false);
        }
        let attrs = source.as_mut().map(|s| s.resolve_entry(spec, path, gitlink)).transpose()?;
        spec.matches_entry(path, gitlink, attrs.as_ref())
    })
}

fn collect<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &Options,
    draft: Option<&mut dyn std::io::Write>,
    partial: Option<(&[OsString], bool)>,
) -> Result<ExitStatus> {
    if ctx.repo.layout.worktree.is_none()
        && ctx.repo.config.raw("core.worktree").is_some()
        && ctx.repo.config.boolean("core.bare", false)?
    {
        eprintln!("warning: core.bare and core.worktree do not make sense");
    }
    ctx.root()?;
    let layout = &ctx.repo.layout;
    let mut base = Snapshot::<H>::read_for_scan(&layout.index_file)?;
    if opts.removing_worktree {
        crate::worktree::check_gitlinks(ctx.root()?, &base.index, false)?;
    }
    let mut expanded = false;
    let mut sparse_rules = None;
    let mut collapsed = false;
    // An empty commit still reports the worktree, but does not publish its status index.
    if draft.is_some()
        && base.index.has_sparse_directories()
        && crate::sparse_checkout::materialized_directory(ctx, &base)?
    {
        base = crate::sparse_checkout::expand_snapshot(ctx, base)?.0;
    }
    if draft.is_none()
        && !opts.preview
        && !base.index.is_empty()
        && ctx.repo.config.boolean("core.sparsecheckout", false)?
        && ctx.repo.config.boolean("core.sparsecheckoutcone", false)?
    {
        let sparse = base.index.extension(b"sdir").is_some();
        let requested = ctx.repo.config.boolean("index.sparse", false)?;
        if sparse && requested {
            collapsed = base.index.has_sparse_directories() && !opts.stash_refresh;
        } else if sparse {
            (base, expanded) = crate::sparse_checkout::expand_snapshot(ctx, base)?;
        } else if !sparse && requested && base.index.shared_base().is_none() && base.index.conflicts().len() == 0 {
            base.index.sparse_writer(true)?;
            sparse_rules = crate::sparse_checkout::Rules::open(ctx)?;
        }
    }
    let prepare_commit = (opts.preview || opts.stash_refresh) && draft.is_none();
    if prepare_commit {
        crate::effects::index::check_write_config(ctx)?;
        if base.index.extension(b"sdir").is_some() {
            return Err(Error::unsupported("commit preview with sparse index"));
        }
        if !base.index.racy().is_empty() {
            let mut cleaner = Cleaner::new(&ctx.repo, &base.index)?;
            working::preflight_observed(&base, &mut cleaner)?;
        }
    }
    // Commit previews and sparse refresh can write trees. Restrict optional
    // MIDX recovery to a display that cannot publish even an index refresh.
    let display_only = !ctx.optional_locks
        && !opts.removing_worktree
        && !opts.preview
        && draft.is_none()
        && partial.is_none()
        && ctx.repo.config.raw("core.sparsecheckout").is_none();
    let store = if display_only { ctx.display_objects()? } else { ctx.objects()? };
    let selection = if let Some((paths, include)) = partial {
        if opts.verbose != 0
            || opts.v2
            || base.index.shared_base().is_some()
            || ctx.repo.config.raw("core.fsmonitor").is_some()
        {
            return Err(Error::unsupported("partial preview with verbose diff, object IDs, split index or monitor"));
        }
        let head = revision::head::<H>(layout)?.id;
        let Some(plan) = crate::commit::Selection::new(ctx, &store, base, head, paths, include)? else {
            return Ok(ExitStatus::Failure);
        };
        base = plan.projected(ctx)?;
        Some(plan)
    } else {
        None
    };
    crate::effects::index::skip_hash(&ctx.repo.config)?;
    let mut watch = crate::monitor::query(&ctx.repo, &base)?;
    let had_monitor = base.index.monitor().is_some();
    let mut temporary = false;
    watch.reuse &= opts.ignored.is_none() && opts.paths.is_none();
    let partial_watch = !opts.preview
        && !opts.stash_refresh
        && !opts.removing_worktree
        && opts.ignored.is_none()
        && opts.paths.is_none();
    let requested =
        if opts.paths.is_some() && opts.untracked == Untracked::Normal { Untracked::All } else { opts.untracked };
    let timed = opts.long && opts.untracked != Untracked::No && advice(&ctx.repo.config, "advice.statusuoption")?;
    let started = timed.then(std::time::Instant::now);
    let prefixes =
        opts.paths.as_ref().filter(|p| !p.needs_attributes()).and_then(|p| p.literal_prefixes()).unwrap_or_default();
    let status_scan = |base: &Snapshot<H>| {
        if !opts.preview && !opts.stash_refresh && opts.ignored.is_none() && !opts.removing_worktree {
            let scope = fori_work::ScanScope::new(&ctx.repo, &base.index, &prefixes)?;
            if scope.active() {
                let observations = fori_work::scan_scoped(&ctx.repo, &base.index, requested, scope)?;
                return Ok((observations, fori_work::CacheUpdate::Keep));
            }
        }
        fori_work::CacheUpdate::scan_status(
            &ctx.repo,
            &base.index,
            requested,
            base.timestamp(),
            opts.ignored.is_some(),
            &|id, data| crate::merge::read_blob(&store, id, data),
        )
    };
    let monitored = watch.active;
    let mut elapsed = 0;
    let mut dirty = Vec::new();
    let (mut observed, mut updates) = if watch.reuse {
        (fori_work::Scan::default(), Updates::for_image(&base))
    } else {
        let physical = if collapsed && watch.sparse_event && base.index.prepare_sparse_scan() {
            None
        } else {
            let scan = if watch.active {
                watch
                    .scan_incremental(&ctx.repo, &base, requested, partial_watch)
                    .map(|s| (s, fori_work::CacheUpdate::Keep))
            } else {
                status_scan(&base)
            };
            match scan {
                Err(err)
                    if collapsed
                        && matches!(err.reason(), fori_core::Reason::Unsupported(s) if s == fori_work::MATERIALIZED_SPARSE_DIRECTORY)
                        && crate::sparse_checkout::materialized_directory(ctx, &base)?
                        && base.index.prepare_sparse_scan() =>
                {
                    None
                }
                other => Some(other?),
            }
        };
        let (mut observed, cache) = if let Some(pair) = physical {
            pair
        } else {
            // Retry only the listing. Neither monitor slots nor cache entries
            // survive expansion, and the hook must not be run a second time.
            (base, temporary) = crate::sparse_checkout::expand_snapshot(ctx, base)?;
            sparse_rules = crate::sparse_checkout::Rules::open(ctx)?;
            watch = crate::monitor::Observation::default();
            (scan(&ctx.repo, &base.index, requested)?, fori_work::CacheUpdate::Keep)
        };
        if let Some(start) = started {
            elapsed = start.elapsed().as_millis();
        }
        // Git leaves intentionally populated skip-worktree entries skipped.
        // They are tracked for listing, but neither refreshed nor counted as present.
        if ctx.repo.config.boolean("core.sparsecheckout", false)?
            && ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?
        {
            for (slot, file) in base.index.slots().zip(&mut observed.tracked) {
                if file.is_some() && base.index.entry(slot)?.flags.skip_worktree {
                    *file = None;
                }
            }
        }
        let (_, mut updates) = refresh_after(
            ctx,
            &base,
            &store,
            &observed,
            Some(Refresh::Status {
                untracked: opts.untracked,
                ignore: opts.ignore,
                paths: if opts.preview { None } else { opts.paths.as_ref() },
                observing: !opts.removing_worktree,
                scope: watch.scope(),
            }),
            |slot, y, disk, sub| dirty.push((slot, y, disk, sub)),
            || Ok(()),
        )?;
        updates.cache = cache;
        if !updates.filter_ran
            && opts.paths.is_none()
            && !opts.preview
            && !opts.stash_refresh
            && !opts.removing_worktree
        {
            watch.remember(&ctx.repo, &base, &observed, opts.untracked, dirty.is_empty())?;
        }
        watch.apply(&ctx.repo, &base, &observed, crate::monitor::Pass::Refresh, &mut updates)?;
        (observed, updates)
    };
    let advise_expansion = (expanded || temporary) && advice(&ctx.repo.config, "advice.sparseindexexpanded")?;
    // Filters may have moved HEAD. Git collects staged changes only after refresh.
    let head = if display_only && layout.ref_storage == fori_repo::RefStorage::Reftable {
        revision::display_refs::<H>(layout)?.resolve(fori_refs::RefName::new(b"HEAD")?)?
    } else {
        revision::head::<H>(layout)?
    };
    let mut records = Vec::new();
    let mut names = Vec::new();
    let empty = Item { mode: 0, id: Id::null() };
    let mut conflicts = base.index.cursor();
    // An amend compares the index to HEAD's first parent. Tracking still
    // describes the current branch tip, not that parent.
    let baseline = if opts.amend {
        let id = head.id.ok_or_else(|| Error::invalid("You have nothing to amend."))?;
        let mut data = Vec::new();
        if store.read(&id, &mut data)? != ObjectKind::Commit {
            return Err(Error::corrupt("expected commit"));
        }
        fori_history::Commit::<H>::parse(&data)?.parents().next()
    } else {
        head.id
    };
    let mut selected_path = path_filter(ctx, &base, &store, opts.paths.as_ref())?;
    stage::changes(&store, baseline, &base.index, false, |change| {
        let gitlink = change.after.or(change.before).is_some_and(|item| item.mode == 0o160000);
        if !selected_path(change.path, false, gitlink)? {
            return Ok(());
        }
        if !change.unmerged
            && opts.ignore == Some(Ignore::All)
            && (change.before.is_some_and(|e| e.mode == 0o160000) || change.after.is_some_and(|e| e.mode == 0o160000))
        {
            return Ok(());
        }
        let start = names.len();
        names.extend_from_slice(change.path);
        let index = change.after.unwrap_or(empty);
        records.push(Record {
            name: start..names.len(),
            rename: None,
            x: stage::letter(change),
            y: b'.',
            head: change.before.unwrap_or(empty),
            index,
            disk: index.mode,
            sub: if index.mode == 0o160000 { *b"S..." } else { *b"N..." },
            stages: if change.unmerged {
                let mut items = [empty; 3];
                for (stage, slot) in (1..=3).zip(&mut items) {
                    if let Some(entry) = conflicts.get(change.path, stage)? {
                        *slot = Item { mode: entry.mode, id: entry.id };
                    }
                }
                Some(items)
            } else {
                None
            },
        });
        Ok(())
    })?;
    let staged = records.len();
    let mut included = path_filter(ctx, &base, &store, opts.included.as_ref())?;
    for (slot, y, disk, sub) in dirty {
        let entry = base.index.entry(slot)?;
        if !selected_path(entry.path, false, entry.mode == 0o160000)? {
            continue;
        }
        // The staging pass leaves selected submodules with only untracked files
        // marked up to date; commit's subsequent status does not list them.
        if opts.included.is_some() && sub == *b"S..U" && included(entry.path, false, true)? {
            continue;
        }
        let existing = records
            .get(..staged)
            .and_then(|s| s.binary_search_by(|r| names.get(r.name.clone()).unwrap_or_default().cmp(entry.path)).ok());
        if let Some(record) = existing.and_then(|i| records.get_mut(i)) {
            if opts.v2
                && let Some([_, ours, _]) = record.stages
            {
                // Refresh reports each conflict stage. Compare the child only once per path.
                if record.y == b'U' {
                    continue;
                }
                let directory = observed.tracked[slot.index()].is_some_and(|f| f.mode & 0o170000 == 0o040000);
                (record.disk, record.sub) = submodules::conflict(ctx, &base.index, opts, entry, ours, directory, disk)?;
            } else {
                record.disk = disk;
                record.sub = sub;
            }
            record.y = y;
        } else {
            let index = if entry.flags.intent_to_add { empty } else { Item { mode: entry.mode, id: entry.id } };
            let start = names.len();
            names.extend_from_slice(entry.path);
            records.push(Record {
                name: start..names.len(),
                x: b'.',
                y,
                head: index,
                index,
                disk,
                stages: None,
                sub,
                rename: None,
            });
        }
    }
    if opts.stage_all || selection.is_some() {
        // Project tracked changes before preparing the temporary index so
        // all display checks precede staging and the real index stays intact.
        for r in &mut records {
            if let Some(plan) = &selection
                && !plan.matches(
                    names.get(r.name.clone()).ok_or_else(|| Error::corrupt("status path"))?,
                    r.index.mode == 0o160000 || r.head.mode == 0o160000,
                )
            {
                continue;
            }
            if r.y == b'.' || r.stages.is_some() {
                continue;
            }
            if r.index.mode == 0o160000 && r.sub.get(1) != Some(&b'C') && r.y != b'D' {
                continue;
            }
            r.x = match (r.head.mode, r.disk) {
                (0, 0) => b'.',
                (0, _) => b'A',
                (_, 0) => b'D',
                (old, new) if old & 0o170000 != new & 0o170000 => b'T',
                _ => b'M',
            };
            r.y = b'.';
            if r.disk == 0o160000 && r.sub[0] == b'S' {
                // Staging the child HEAD does not stage modifications inside the child.
                r.sub[1] = b'.';
                if r.sub[2..] != *b".." {
                    r.y = b'M';
                }
            }
            if r.disk == 0 {
                r.index = empty;
            } else {
                r.index.mode = r.disk;
            }
        }
        records.retain(|r| r.x != b'.' || r.y != b'.' || r.stages.is_some());
    }
    updates.filter_ran |= opts.renames.detect(ctx, &base, &store, &mut records, &names, !opts.removing_worktree)?;
    // Refresh filters can create files or stage paths. Collect untracked paths against
    // the original index after these effects, without replaying any conversion.
    if updates.filter_ran && opts.untracked != Untracked::No {
        let (fresh, cache) = status_scan(&base)?;
        observed.untracked = fresh.untracked;
        updates.cache = cache;
    }
    let summaries = submodules::summaries(ctx, &base.index, opts, &records, &names)?;
    // Git wt-status.c:uf_was_slow permits a deterministic delay override.
    if timed && std::env::var_os("GIT_TEST_UF_DELAY_WARNING").is_some() {
        elapsed = 3250;
    }
    let selected = if opts.paths.is_some() {
        let mut selected = Vec::new();
        for path in observed.untracked.iter() {
            if !selected_path(path, true, false)? {
                continue;
            }
            if let Some(name) = collapse(opts, &base, path, |dir| {
                if let Some(spec) = opts.paths.as_ref().filter(|spec| !spec.needs_attributes()) {
                    Ok(spec.directory_match(dir, None)?.is_some_and(|kind| kind != fori_repo::PathMatch::Leading))
                } else {
                    selected_path(dir, false, false)
                }
            })? && selected.last() != Some(&name)
            {
                selected.push(name);
            }
        }
        Some(selected)
    } else {
        None
    };
    drop(selected_path);
    drop(included);
    // Render before the optional refresh: an unsupported diff driver must
    // never leave the index changed or a partial status on stdout.
    let mut patch = Vec::new();
    if opts.long && opts.verbose > 0 {
        let twice = opts.verbose > 1;
        // wt-status.c renames the sides only when something can be committed.
        let committable = twice && records.iter().any(|r| r.x != b'.' && r.stages.is_none());
        if committable {
            patch.extend_from_slice(b"Changes to be committed:\n");
        }
        let from = match (opts.amend || opts.stage_all, baseline) {
            (true, None) => Some(hash_object::<H>(ObjectKind::Tree, b"")?),
            (true, id) => id,
            _ => None,
        };
        crate::diff_tree::status_patch::<H>(ctx, !opts.stage_all, committable, from, &mut patch)?;
        if twice && records.iter().any(|r| r.y != b'.') {
            patch.extend_from_slice(
                b"--------------------------------------------------\nChanges not staged for commit:\n",
            );
            crate::diff_tree::status_patch::<H>(ctx, false, true, None, &mut patch)?;
        }
    }
    let mut listing = Listing {
        untracked: &observed.untracked,
        selected,
        ignored: fori_work::Paths::default(),
        summaries,
        elapsed,
        monitored,
        patch,
    };
    // The physical listing already rules out ignored paths in a tracked-only checkout.
    if opts.ignored.is_some() && opts.untracked != Untracked::No && (!observed.only_tracked || updates.filter_ran) {
        let attrs = opts.paths.as_ref().filter(|spec| spec.needs_attributes());
        let traditional = opts.ignored == Some(Ignored::Traditional);
        let options = fori_work::Listing {
            paths: opts.paths.as_ref().filter(|_| attrs.is_none()),
            ignored: if attrs.is_some() && traditional { Some(Ignored::Listed) } else { opts.ignored },
            directory: attrs.is_none() && traditional && opts.untracked == Untracked::Normal,
            include_empty: false,
        };
        let ignored =
            fori_work::scan_listing(&ctx.repo, &base.index, fori_repo::Ignore::open(&ctx.repo)?, true, options)?
                .untracked;
        if let Some(spec) = attrs {
            let mut matches = path_filter(ctx, &base, &store, Some(spec))?;
            let mut names = std::collections::BTreeSet::new();
            for path in ignored.iter() {
                if path.ends_with(b"/") && opts.ignored == Some(Ignored::Matching) {
                    if spec.may_match_directory(path, true) {
                        names.insert(path);
                    }
                } else if matches(path, false, false)? {
                    if traditional {
                        if let Some(name) = collapse(opts, &base, path, |dir| {
                            fori_work::ignored_directory(&ctx.repo, dir.strip_suffix(b"/").unwrap_or(dir))
                        })? {
                            names.insert(name);
                        }
                    } else {
                        names.insert(path);
                    }
                }
            }
            for name in names {
                listing.ignored.push(name, false);
            }
        } else {
            listing.ignored = ignored;
        }
    }
    let mut header = Vec::new();
    if opts.long {
        progress::heading(ctx, &store, opts, &head, &records, &mut header)?;
        if !base.index.is_empty() && ctx.repo.config.boolean("core.sparsecheckout", false)? {
            let heading = sparse_heading(&base, &observed, sparse_rules.is_some() && !temporary)?;
            writeln!(header, "{heading}\n").map_err(output_error)?;
        }
    } else if opts.branch {
        branch(ctx, &store, &mut header, opts, &head)?;
    }
    let stash = if opts.stash && (opts.v2 || opts.long) {
        let refs = revision::refs::<H>(&ctx.repo.layout)?;
        let name = fori_refs::RefName::new(b"refs/stash")?;
        if refs.reflog_exists(name)? { refs.reflog(name)?.entries().count() } else { 0 }
    } else {
        0
    };
    if opts.v2 && stash > 0 {
        write!(header, "# stash {stash}").map_err(output_error)?;
        header.push(if opts.nul { 0 } else { b'\n' });
    }
    let prefix = if opts.long && ctx.repo.config.boolean("status.displaycommentprefix", false)? {
        let configured = ctx.repo.config.entries().rev().find_map(|(_, key, value)| {
            matches!(key, b"core.commentchar" | b"core.commentstring").then_some(value).flatten()
        });
        Some(configured.filter(|s| !s.eq_ignore_ascii_case(b"auto")).unwrap_or(b"#").to_vec())
    } else {
        None
    };
    // builtin/commit.c:dry_run_commit still calls prepare_index. As-is
    // commits publish the cache-tree and its objects; -a rolls back the
    // temporary index but leaves the staged objects. A draft collected for
    // an editor or an empty-commit diagnostic must do neither.
    updates.force_write |= expanded || (sparse_rules.is_some() && (!temporary || had_monitor));
    if !prepare_commit && draft.is_none() && ctx.repo.config.raw("core.splitindex").is_some() {
        updates.force_write |= ctx.repo.config.boolean("core.splitindex", false)? != base.index.shared_base().is_some();
    }
    if let Some(plan) = selection {
        plan.preview(ctx, &store)?;
    } else if prepare_commit && base.index.conflicts().next().is_none() {
        if opts.stage_all {
            let (locked, staged) = crate::add::tracked(ctx, base)?;
            let mut checked = locked.check(ctx, staged)?;
            checked.tree(ctx, &store)?;
            checked.close(ctx)?.discard()?;
        } else {
            updates.force_write = false;
            let locked = working::LockedIndex::after_preflight(ctx, base)?;
            let mut checked = locked.check_observed(ctx, updates)?;
            checked.tree(ctx, &store)?;
            checked.publish(ctx)?;
        }
    } else if draft.is_none()
        && !opts.stage_all
        && !updates.is_empty()
        && let Some(locked) = working::LockedIndex::optional(ctx, base)
    {
        let mut checked =
            if opts.removing_worktree { locked.check(ctx, updates)? } else { locked.check_observed(ctx, updates)? };
        if let Some(rules) = sparse_rules {
            checked.recollapse(ctx, &rules)?;
        } else if expanded {
            checked.tree(ctx, &store)?;
        }
        checked.refresh(ctx)?;
    }
    if advise_expansion {
        crate::sparse_checkout::expansion_advice(ctx);
    }
    // Resolving every conflict to our side still permits a merge commit.
    let resolved_merge = opts.preview
        && ctx.repo.layout.git_dir.join("MERGE_HEAD").is_file()
        && !records.iter().any(|r| r.stages.is_some());
    let result = if opts.preview && !resolved_merge && !records.iter().any(|r| r.x != b'.' && r.stages.is_none()) {
        ExitStatus::Failure
    } else {
        ExitStatus::Success
    };
    if opts.long {
        records.sort_unstable_by_key(|r| names.get(r.name.clone()));
        let mut comment;
        let out: &mut dyn Write = if let Some(out) = draft {
            out
        } else if let Some(prefix) = prefix {
            comment = long::Comments { out: ctx.out, prefix, start: true };
            &mut comment
        } else {
            ctx.out
        };
        out.write_all(&header).map_err(output_error)?;
        long::display(out, opts, &listing, &records, &names, baseline.is_none(), stash)?;
        return Ok(result);
    }
    ctx.out.write_all(&header).map_err(output_error)?;
    display(ctx, opts, &listing, records, &names)?;
    Ok(result)
}

/// Refresh clean stage-zero entries even when another path needs merging.
pub(super) fn refresh_unmerged<H: HashKind>(ctx: &Context<'_>, base: Snapshot<H>) -> Result<()> {
    if !ctx.optional_locks || base.index.has_sparse_directories() {
        return Ok(());
    }
    let scan = fori_work::scan(&ctx.repo, &base.index, Untracked::No)?;
    let (_, updates) = refresh_after(
        ctx,
        &base,
        &ctx.objects()?,
        &scan,
        Some(Refresh::Commit { except: &[] }),
        |_, _, _, _| {},
        || Ok(()),
    )?;
    if !updates.is_empty()
        && let Some(held) = working::LockedIndex::optional(ctx, base)
    {
        held.check_observed(ctx, updates)?.refresh(ctx)?;
    }
    Ok(())
}

pub(super) fn refresh<H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    store: &fori_odb::ObjectStore<H>,
    scan: &fori_work::Scan,
    untracked: Untracked,
    observing: bool,
    changed: impl FnMut(fori_index::Slot, u8, u32, [u8; 4]),
) -> Result<Updates<H>> {
    let refresh = Refresh::Status { untracked, ignore: None, paths: None, observing, scope: Default::default() };
    refresh_after(ctx, base, store, scan, Some(refresh), changed, || Ok(())).map(|(_, updates)| updates)
}

// Plain commit refreshes stat data only. It must not run a nested status
// (or a submodule's filters) while holding the superproject index lock.
pub(super) enum Refresh<'a> {
    Status {
        untracked: Untracked,
        ignore: Option<Ignore>,
        paths: Option<&'a fori_repo::Pathspec>,
        observing: bool,
        scope: fori_work::ScanScope<'a>,
    },
    Commit {
        except: &'a [Vec<u8>],
    },
    Checkout,
    UpdateIndex {
        really: bool,
        ignore_submodules: bool,
    },
}

pub(super) fn refresh_after<H: HashKind, T>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    store: &fori_odb::ObjectStore<H>,
    scan: &fori_work::Scan,
    refresh: Option<Refresh<'_>>,
    mut changed: impl FnMut(fori_index::Slot, u8, u32, [u8; 4]),
    reserve: impl FnOnce() -> Result<T>,
) -> Result<(T, Updates<H>)> {
    let mut policy = working::policy(ctx)?;
    // Unspecified refreshes are clean-worktree guards in the sequencer and pull.
    let observing = matches!(
        refresh,
        Some(Refresh::Status { observing: true, .. } | Refresh::Commit { .. } | Refresh::UpdateIndex { .. })
    );
    if matches!(refresh, Some(Refresh::Checkout)) {
        // Record the exact post-rename stat even when later comparisons ignore subsecond changes.
        policy.nanoseconds = true;
        policy.check_stat = true;
        policy.trust_ctime = true;
    }
    let mut updates = Updates::for_image(base);
    // Stat-clean paths need neither a worktree descriptor nor attribute
    // sources. Open the cleaner on the first possible content comparison.
    let mut cleaner = None;
    let timestamp = base.timestamp();
    if scan.tracked.len() != base.index.len() {
        return Err(Error::corrupt("worktree scan length"));
    }
    let sparse = matches!(refresh, Some(Refresh::Status { .. } | Refresh::Commit { .. } | Refresh::Checkout))
        && ctx.repo.config.boolean("core.sparsecheckout", false)?;
    let mut checks = Vec::new();
    let empty_blob = hash_object::<H>(ObjectKind::Blob, b"")?;
    // builtin/commit.c passes the status pathspec to refresh_index itself.
    // Filtering only the output would run clean filters on excluded paths.
    let mut selected = match refresh {
        Some(Refresh::Status { paths: Some(paths), .. }) => Some(path_filter(ctx, base, store, Some(paths))?),
        _ => None,
    };
    let scope = match refresh {
        Some(Refresh::Status { scope, .. }) => scope,
        _ => Default::default(),
    };
    for (slot, actual) in base.index.slots().zip(&scan.tracked) {
        if scope.active() && !scope.tracked(base.index.path(slot)?) {
            continue;
        }
        let entry = base.index.entry(slot)?;
        if let Some(Refresh::Commit { except }) = refresh
            && except.iter().any(|spec| fori_repo::matches_literal_entry(spec, entry.path, entry.mode == 0o160000))
        {
            continue;
        }
        if let Some(matches) = &mut selected
            && !matches(entry.path, false, entry.mode == 0o160000)?
        {
            continue;
        }
        if entry.stage != 0 {
            let disk = actual
                .as_ref()
                .filter(|f| f.mode & 0o170000 != 0o040000)
                .map(|file| working::mode(file, None, policy))
                .transpose()?
                .unwrap_or_default();
            changed(slot, b'U', disk, *b"N...");
            continue;
        }
        if entry.flags.skip_worktree && (!sparse || actual.is_none() || entry.mode == fori_diff::DIRECTORY)
            || (entry.flags.assume_valid && !matches!(refresh, Some(Refresh::UpdateIndex { really: true, .. })))
            || (entry.mode == 0o160000 && matches!(refresh, Some(Refresh::UpdateIndex { ignore_submodules: true, .. })))
        {
            continue;
        }
        if entry.mode == 0o160000
            && let Some(file) = actual
            && file.mode & 0o170000 == 0o040000
        {
            materialize(&mut updates, &entry, entry.stat);
            if matches!(refresh, Some(Refresh::UpdateIndex { .. })) {
                let sub = submodule(ctx, entry.path, entry.id, Untracked::No, true, observing)?;
                if sub != *b"S..." {
                    changed(slot, b'M', entry.mode, sub);
                }
                continue;
            }
            let Some(Refresh::Status { untracked, ignore: explicit, .. }) = refresh else { continue };
            let ignore = submodules::policy(ctx, &base.index, entry.path, explicit, observing)?;
            if ignore == Ignore::All {
                continue;
            }
            let listing = ignore.listing(untracked, explicit);
            let sub = submodule(ctx, entry.path, entry.id, listing, ignore == Ignore::Dirty, observing)?;
            if sub != *b"S..." {
                changed(slot, b'M', entry.mode, sub);
            }
            continue;
        }
        let mut disk = 0;
        let y = match actual {
            Some(file) if file.mode & 0o170000 != 0o040000 => {
                let cmp = entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty_blob, false);
                let racy = entry.stat.is_racy(entry.mode, timestamp, policy.nanoseconds);
                if cmp == Comparison::Clean && !racy && !entry.flags.intent_to_add {
                    materialize(&mut updates, &entry, entry.stat);
                    continue;
                }
                disk = working::mode(file, Some(entry.mode), policy)?;
                updates.force_write |= racy;
                match cmp {
                    _ if entry.flags.intent_to_add => b'A',
                    Comparison::TypeChanged => b'T',
                    Comparison::ModeChanged => b'M',
                    _ => {
                        let cleaner = match &mut cleaner {
                            Some(c) => c,
                            None => cleaner.insert(Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| {
                                store.read(id, buf).map(|_| ())
                            })?),
                        };
                        if entry.stat.size != 0
                            && entry.stat.size != file.stat.size
                            && !(if observing {
                                cleaner.would_convert_observed(entry.path)?
                            } else {
                                cleaner.would_convert(entry.path)?
                            })
                        {
                            materialize(&mut updates, &entry, entry.stat);
                            changed(slot, b'M', disk, *b"N...");
                            continue;
                        }
                        if file.mode & 0o170000 == 0o100000 {
                            if observing {
                                cleaner.preflight_input(entry.path)?;
                            } else {
                                cleaner.preflight(entry.path)?;
                            }
                        }
                        checks.push((slot, file, cmp, racy));
                        continue;
                    }
                }
            }
            _ => b'D',
        };
        materialize(&mut updates, &entry, entry.stat);
        changed(slot, y, disk, *b"N...");
    }
    let held = reserve()?;
    let Some(mut cleaner) = cleaner else {
        return Ok((held, updates));
    };
    if checks.iter().all(|(_, _, cmp, racy)| *racy && *cmp == Comparison::Clean)
        && let Some(matches) = fori_work::compare_racy(
            &ctx.repo,
            &base.index,
            policy,
            &checks,
            |(slot, file, ..)| (*slot, Some(**file)),
            observing,
        )
    {
        for ((slot, file, _, _), matched) in checks.into_iter().zip(matches) {
            updates.compared(slot);
            if !matched {
                let entry = base.index.entry(slot)?;
                updates.push(entry.path, Action::Racy);
                changed(slot, b'M', working::mode(file, Some(entry.mode), policy)?, *b"N...");
            }
        }
        return Ok((held, updates));
    }
    use fori_work::ObservedRead;
    let mut data = Vec::new();
    for (slot, file, cmp, racy) in checks {
        let entry = base.index.entry(slot)?;
        let prove = racy && cmp == Comparison::Clean && matches!(refresh, Some(Refresh::Commit { .. }));
        let (read, raw) = if observing {
            cleaner.read_observed_for_refresh(entry.path, file, &mut data, prove)?
        } else {
            let (read, raw) = cleaner.read_for_refresh(entry.path, file, &mut data, prove)?;
            (ObservedRead::Content(read), raw)
        };
        if racy {
            updates.compared(slot);
        }
        let (read, disk) = match read {
            ObservedRead::Content(read) => {
                let disk = working::mode(&read.stat, Some(entry.mode), policy)?;
                (Some(read), disk)
            }
            ObservedRead::Changed(actual) => (None, working::mode(&actual, Some(entry.mode), policy)?),
            ObservedRead::Missing => (None, 0),
        };
        if let Some(read) = &read {
            updates.filter_ran |= read.filter_ran;
        }
        if let Some(read) = read
            && disk == entry.mode
            && hash_object::<H>(ObjectKind::Blob, &data)? == entry.id
        {
            if entry.flags.skip_worktree {
                materialize(&mut updates, &entry, read.stat.stat);
            } else if cmp != Comparison::Clean {
                updates.push(entry.path, Action::Refresh(read.stat.stat));
            } else if read.filter_ran
                && read.stat == *file
                && let Some(id) = raw
            {
                updates.filter_inputs.insert(slot, (read.stat, id));
            }
            continue;
        }
        materialize(&mut updates, &entry, entry.stat);
        if racy && cmp == Comparison::Clean {
            updates.push(entry.path, Action::Racy);
        }
        let code = if disk == 0 {
            // Refresh already saw the stat; a failed content comparison is not an ignored initial ENOENT.
            if matches!(refresh, Some(Refresh::UpdateIndex { .. })) { b'M' } else { b'D' }
        } else if disk & 0o170000 != entry.mode & 0o170000 {
            b'T'
        } else {
            b'M'
        };
        changed(slot, code, disk, *b"N...");
    }
    Ok((held, updates))
}

// Git clears skip-worktree on materialized files in sparse checkouts.
// A dirty file retains its indexed blob and original stat data.
fn materialize<H: HashKind>(updates: &mut Updates<H>, entry: &fori_index::Entry<'_, H>, stat: fori_index::StatData) {
    if entry.flags.skip_worktree {
        let flags = fori_index::Flags { skip_worktree: false, ..entry.flags };
        updates.push(entry.path, Action::Stage(0, entry.id, entry.mode, stat, flags));
        updates.updated_skipworktree = true;
    }
}

fn submodule<H: HashKind>(
    ctx: &Context<'_>,
    path: &[u8],
    id: Id<H>,
    listing: Untracked,
    ignore_dirty: bool,
    observing: bool,
) -> Result<[u8; 4]> {
    let cwd = ctx.root()?.join(std::ffi::OsStr::from_bytes(path));
    let mut state = *b"S...";
    if !cwd.join(".git").try_exists().map_err(|e| Error::io("inspect submodule", &cwd, e))? {
        return Ok(state);
    }
    if cwd.components().count() > 128 {
        return Err(Error::unsupported("submodule depth"));
    }
    use crate::submodule::children::{Check, Child};
    let mut session = Child::open(&cwd, ctx.repo.layout.format, &ctx.overrides, Check::Worktree("submodule layout"))?;
    session.repo.optional_locks = false;
    let head = revision::head::<H>(&session.repo.layout)?;
    // An unborn checkout has no commit to compare, but may have dirty files.
    let changed = head.id.is_some_and(|tip| tip != id);
    if ignore_dirty {
        return Ok(if changed { *b"SC.." } else { *b"S..." });
    }
    let mut output = std::io::sink();
    let child = session.context(cwd, &mut output);
    let base = Snapshot::<H>::read(&child.repo.layout.index_file)?;
    let store = child.objects()?;
    let mut modified = false;
    stage::changes(&store, head.id, &base.index, false, |_| {
        modified = true;
        Ok(())
    })?;
    // A child fsmonitor hook may legitimately update the superproject's
    // index here. No superproject lock may be held during collection.
    let mut watch = crate::monitor::query(&child.repo, &base)?;
    let seen =
        if watch.active { watch.scan(&child.repo, &base, listing)? } else { scan(&child.repo, &base.index, listing)? };
    // A nested S..U is untracked all the way up, not a content change.
    let mut nested_untracked = false;
    refresh(&child, &base, &store, &seen, listing, observing, |_, _, _, sub| {
        nested_untracked |= sub[3] == b'U';
        modified |= sub != *b"S..U";
    })?;
    {
        let [_, commit, dirty, untracked] = &mut state;
        if changed {
            *commit = b'C';
        }
        if modified {
            *dirty = b'M';
        }
        if nested_untracked || seen.untracked.iter().next().is_some() {
            *untracked = b'U';
        }
    }
    Ok(state)
}

fn collapse<'a, H: HashKind>(
    opts: &Options,
    base: &Snapshot<H>,
    path: &'a [u8],
    mut selected: impl FnMut(&[u8]) -> Result<bool>,
) -> Result<Option<&'a [u8]>> {
    if opts.untracked == Untracked::Normal {
        for (i, &c) in path.iter().enumerate() {
            if c == b'/'
                && let Some(dir) = path.get(..=i)
                && base.index.directory(dir).is_empty()
                && selected(dir)?
            {
                // The index may still contain a file (or conflict) at this name.
                let mut cursor = base.index.cursor();
                let last = if base.index.conflicts().len() == 0 { 0 } else { 3 };
                for stage in 0..=last {
                    if cursor.get(&path[..i], stage)?.is_some() {
                        return Ok(None);
                    }
                }
                return Ok(Some(dir));
            }
        }
    }
    Ok(Some(path))
}

struct Listing<'a> {
    selected: Option<Vec<&'a [u8]>>,
    elapsed: u128,
    monitored: bool,
    summaries: Vec<u8>,
    patch: Vec<u8>,
    untracked: &'a fori_work::Paths,
    ignored: fori_work::Paths,
}

impl Listing<'_> {
    fn names(&self) -> impl Iterator<Item = &[u8]> {
        self.untracked
            .iter()
            .take(if self.selected.is_none() { usize::MAX } else { 0 })
            .chain(self.selected.iter().flatten().copied())
    }
}

fn display<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &Options,
    scan: &Listing<'_>,
    mut records: Vec<Record<H>>,
    names: &[u8],
) -> Result<ExitStatus> {
    let mut buf = Vec::new();
    let mut relative = Vec::new();
    let staged = opts.colours.slot("added", b"\x1b[32m");
    let changed = opts.colours.slot("changed", b"\x1b[31m");
    let conflict = opts.colours.slot("unmerged", b"\x1b[31m");
    let unknown = opts.colours.slot("untracked", b"\x1b[31m");
    records.sort_unstable_by_key(|r| (opts.v2 && r.stages.is_some(), names.get(r.name.clone())));
    for r in records {
        buf.clear();
        if let Some([a, b, c]) = r.stages {
            // Git wt-status.c:wt_porcelain_v2_print_unmerged_entry.
            let key = match (a.mode != 0, b.mode != 0, c.mode != 0) {
                (true, false, false) => "DD",
                (false, true, false) => "AU",
                (true, true, false) => "UD",
                (false, false, true) => "UA",
                (true, false, true) => "DU",
                (false, true, true) => "AA",
                (true, true, true) => "UU",
                _ => return Err(Error::corrupt("empty conflict")),
            };
            if opts.v2 {
                write!(
                    buf,
                    "u {key} {} {:06o} {:06o} {:06o} {:06o} {} {} {} ",
                    std::str::from_utf8(&r.sub).map_err(|_| Error::corrupt("submodule status"))?,
                    a.mode,
                    b.mode,
                    c.mode,
                    r.disk,
                    a.id,
                    b.id,
                    c.id
                )
                .map_err(output_error)?;
            } else {
                paint(&mut buf, conflict, key.as_bytes());
                buf.push(b' ');
            }
        } else if opts.v2 {
            // A removed or replaced gitlink has no child to query but still
            // occupies the submodule column (wt_porcelain_v2_submodule_state).
            let mut sub = r.sub;
            if [r.head.mode, r.index.mode, r.disk].contains(&0o160000) {
                sub[0] = b'S';
            }
            write!(
                buf,
                "{} {}{} {} {:06o} {:06o} {:06o} {} {} ",
                if r.rename.is_some() { '2' } else { '1' },
                char::from(r.x),
                char::from(r.y),
                std::str::from_utf8(&sub).map_err(|_| Error::corrupt("submodule status"))?,
                r.head.mode,
                r.index.mode,
                r.disk,
                r.head.id,
                r.index.id
            )
            .map_err(output_error)?;
        } else {
            let y = match (opts.short_submodules, r.y, r.sub) {
                (true, b'M', [b'S', b'.', b'M', _]) => b'm',
                (true, b'M', [b'S', b'.', b'.', b'U']) => b'?',
                _ => r.y,
            };
            for (c, colour) in [(r.x, staged), (y, changed)] {
                if c == b'.' {
                    buf.push(b' ');
                } else {
                    paint(&mut buf, colour, &[c]);
                }
            }
            buf.push(b' ');
        }
        let name = names.get(r.name).ok_or_else(|| Error::invalid("status path"))?;
        if let Some((source, kind, score)) = r.rename {
            let old = names.get(source).ok_or_else(|| Error::invalid("status source"))?;
            if opts.v2 {
                write!(buf, "{}{score} ", char::from(kind)).map_err(output_error)?;
            }
            if opts.nul {
                path(&mut buf, opts, name, &mut relative);
                path(&mut buf, opts, old, &mut relative);
            } else if opts.v2 {
                quoted(&mut buf, opts, name, &mut relative);
                buf.push(b'\t');
                quoted(&mut buf, opts, old, &mut relative);
                buf.push(b'\n');
            } else {
                quoted(&mut buf, opts, old, &mut relative);
                buf.extend_from_slice(b" -> ");
                quoted(&mut buf, opts, name, &mut relative);
                buf.push(b'\n');
            }
        } else {
            path(&mut buf, opts, name, &mut relative);
        }
        ctx.out.write_all(&buf).map_err(output_error)?;
    }
    let ignored = opts.colours.slot("ignored", b"\x1b[31m");
    for (name, colour, marker) in
        scan.names().map(|p| (p, unknown, b"??")).chain(scan.ignored.iter().map(|p| (p, ignored, b"!!")))
    {
        buf.clear();
        paint(
            &mut buf,
            colour,
            if opts.v2 { marker.first_chunk::<1>().map_or(&[][..], |s| s.as_slice()) } else { marker },
        );
        buf.push(b' ');
        path(&mut buf, opts, name, &mut relative);
        ctx.out.write_all(&buf).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}

fn paint(out: &mut Vec<u8>, colour: &[u8], text: &[u8]) {
    out.extend_from_slice(colour);
    out.extend_from_slice(text);
    if !colour.is_empty() {
        out.extend_from_slice(b"\x1b[m");
    }
}

fn quoted(out: &mut Vec<u8>, opts: &Options, name: &[u8], scratch: &mut Vec<u8>) {
    let mut prefix = opts.prefix.as_slice();
    let mut tail = name;
    while let Some(i) = prefix.iter().position(|&b| b == b'/') {
        let (dir, rest) = prefix.split_at(i + 1);
        let Some(next) = tail.strip_prefix(dir) else { break };
        prefix = rest;
        tail = next;
    }
    let name = if prefix.is_empty() {
        if tail.is_empty() { b"./".as_slice() } else { tail }
    } else {
        scratch.clear();
        for _ in prefix.iter().filter(|&&b| b == b'/') {
            scratch.extend_from_slice(b"../");
        }
        scratch.extend_from_slice(tail);
        scratch.as_slice()
    };
    let start = out.len();
    quote_path(out, name, opts.quote);
    if !opts.v2 && !opts.long && name.contains(&b' ') && out.get(start) != Some(&b'"') {
        out.insert(start, b'"');
        out.push(b'"');
    }
}

fn path(out: &mut Vec<u8>, opts: &Options, name: &[u8], scratch: &mut Vec<u8>) {
    if opts.nul {
        out.extend_from_slice(name);
        out.push(0);
    } else {
        quoted(out, opts, name, scratch);
        out.push(b'\n');
    }
}

fn tracking_info<'a, H: HashKind>(
    refs: &dyn fori_refs::RefStore<H>,
    target: &'a [u8],
) -> Result<(&'a [u8], Option<Id<H>>)> {
    use crate::for_each_ref::tracking::{short_name, target_id};
    let id = target_id(refs, target)?;
    Ok((short_name(refs, target)?, id))
}

fn branch<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    out: &mut Vec<u8>,
    opts: &Options,
    head: &fori_refs::Resolved<H>,
) -> Result<()> {
    let end = if opts.nul { 0 } else { b'\n' };
    let name = head.name.strip_prefix(b"refs/heads/");
    if opts.v2 {
        out.extend_from_slice(b"# branch.oid ");
        if let Some(id) = head.id {
            write!(out, "{id}").map_err(output_error)?;
        } else {
            out.extend_from_slice(b"(initial)");
        }
        out.push(end);
        out.extend_from_slice(b"# branch.head ");
        out.extend_from_slice(name.unwrap_or(b"(detached)"));
    } else {
        out.extend_from_slice(b"## ");
        if head.id.is_none() {
            out.extend_from_slice(b"No commits yet on ");
        }
        paint(out, opts.colours.slot("localbranch", b"\x1b[32m"), name.unwrap_or(b"HEAD (no branch)"));
    }
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    if let (Some(name), Some(tip)) = (name, head.id)
        && let Some(target) = crate::for_each_ref::tracking::branch_target(&ctx.repo.config, &*refs, name)?
    {
        let (short, upstream) = tracking_info(&*refs, &target)?;
        if opts.v2 {
            out.push(end);
            out.extend_from_slice(b"# branch.upstream ");
        } else {
            out.extend_from_slice(b"...");
        }
        paint(out, opts.colours.slot("remotebranch", b"\x1b[31m"), short);
        if let Some(id) = upstream {
            if !opts.ahead_behind && id != tip {
                if opts.v2 {
                    out.push(end);
                    out.extend_from_slice(b"# branch.ab +? -?");
                } else {
                    out.extend_from_slice(b" [different]");
                }
                out.push(end);
                return Ok(());
            }
            let (a, b) = if id == tip {
                (0, 0)
            } else {
                let count = crate::ranges::history(ctx, store)?.ahead_behind(tip, id)?;
                (count.ahead, count.behind)
            };
            if opts.v2 {
                out.push(end);
                write!(out, "# branch.ab +{a} -{b}").map_err(output_error)?;
            } else if a != 0 || b != 0 {
                out.extend_from_slice(b" [");
                if a != 0 {
                    write!(out, "ahead {a}").map_err(output_error)?;
                }
                if a != 0 && b != 0 {
                    out.extend_from_slice(b", ");
                }
                if b != 0 {
                    write!(out, "behind {b}").map_err(output_error)?;
                }
                out.push(b']');
            }
        } else if !opts.v2 {
            out.extend_from_slice(b" [gone]");
        }
    }
    out.push(end);
    Ok(())
}
