//! Pull keeps fetch's ref transaction separate from integration. Reopen
//! the object store after fetch so the new pack index is visible.
use crate::{Context, ExitStatus, effects::refs, fetch, merge, ranges, revision, sequence::rebase, switch};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

mod args;
pub(crate) mod autostash;
mod fork;
mod missing;

#[derive(Clone, Copy, PartialEq)]
enum Ff {
    Allow,
    Never,
    Only,
}

#[derive(Default)]
struct Options {
    recurse: bool,
    fetch: Vec<OsString>,
    merge: Vec<OsString>,
    rebase_args: Vec<OsString>,
    rebase: Option<bool>,
    ff: Option<Ff>,
    autostash: Option<bool>,
    dry: bool,
    verify_initial: bool,
    rebase_summary: Option<OsString>,
}

#[derive(Clone, Copy, PartialEq)]
enum Rebase {
    Off,
    Plain,
    Interactive,
    Merges,
}

fn rebase_mode(value: Option<&[u8]>) -> Result<Rebase> {
    Ok(match value {
        Some(b"interactive" | b"i") => Rebase::Interactive,
        Some(b"merges" | b"m") => Rebase::Merges,
        _ if fori_repo::config_boolean(value)? => Rebase::Plain,
        _ => Rebase::Off,
    })
}

impl Options {
    fn parse(ctx: &Context<'_>, flags: Vec<OsString>, branch: Option<&[u8]>) -> Result<Option<Self>> {
        let mut opts = Self { recurse: ctx.repo.config.boolean("submodule.recurse", false)?, ..Self::default() };
        let mut mode = None;
        let mut verbosity = None;
        let mut stat = None;
        let mut strategies = Vec::new();
        let mut unrelated = false;
        let mut cleanup = None;
        let mut strategy_options = Vec::new();
        let mut refmap = None;
        let mut ipv4 = None;
        let mut ipv6 = None;
        let mut jobs = None;
        let mut after_jobs = Vec::new();
        for arg in flags {
            match arg.as_bytes() {
                b"--quiet" | b"--no-quiet" | b"--verbose" | b"--no-verbose" => {
                    verbosity = matches!(arg.as_bytes(), b"--quiet" | b"--verbose").then(|| arg.clone());
                    opts.fetch.push(arg);
                }
                b"--no-recurse-submodules" => {
                    opts.recurse = false;
                    opts.fetch.push(arg);
                }
                raw if let Some(value) = raw.strip_prefix(b"--recurse-submodules=") => {
                    opts.recurse = if value == b"on-demand" { true } else { fori_repo::config_boolean(Some(value))? };
                    opts.fetch.push(arg);
                }
                b"--ff-only" => opts.ff = Some(Ff::Only),
                b"--no-ff" => opts.ff = Some(Ff::Never),
                b"--ff" => opts.ff = Some(Ff::Allow),
                b"--rebase" => mode = Some(Rebase::Plain),
                b"--no-rebase" => mode = Some(Rebase::Off),
                b"--autostash" => opts.autostash = Some(true),
                b"--no-autostash" => opts.autostash = Some(false),
                b"--dry-run" | b"--no-dry-run" => opts.dry = arg == "--dry-run",
                b"--allow-unrelated-histories" | b"--no-allow-unrelated-histories" => {
                    unrelated = arg == "--allow-unrelated-histories"
                }
                b"--jobs" | b"--no-jobs" => jobs = Some(arg),
                raw if raw.starts_with(b"--jobs=") => jobs = Some(arg),
                raw if raw.starts_with(b"--refmap=") => refmap = Some(arg),
                b"--ipv4" | b"--no-ipv4" => ipv4 = Some(arg),
                b"--ipv6" | b"--no-ipv6" => ipv6 = Some(arg),
                b"--no-cleanup" => cleanup = None,
                raw if raw.starts_with(b"--cleanup=") => cleanup = Some(arg),
                b"--no-stat"
                | b"--stat"
                | b"--summary"
                | b"--no-summary"
                | b"--compact-summary"
                | b"--no-compact-summary" => stat = Some(arg),
                b"--squash" | b"--no-squash" | b"--commit" | b"--no-commit" | b"--no-edit" | b"--edit" | b"--log"
                | b"--no-log" | b"--verify" | b"--no-verify" => opts.merge.push(arg),
                b"--signoff" | b"--no-signoff" | b"--gpg-sign" | b"--no-gpg-sign" => {
                    opts.merge.push(arg.clone());
                    opts.rebase_args.push(arg);
                }
                raw if raw.starts_with(b"--gpg-sign=") => {
                    opts.merge.push(arg.clone());
                    opts.rebase_args.push(arg);
                }
                b"--verify-signatures" | b"--no-verify-signatures" => {
                    // builtin/pull.c:pull_into_void tests option presence, not merge defaults.
                    opts.verify_initial = true;
                    opts.merge.push(arg);
                }
                // merge's strategy callback ignores unset; its -X vector clears.
                b"--no-strategy" => (),
                b"--no-strategy-option" => strategy_options.clear(),
                raw if raw.starts_with(b"--strategy-option=") => strategy_options.push(arg),
                raw if raw.starts_with(b"--strategy=") => strategies.push(arg),
                raw if raw.starts_with(b"--log=") => opts.merge.push(arg),
                raw if let Some(value) = raw.strip_prefix(b"--rebase=") => {
                    mode = Some(match rebase_mode(Some(value)) {
                        Ok(mode) => mode,
                        Err(_) => {
                            eprintln!("error: invalid value for '--rebase'");
                            return Ok(None);
                        }
                    });
                }
                // builtin/pull.c:run_fetch places these before the optional --jobs.
                b"--progress" | b"--no-progress" | b"--all" | b"--no-all" | b"--append" | b"--no-append"
                | b"--no-upload-pack" | b"--force" | b"--no-force" | b"--tags" | b"--no-tags" | b"--prune"
                | b"--no-prune" => opts.fetch.push(arg),
                raw if raw.starts_with(b"--upload-pack=") => opts.fetch.push(arg),
                _ => after_jobs.push(arg),
            }
        }
        // Both children see verbosity before diffstat and the ordered strategy list.
        if let Some(arg) = verbosity {
            opts.merge.push(arg.clone());
            opts.rebase_args.push(arg);
        }
        if let Some(arg) = stat {
            opts.merge.push(arg.clone());
            if matches!(arg.as_bytes(), b"--stat" | b"--no-stat") {
                opts.rebase_args.push(arg);
            } else {
                opts.rebase_summary = Some(arg);
            }
        }
        if unrelated {
            opts.merge.push("--allow-unrelated-histories".into());
        }
        opts.merge.extend(cleanup);
        strategies.extend(strategy_options);
        opts.rebase_args.extend(strategies.iter().cloned());
        opts.merge.extend(strategies);
        opts.fetch.extend(jobs);
        opts.fetch.extend(after_jobs);
        opts.fetch.extend(refmap);
        // run_fetch passes each family once, IPv4 before IPv6 regardless of argument order.
        opts.fetch.extend(ipv4);
        opts.fetch.extend(ipv6);
        if opts.dry {
            opts.fetch.push("--dry-run".into());
        }
        let config = &ctx.repo.config;
        if opts.ff.is_none()
            && let Some(value) = config.raw("pull.ff")
        {
            opts.ff = Some(match value {
                Some(b"only") if mode.is_none() => Ff::Only,
                Some(b"only") => Ff::Allow,
                _ if fori_repo::config_boolean(value)? => Ff::Allow,
                _ => Ff::Never,
            });
        }
        if mode.is_none() {
            let setting = branch
                .and_then(|name| config.branch_values(name, b".rebase").next_back())
                .or_else(|| config.raw("pull.rebase"));
            mode = setting.map(rebase_mode).transpose()?;
        }
        // --ff-only rules out replay, not the pre-fetch rebase checks or stash policy.
        opts.rebase = mode.map(|mode| mode != Rebase::Off);
        let interactive = mode == Some(Rebase::Interactive);
        if interactive {
            opts.rebase_args.push("--interactive".into());
        }
        if mode == Some(Rebase::Merges) && opts.ff != Some(Ff::Only) && !opts.dry {
            return Err(Error::unsupported("pull rebase mode"));
        }
        if opts.autostash.is_none() {
            let fallback = if opts.rebase == Some(true) { "rebase.autostash" } else { "merge.autostash" };
            opts.autostash = Some(config.boolean("pull.autostash", config.boolean(fallback, false)?)?);
        }
        if let Some(ff) = opts.ff {
            opts.merge.push(
                match ff {
                    Ff::Allow => "--ff",
                    Ff::Never => "--no-ff",
                    Ff::Only => "--ff-only",
                }
                .into(),
            );
        }
        if opts.rebase == Some(true) && opts.ff != Some(Ff::Only) {
            opts.merge.push("--ff-only".into());
        }
        // Merge records ORIG_HEAD before creating MERGE_AUTOSTASH. Rebase
        // stores its own recovery marker in rebase-merge instead.
        let stash = if opts.autostash == Some(true) { "--autostash" } else { "--no-autostash" };
        opts.merge.push(stash.into());
        opts.rebase_args.push(stash.into());
        opts.merge.push("FETCH_HEAD".into());
        Ok(Some(opts))
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    ctx.root()?;
    // git_pull_config validates every declaration, even if superseded or overridden by CLI.
    for (source, key, value) in ctx.repo.config.entries() {
        crate::transfer::config::check_branch_default(source, key, value)?;
        if matches!(key, b"rebase.autostash" | b"pull.autostash" | b"submodule.recurse") {
            crate::transfer::config::boolean(key, value)?;
        }
    }
    if let Some(status) = fetch::long::completion(fetch::long::Command::Pull, ctx.out, args)? {
        return Ok(status);
    }
    let result = match ctx.repo.layout.format {
        Format::Sha1 => pull::<Sha1>(ctx, args),
        Format::Sha256 => pull::<Sha256>(ctx, args),
    };
    autostash::report_rebase(ctx, result)
}

fn divergent(colors: &crate::colour::Palette) -> Error {
    let hint = String::from_utf8_lossy(colors.slot("hint", b"\x1b[33m"));
    let reset = String::from_utf8_lossy(colors.reset());
    // Git builtin/pull.c:show_advice_pull_non_ff + advice.c:vadvise.
    for line in [
        "You have divergent branches and need to specify how to reconcile them.",
        "You can do so by running one of the following commands sometime before",
        "your next pull:",
        "",
        "  git config pull.rebase false  # merge",
        "  git config pull.rebase true   # rebase",
        "  git config pull.ff only       # fast-forward only",
        "",
        "You can replace \"git config\" with \"git config --global\" to set a default",
        "preference for all repositories. You can also pass --rebase, --no-rebase,",
        "or --ff-only on the command line to override the configured default per",
        "invocation.",
    ] {
        let space = if line.is_empty() { "" } else { " " };
        eprintln!("{hint}hint:{space}{line}{reset}");
    }
    Error::invalid("Need to specify how to reconcile divergent branches.")
}

enum Target<H: HashKind> {
    Single(Id<H>),
    Multiple,
}

fn check_head<H: HashKind>(ctx: &Context<'_>, name: &[u8], id: Option<Id<H>>) -> Result<()> {
    let current = refs::store::<H>(ctx)?.resolve(RefName::new(b"HEAD")?)?;
    if current.name != name || current.id != id {
        return Err(Error::invalid("HEAD changed during pull"));
    }
    Ok(())
}

fn target<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options,
    unborn: bool,
    colors: &crate::colour::Palette,
    data: &[u8],
) -> Result<Option<Target<H>>> {
    let mut heads = data.split(|&b| b == b'\n').filter_map(|line| {
        let mut fields = line.splitn(3, |&b| b == b'\t');
        let hex = fields.next()?;
        fields.next()?.is_empty().then_some(hex)
    });
    let Some(hex) = heads.next() else { return Ok(None) };
    let id = Id::from_hex(hex).ok_or_else(|| Error::invalid("invalid merge candidate in FETCH_HEAD"))?;
    if let Some(second) = heads.next() {
        if !unborn && opts.rebase.is_none() && opts.ff.is_none() {
            let store = refs::store::<H>(ctx)?;
            let before = store.resolve(RefName::new(b"HEAD")?)?.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
            let objects = ctx.objects::<H>()?;
            let mut graph = ranges::history(ctx, &objects)?;
            for candidate in [hex, second].into_iter().chain(heads) {
                let id =
                    Id::from_hex(candidate).ok_or_else(|| Error::invalid("invalid merge candidate in FETCH_HEAD"))?;
                let (tip, _) = fori_history::peel(&objects, id, fori_history::Peel::Tags, &mut Vec::new())?;
                if !graph.is_ancestor(tip, before)? {
                    return Err(divergent(colors));
                }
            }
        }
        return Err(Error::invalid(if unborn {
            "Cannot merge multiple branches into empty head."
        } else if opts.rebase == Some(true) {
            "Cannot rebase onto multiple branches."
        } else if opts.ff == Some(Ff::Only) {
            "Cannot fast-forward to multiple branches."
        } else {
            return Ok(Some(Target::Multiple));
        }));
    }
    Ok(Some(Target::Single(id)))
}

fn clean_for_rebase<H: HashKind>(ctx: &Context<'_>, tip: Option<Id<H>>, autostash: bool) -> Result<bool> {
    let image = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let Some(tip) = tip else {
        // An empty index written by switch --orphan is not an unborn index.
        if image.metadata.is_some() || !image.index.is_empty() {
            return Err(Error::invalid("Updating an unborn branch with changes added to the index."));
        }
        return Ok(true);
    };
    if autostash {
        return Ok(true);
    }
    let objects = ctx.objects::<H>()?;
    let tree = revision::tree(&objects, tip, &mut Vec::new())?;
    let staged = !fori_diff::merge::staged_paths(&crate::stage::Store(&objects), tree, &image.index)?.is_empty();
    let scan = fori_work::scan(&ctx.repo, &image.index, fori_work::Untracked::No)?;
    let mut dirty = false;
    crate::status::refresh_after(ctx, &image, &objects, &scan, None, |_, _, _, _| dirty = true, || Ok(()))?;
    // Git wt-status.c:require_clean_work_tree reports both kinds of changes.
    if dirty {
        eprintln!("error: cannot pull with rebase: You have unstaged changes.");
    }
    if staged && dirty {
        eprintln!("error: additionally, your index contains uncommitted changes.");
    } else if staged {
        eprintln!("error: cannot pull with rebase: Your index contains uncommitted changes.");
    }
    if staged || dirty {
        eprintln!("error: Please commit or stash them.");
    }
    Ok(!staged && !dirty)
}

fn after_fetch(error: Error) -> Error {
    if matches!(error.reason(), fori_core::Reason::Unsupported(_)) { Error::invalid(error.to_string()) } else { error }
}

fn pull<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let head = refs::store::<H>(ctx)?.resolve(RefName::new(b"HEAD")?)?;
    let Some(args::Args { flags, mut words }) = args::split(args)? else { return Ok(ExitStatus::Usage) };
    let Some(mut opts) = Options::parse(ctx, flags, head.name.strip_prefix(b"refs/heads/"))? else {
        return Ok(ExitStatus::Usage);
    };
    // Pull's optional -j becomes fetch's required --jobs, which can consume the first operand.
    if let Some(last) = opts.fetch.last_mut()
        && last == "--jobs"
        && !words.is_empty()
    {
        last.push("=");
        last.push(words.remove(0));
    }
    if opts.autostash == Some(true) {
        if opts.recurse && ctx.repo.config.boolean("submodule.recurse", false)? {
            // Pull owns child checkout. Stash only the parent, as with explicit recursion.
            opts.fetch.insert(0, "--recurse-submodules".into());
            ctx.repo.config.parse(
                fori_repo::Source { scope: fori_repo::Scope::Command, file: None },
                b"[submodule]\nrecurse = false\n",
            )?;
        }
        autostash::check(ctx)?;
    }
    let action = fetch::action(b"pull", args);
    let advise = ctx.repo.config.boolean("advice.diverging", true)?;
    let colors = ctx.colour("advice")?;
    let defaults = merge::preflight_pull(ctx, &head.name)?;
    let checked = defaults.check::<H>(ctx, &opts.merge, head.id.is_none() && opts.verify_initial)?;
    if opts.recurse && !opts.dry {
        if opts.ff == Some(Ff::Never) {
            return Err(Error::unsupported("recursive pull with forced merge"));
        }
        if opts.autostash == Some(true) {
            // Stashing staged gitlinks would invalidate the child checkout preview.
            let tip = head.id.ok_or_else(|| Error::unsupported("recursive autostash into unborn branch"))?;
            let objects = ctx.objects::<H>()?;
            let tree = revision::tree(&objects, tip, &mut Vec::new())?;
            let image = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
            if !fori_diff::merge::staged_paths(&crate::stage::Store(&objects), tree, &image.index)?.is_empty() {
                return Err(Error::unsupported("recursive autostash with staged changes"));
            }
        }
    }
    let mut fork = None;
    let mut apply = false;
    let replay = opts.rebase == Some(true) && opts.ff != Some(Ff::Only);
    if replay {
        if !opts.dry
            && let Some(tip) = head.id
        {
            fork = fork::preflight(ctx, tip, head.name.strip_prefix(b"refs/heads/"), &words)?;
        }
        opts.rebase_args.extend(["--onto".into(), "FETCH_HEAD".into(), "FETCH_HEAD".into()]);
        apply = rebase::preflight_pull(ctx, &opts.rebase_args)?;
    }
    if opts.rebase == Some(true) && !clean_for_rebase(ctx, head.id, opts.autostash == Some(true))? {
        return Ok(ExitStatus::Fatal);
    }
    // A single explicit src:current is both a fetch destination and the
    // merge candidate. Do not relax protection for unrelated worktrees.
    let update_current = matches!(words.as_slice(), [_, spec] if spec.as_bytes().splitn(2, |&b| b == b':').nth(1).is_some_and(|dst| {
        head.name.strip_prefix(b"refs/heads/").is_some_and(|short| dst == short || dst == head.name)
    }));
    opts.fetch.push("--".into());
    opts.fetch.extend(words);
    if head.id.is_none() || update_current {
        opts.fetch.insert(0, "--update-head-ok".into());
    }
    // Git builtin/pull.c: run_fetch is a child whose failures collapse
    // to one. The merge/rebase child's own status is returned unchanged.
    if opts.recurse && update_current {
        return Err(Error::unsupported("recursive pull updating checked out branch"));
    }
    let integration = if opts.dry {
        fetch::Integration::None
    } else if ctx.repo.config.boolean("core.sparsecheckout", false)? {
        if opts.recurse || update_current || head.id.is_none() || opts.autostash == Some(true) {
            return Err(Error::unsupported("sparse pull requires ordinary fast-forward"));
        }
        // Display flags do not change the sparse replay plan.
        let first =
            opts.rebase_args.iter().find(|arg| !matches!(arg.as_bytes(), b"--stat" | b"--no-stat" | b"--verbose"));
        if replay && first.is_some_and(|s| s == "--no-autostash") && !apply {
            fetch::Integration::Rebase
        } else {
            fetch::Integration::MergeGitlinks
        }
    } else if apply {
        if update_current || opts.recurse || head.id.is_none() {
            return Err(Error::unsupported("combined apply-backend pull"));
        }
        if opts.autostash == Some(true) {
            let image = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
            for slot in image.index.slots() {
                let entry = image.index.entry(slot)?;
                if entry.flags != Default::default() || entry.mode == 0o160000 {
                    return Err(Error::unsupported("apply autostash with special index entry"));
                }
            }
        }
        fetch::Integration::Apply
    } else if !opts.recurse {
        let index = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let mut mode = fetch::Integration::None;
        for slot in index.index.slots() {
            if index.index.entry(slot)?.mode == 0o160000 {
                mode = if !update_current && !replay && opts.autostash != Some(true) {
                    fetch::Integration::MergeGitlinks
                } else {
                    fetch::Integration::ProtectGitlinks
                };
                break;
            }
        }
        mode
    } else if replay && opts.autostash != Some(true) {
        fetch::Integration::Rebase
    } else {
        fetch::Integration::Merge
    };
    let mut fetched = fetch::PullFetch::default();
    match fetch::run_as::<H>(ctx, &opts.fetch, &action, integration, &mut fetched) {
        Ok(ExitStatus::Success) if opts.dry => return Ok(ExitStatus::Success),
        Ok(ExitStatus::Success) => (),
        Ok(_) => return Ok(ExitStatus::Failure),
        Err(error) if matches!(error.reason(), fori_core::Reason::Unsupported(_)) => return Err(error),
        Err(error) => {
            eprintln!("fatal: {error}");
            return Ok(ExitStatus::Failure);
        }
    }
    let fetch::PullFetch { deferred, receipt } = fetched;
    if !update_current && head.id.is_some() {
        check_head(ctx, &head.name, head.id)?;
    }
    // Deferred replay has no public receipt yet. Otherwise keep the same
    // bounded bytes for both candidate selection and merge metadata.
    let (target, published) = match deferred.as_ref().and_then(|plan| plan.replay) {
        Some(next) => (Some(Target::Single(next)), Vec::new()),
        None => {
            let data = crate::bounded::fetch_head(ctx)?;
            if receipt.as_deref() != Some(data.as_slice()) {
                return Err(Error::invalid("FETCH_HEAD changed during pull"));
            }
            (target::<H>(ctx, &opts, head.id.is_none(), &colors, &data)?, data)
        }
    };
    let Some(next) = target else {
        missing::explain(ctx, &opts, head.name.strip_prefix(b"refs/heads/"));
        return Ok(ExitStatus::Failure);
    };
    let Target::Single(next) = next else {
        if update_current || opts.recurse {
            return Err(Error::invalid("cannot integrate multiple heads with recursion or a local branch update"));
        }
        return merge::pull::<H>(ctx, checked, &action, false, (&head.name, head.id), &published).map_err(after_fetch);
    };
    let objects = match &deferred {
        Some(plan) => plan.store(ctx)?,
        None => ctx.objects::<H>()?,
    };
    let Some(before) = head.id else {
        // An explicit src:dst may already have created the unborn branch.
        // The initial-pull HEAD log entry is still a separate update.
        let observed = refs::store::<H>(ctx)?.resolve(RefName::new(b"HEAD")?)?;
        if observed.name != head.name || observed.id.is_some_and(|id| id != next) {
            return Err(Error::invalid("HEAD changed during initial pull"));
        }
        let physical =
            if opts.verify_initial { checked.verify_initial(ctx, &objects, next).map_err(after_fetch)? } else { next };
        let tree = revision::tree(&objects, physical, &mut Vec::new())?;
        let verify = || check_head(ctx, &head.name, observed.id);
        // Signature verification can run a program before checkout.
        if opts.verify_initial {
            verify()?;
        }
        if !switch::initial_pull(ctx, &objects, tree)? {
            return Ok(ExitStatus::Failure);
        }
        // post-index-change can redirect HEAD to a different unborn branch.
        verify()?;
        let edit = Edit {
            name: RefName::new(b"HEAD")?,
            change: Change::Set(next),
            expected: observed.id.map_or(Expected::Missing, Expected::Id),
            follow: Follow::Dereference,
            message: b"initial pull",
        };
        // The preparing hook runs before dereferencing HEAD. Missing or the
        // same expected ID alone cannot identify the branch under lock.
        refs::publish_with(ctx, &*refs::store::<H>(ctx)?, &[edit], false, verify)?;
        return Ok(ExitStatus::Success);
    };
    if update_current {
        check_head(ctx, &head.name, Some(next))?;
    }
    let before = if update_current && before != next {
        eprintln!(
            "warning: fetch updated the current branch head.\nfast-forwarding your working tree from\ncommit {}.",
            before.hex().as_str()
        );
        let mut scratch = Vec::new();
        let from = revision::tree(&objects, before, &mut scratch)?;
        let to = revision::tree(&objects, next, &mut scratch)?;
        match switch::fast_forward(ctx, &objects, Some(from), to, true) {
            Ok(true) => next,
            result => {
                if let Err(error) = result {
                    eprintln!("error: {error}");
                }
                return Err(Error::invalid(format!(
                    "Cannot fast-forward your working tree.\nAfter making sure that you saved anything precious from\n$ git diff {}\noutput, run\n$ git reset --hard\nto recover.",
                    before.hex().as_str()
                )));
            }
        }
    } else {
        before
    };
    // FETCH_HEAD keeps the original annotated tag for merge's title and
    // parent metadata. Only ancestry and rebase operate on peeled commits.
    let (next, kind) = fori_history::peel(&objects, next, fori_history::Peel::Tags, &mut Vec::new())?;
    if kind != fori_core::ObjectKind::Commit {
        return Err(Error::invalid("expected commit"));
    }
    let mut graph = ranges::history(ctx, &objects)?;
    let forward = graph.is_ancestor(before, next)?;
    if apply && forward == deferred.is_some() {
        return Err(Error::invalid("apply pull target changed after preflight"));
    }
    if !forward && !graph.is_ancestor(next, before)? {
        if opts.ff == Some(Ff::Only) {
            // Git advice.c:die_ff_impossible.
            if advise {
                eprintln!(
                    "hint: Diverging branches can't be fast-forwarded, you need to either:\nhint:\nhint: \tgit merge --no-ff\nhint:\nhint: or:\nhint:\nhint: \tgit rebase\nhint:\nhint: Disable this message with \"git config set --global advice.diverging false\""
                );
            }
            return Err(Error::invalid("Not possible to fast-forward, aborting."));
        }
        if opts.ff.is_none() && opts.rebase.is_none() {
            return Err(divergent(&colors));
        }
    }
    if replay && !forward {
        // Summary flags are accepted by merge, but not by the rebase child.
        if let Some(summary) = &opts.rebase_summary {
            // The fetch succeeded even though no replay will start.
            if let Some(fetch) = deferred {
                fetch.publish_pull(ctx).map_err(after_fetch)?;
            }
            eprintln!("error: unknown option `{}'", &summary.to_string_lossy()[2..]);
            return Ok(ExitStatus::Usage);
        }
        if opts
            .merge
            .iter()
            .rev()
            .find(|arg| *arg == "--verify-signatures" || *arg == "--no-verify-signatures")
            .is_some_and(|arg| arg == "--verify-signatures")
        {
            eprintln!("warning: ignoring --verify-signatures for rebase");
        }
        // A fork already contained in the fetched history is redundant.
        // Otherwise do not replay commits discarded by an upstream rewind.
        let upstream = match fork {
            Some(id) if !graph.is_ancestor(id, next)? => id,
            _ => next,
        };
        for (arg, id) in opts.rebase_args.iter_mut().rev().zip([upstream, next]) {
            *arg = id.to_string().into();
        }
        check_head(ctx, &head.name, Some(before))?;
        rebase::execute(ctx, &opts.rebase_args, &action, deferred, checked.upkeep())
    } else {
        merge::pull::<H>(ctx, checked, &action, opts.recurse, (&head.name, Some(before)), &published)
            .map_err(after_fetch)
    }
}
