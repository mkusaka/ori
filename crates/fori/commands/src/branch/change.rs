mod deletion;
mod merged;
mod protected;
pub(crate) use protected::{in_use_batch, in_use_rebase_batch};
mod recursive;
mod relocate;
mod start;
pub(crate) use start::check_origins;
pub(crate) mod tracking;
use crate::{Context, ExitStatus, config, effects::refs, for_each_ref::tracking as upstream, ranges, revision};
use fori_core::{Error, HashKind, Result};
use fori_refs::{Follow, RefName, RefStore, Target};
use std::path::PathBuf;
use tracking::Mode;

pub(crate) fn branch_name(ctx: &Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
    with_advice(ctx, crate::refs::branch_name(ctx, input))
}

fn with_advice(ctx: &Context<'_>, result: Result<Vec<u8>>) -> Result<Vec<u8>> {
    match result {
        Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg.ends_with("is not a valid branch name")) => {
            syntax_error(ctx, e)
        }
        result => result,
    }
}

fn syntax_error<T>(ctx: &Context<'_>, error: Error) -> Result<T> {
    if !ctx.repo.config.boolean("advice.refsyntax", true)? {
        return Err(error);
    }
    let disable = if ctx.repo.config.raw("advice.refsyntax").is_none() {
        "\nhint: Disable this message with \"git config set --global advice.refSyntax false\""
    } else {
        ""
    };
    Err(Error::invalid(format!("{error}\nhint: See 'git help check-ref-format'{disable}")))
}

// -t consumes the rest of its cluster, never the following word.
pub(crate) fn short_track(value: &[u8]) -> Option<Mode> {
    match value {
        b"" | b"direct" => Some(Mode::Direct),
        b"inherit" => Some(Mode::Inherit),
        _ => None,
    }
}

pub(crate) fn invalid_track() -> Result<ExitStatus> {
    eprintln!("error: option `--track' expects \"direct\" or \"inherit\"");
    Ok(ExitStatus::Usage)
}

#[derive(Default)]
pub(super) struct Options<'a> {
    pub(super) recurse: Option<bool>,
    pub(super) delete: bool,
    pub(super) remote: bool,
    pub(super) merged: Vec<&'a [u8]>,
    pub(super) dry: bool,
    pub(super) rename: bool,
    pub(super) copy: bool,
    pub(super) force: bool,
    pub(super) log: bool,
    pub(super) quiet: bool,
    pub(super) track: Mode,
    pub(super) upstream: Option<&'a [u8]>,
    pub(super) unset: bool,
    pub(super) describe: bool,
    pub(super) names: Vec<&'a [u8]>,
}

impl Options<'_> {
    fn push_operands(&self) -> bool {
        self.names.iter().any(|name| super::branch_marks(name).any(|(_, push, _)| push))
    }

    fn upstream_operands(&self) -> bool {
        self.names.iter().any(|name| super::branch_marks(name).any(|(_, push, _)| !push))
    }

    pub(super) fn actions(&self) -> usize {
        [
            self.delete,
            self.rename,
            self.copy,
            self.describe,
            self.upstream.is_some(),
            self.unset,
            !self.merged.is_empty(),
        ]
        .into_iter()
        .filter(|active| *active)
        .count()
    }
}

pub(super) fn upstream_target<'a, H: HashKind>(
    records: &'a [upstream::Tracking<'_>],
    store: &dyn RefStore<H>,
    short: &[u8],
) -> Result<&'a [u8]> {
    let Some(record) = upstream::find(records, short) else {
        let full = [b"refs/heads/".as_slice(), short].concat();
        let name = String::from_utf8_lossy(short);
        if upstream::target_id(store, &full)?.is_none() {
            return Err(Error::invalid(format!("no such branch: '{name}'")));
        }
        return Err(Error::invalid(format!("no upstream configured for branch '{name}'")));
    };
    let target = record.target.as_slice();
    if target.is_empty() {
        return Err(Error::invalid(format!(
            "upstream branch '{}' not stored as a remote-tracking branch",
            String::from_utf8_lossy(record.merge)
        )));
    }
    Ok(target)
}

fn selected_name<H: HashKind>(store: &dyn RefStore<H>, target: &[u8], prefix: &[u8]) -> Result<Option<Vec<u8>>> {
    if !target.starts_with(prefix) {
        return Ok(None);
    }
    // Branch marks expand to a short spelling, then the command adds its namespace.
    let name = upstream::short_name(store, target)?;
    let full = [prefix, name].concat();
    RefName::new(&full)?;
    Ok(Some(full))
}

// copy_branchname does not validate a new branch: a rejected mark is a literal lookup.
struct ConfigBranch<'a> {
    full: Vec<u8>,
    head: Vec<u8>,
    settings: Option<crate::for_each_ref::Selectors<'a>>,
}

impl<'a> ConfigBranch<'a> {
    fn read<H: HashKind>(ctx: &'a Context<'_>, store: &dyn RefStore<H>, opts: &Options<'_>) -> Result<Self> {
        let head = store.resolve(RefName::new(b"HEAD")?)?.name;
        let mut settings = None;
        let full = match opts.names.first() {
            None => head.clone(),
            Some(input) => {
                let full = expand_name(ctx, store, input, &mut settings, false)?
                    .unwrap_or_else(|| [b"refs/heads/".as_slice(), input].concat());
                // Only tracking calls branch_get, which treats HEAD as the current branch.
                if !opts.describe && matches!(full.as_slice(), b"refs/heads/HEAD" | b"refs/heads/") {
                    head.clone()
                } else {
                    full
                }
            }
        };
        Ok(Self { full, head, settings })
    }

    fn check<H: HashKind>(
        &mut self,
        ctx: &'a Context<'_>,
        store: &dyn RefStore<H>,
        opts: &Options<'_>,
        before: Option<fori_refs::Resolved<H>>,
    ) -> Result<()> {
        if let Some(&input) = opts.names.first() {
            check_selection(ctx, store, &mut self.settings, &self.head, &[(input, &self.full)])?;
        }
        if (opts.names.is_empty() || !opts.describe && matches!(opts.names.first().copied(), Some(b"" | b"HEAD")))
            && store.resolve(RefName::new(b"HEAD")?)?.name != self.head
        {
            return Err(Error::invalid("checkout changed during branch configuration"));
        }
        if let Some(before) = before
            && !existing(store, &self.full)?.is_some_and(|now| now.name == before.name && now.id == before.id)
        {
            return Err(Error::invalid("branch changed during configuration"));
        }
        Ok(())
    }
}

fn existing<H: HashKind>(store: &dyn RefStore<H>, full: &[u8]) -> Result<Option<fori_refs::Resolved<H>>> {
    let Ok(name) = RefName::new(full) else { return Ok(None) };
    match store.resolve(name) {
        Ok(target) => Ok(target.id.is_some().then_some(target)),
        Err(error) if crate::refs::unresolved(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, opts: &Options<'_>) -> Result<ExitStatus> {
    if !opts.dry {
        ctx.repo.layout.check_ref_writer()?;
    }
    if opts.names.is_empty() && (opts.rename || opts.copy || opts.delete) {
        return Err(Error::invalid("branch name required"));
    }
    let store = refs::store::<H>(ctx)?;
    if !opts.merged.is_empty() {
        return merged::run(ctx, &*store, opts);
    }
    if opts.rename || opts.copy {
        if opts.names.len() > 2 {
            return Err(Error::invalid(if opts.copy {
                "too many branches for a copy operation"
            } else {
                "too many arguments for a rename operation"
            }));
        }
        return relocate::run(ctx, &*store, opts);
    }
    if opts.describe {
        return description(ctx, &*store, opts);
    }
    if opts.upstream.is_some() || opts.unset {
        return tracking::update(ctx, &*store, opts);
    }
    if opts.delete {
        return delete(ctx, &*store, opts);
    }
    let recurse = opts.recurse.unwrap_or(
        ctx.repo.config.boolean("submodule.recurse", false)?
            && ctx.repo.config.boolean("submodule.propagatebranches", false)?,
    );
    let [short, rest @ ..] = opts.names.as_slice() else { return Ok(ExitStatus::Usage) };
    if rest.len() > 1 {
        return super::usage_error();
    }
    let input = *short;
    let mut settings = None;
    let selector = input.windows(2).any(|s| s == b"@{");
    let head_name = RefName::new(b"HEAD")?;
    let head = store.resolve(head_name)?;
    let full = if selector {
        let expanded = expand_name(ctx, &*store, input, &mut settings, false)?.unwrap_or_default();
        with_advice(ctx, crate::refs::checked_branch(input, expanded))?
    } else {
        branch_name(ctx, input)?
    };
    let short = full.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("invalid branch"))?;
    let name = RefName::new(&full)?;
    let before = match store.read(name)? {
        Some(_) if !opts.force => {
            return Err(Error::invalid(format!("a branch named '{}' already exists", String::from_utf8_lossy(short))));
        }
        Some(first) => Some(protected::Reset::read(ctx, &*store, name, first, selector)?),
        None => None,
    };
    let existing = before.is_some();
    let unborn = if existing { Vec::new() } else { protected::Protected::unborn(ctx, &*store, &full)? };
    let start = rest.first().copied().unwrap_or_else(|| head.name.strip_prefix(b"refs/heads/").unwrap_or(b"HEAD"));
    let point = start::Start::<H>::read(ctx, short, start, opts.track)?;
    let id = point.commit;
    let prefix = if existing { b"branch: Reset to ".as_slice() } else { b"branch: Created from " };
    let update = if existing {
        refs::Update::Unconditional { reason: refs::Replace::ForceBranch(id) }
    } else {
        refs::Update::Observed { target: id, expected: None }
    };
    let message = [prefix, start].concat();
    let edit = update.edit(name, if existing { Follow::Dereference } else { Follow::NoDeref }, &message);
    let mut check = || {
        if rest.is_empty() && store.resolve(head_name)?.name != head.name {
            return Err(Error::invalid("checkout changed during branch creation"));
        }
        point.check(ctx)?;
        if let Some(plan) = &point.tracking {
            plan.check_source(ctx, short, false)?;
        }
        if selector {
            check_selection(ctx, &*store, &mut settings, &head.name, &[(input, &full)])?;
        }
        if let Some(expected) = &before {
            let changed = || Error::invalid("branch changed during force update");
            let first = store.read(name)?.ok_or_else(changed)?;
            if protected::Reset::read(ctx, &*store, name, first, selector)? != *expected {
                return Err(changed());
            }
        } else if protected::Protected::unborn(ctx, &*store, &full)? != unborn {
            return Err(Error::invalid("checkout changed during branch creation"));
        }
        Ok(())
    };
    if recurse {
        let mut children = Vec::new();
        let upstream = if opts.track == Mode::None { None } else { point.upstream() };
        recursive::plan(ctx, id, opts, short, upstream, &mut children, 0)?;
        refs::publish_with(ctx, &*store, &[edit], opts.log, || {
            check()?;
            recursive::publish(&mut children, name, opts.log, &ctx.overrides, &mut check)
        })?;
        if let Some(plan) = point.tracking {
            let status = plan.install_branch(ctx, short, opts.quiet)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
        return recursive::finish(ctx, children, short, opts.quiet);
    }
    refs::publish_named_with(ctx, &*store, edit, opts.log, check)?;
    if let Some(plan) = point.tracking {
        return plan.install_branch(ctx, short, opts.quiet);
    }
    Ok(ExitStatus::Success)
}

// Even a skipped operand can register a remote and change a later push mark.
enum Selection<'a> {
    Operand(&'a [u8], Option<Vec<u8>>),
    MergeRemote(Vec<u8>, &'a [u8]),
}

// Deletion looks up an existing name, not a proposed branch. In particular,
// an unavailable prior checkout is a miss, not a fatal creation error.
fn deletion_name<'a, H: HashKind>(
    config: &fori_repo::Config,
    records: &[upstream::Tracking<'a>],
    mut mappings: Option<&mut crate::for_each_ref::Selectors<'a>>,
    store: &dyn RefStore<H>,
    input: &[u8],
    prefix: &[u8],
    mut warned: Option<&mut std::collections::BTreeSet<Vec<u8>>>,
) -> Result<Option<Vec<u8>>> {
    copy_name(store, input, prefix, |branch, push| {
        let short = super::mark_branch(store, branch)?;
        let mut record = upstream::find(records, &short).cloned();
        if let Some(row) = &mut record {
            let warn = warned.as_deref_mut().is_some_and(|seen| seen.insert(row.owner.to_vec()));
            row.resolve_mark(config, store, warn)?;
        }
        let records = record.as_slice();
        let target = match mappings.as_deref_mut() {
            Some(pass) => super::mark_target(pass, records, store, &short, push)?,
            None if !push => upstream_target(records, store, &short)?,
            None => return Err(Error::invalid("missing push selector state")),
        };
        selected_name(store, target, prefix)
    })
}

pub(crate) fn check_name<H: HashKind>(ctx: &Context<'_>, input: &[u8]) -> Result<Option<Vec<u8>>> {
    let store = revision::refs::<H>(&ctx.repo.layout)?;
    expand_name(ctx, &*store, input, &mut None, true)
}

// Replay in operand order: resolving one push mark can register a remote for the next.
fn check_selection<'a, H: HashKind>(
    ctx: &'a Context<'_>,
    store: &dyn RefStore<H>,
    settings: &mut Option<crate::for_each_ref::Selectors<'a>>,
    head: &[u8],
    operands: &[(&[u8], &[u8])],
) -> Result<()> {
    let marks = || operands.iter().flat_map(|(input, _)| super::branch_marks(input));
    if let Some(pass) = settings {
        let push = marks().any(|(_, push, _)| push);
        if !deletion::unchanged(ctx, &Default::default(), true, true, push)? {
            return Err(Error::invalid("branch configuration changed during selection"));
        }
        pass.restart();
    }
    if marks().any(|(branch, _, _)| matches!(branch, b"" | b"HEAD"))
        && store.resolve(RefName::new(b"HEAD")?)?.name != head
    {
        return Err(Error::invalid("checkout changed during branch selection"));
    }
    for &(input, expected) in operands {
        if input.windows(2).any(|s| s == b"@{")
            && expand_name(ctx, store, input, settings, false)?.as_deref() != Some(expected)
        {
            return Err(Error::invalid("branch selector changed during publication"));
        }
    }
    Ok(())
}

fn expand_name<'a, H: HashKind>(
    ctx: &'a Context<'_>,
    store: &dyn RefStore<H>,
    input: &[u8],
    settings: &mut Option<crate::for_each_ref::Selectors<'a>>,
    validation: bool,
) -> Result<Option<Vec<u8>>> {
    let prefix = b"refs/heads/".as_slice();
    let warn = settings.is_none();
    copy_name(store, input, prefix, |branch, push| {
        if push && !validation {
            deletion::check_push_sources(&ctx.repo)?;
        }
        let pass = match settings {
            Some(pass) => pass,
            None if validation => settings.insert(crate::for_each_ref::Selectors::for_validation(&ctx.repo)?),
            None => settings.insert(crate::for_each_ref::Selectors::read(&ctx.repo)?),
        };
        let short = super::mark_branch(store, branch)?;
        let records = upstream::read_for(&ctx.repo.config, store, &short, warn)?;
        let target = super::mark_target(pass, &records, store, &short, push)?;
        if !target.starts_with(prefix) {
            return Ok(None);
        }
        Ok(Some([prefix, upstream::short_name(store, target)?].concat()))
    })
}

// Like copy_branchname, expand a previous checkout before looking for a mark.
// Defer remote configuration until the mark is actually interpreted.
fn copy_name<H: HashKind>(
    store: &dyn RefStore<H>,
    input: &[u8],
    prefix: &[u8],
    mut resolve: impl FnMut(&[u8], bool) -> Result<Option<Vec<u8>>>,
) -> Result<Option<Vec<u8>>> {
    let expanded;
    let name = if prefix == b"refs/heads/"
        && let Some(end) = input.iter().position(|&b| b == b'}')
        && let Some(index) = super::previous_index(&input[..=end])
    {
        let Some(previous) = crate::refs::previous_in(store, index)? else { return Ok(None) };
        RefName::new(&[prefix, &previous].concat())?;
        expanded = [previous.as_slice(), &input[end + 1..]].concat();
        expanded.as_slice()
    } else {
        input
    };
    let mut rejected = false;
    for (branch, push, suffix) in super::branch_marks(name) {
        if let Some(mut full) = resolve(branch, push)? {
            full.extend_from_slice(suffix);
            return Ok(Some(full));
        }
        rejected = true;
    }
    Ok((!rejected && !name.contains(&b':')).then(|| [prefix, name].concat()))
}

fn delete<H: HashKind>(ctx: &mut Context<'_>, store: &dyn RefStore<H>, opts: &Options<'_>) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    let head = store.resolve(RefName::new(b"HEAD")?)?;
    let mut result = ExitStatus::Success;
    let mut names = Vec::new();
    let mut observed = Vec::new();
    let mut selectors = Vec::new();
    let mut messages = Vec::new();
    let protected = protected::Protected::read(ctx, store, None)?;
    let push = opts.push_operands();
    let marks = push || opts.upstream_operands();
    let mut mappings = if push {
        deletion::check_push_sources(&ctx.repo)?;
        Some(crate::for_each_ref::Selectors::read(&ctx.repo)?)
    } else {
        None
    };
    let mut checked = marks;
    if marks && !push {
        crate::transfer::config::check_services(&ctx.repo.config, Some(&ctx.repo.layout))?;
    }
    let upstreams = if marks || !opts.force && !opts.remote { upstream::read(&ctx.repo.config)? } else { Vec::new() };
    let mut bases = std::collections::BTreeMap::new();
    let mut local = std::collections::BTreeMap::new();
    let mut warned = std::collections::BTreeSet::new();
    let mut check_checkout = marks;
    let mut scratch = Vec::new();
    let mut history = None;
    let prefix = if opts.remote { b"refs/remotes/".as_slice() } else { b"refs/heads/" };
    let kind = if opts.remote { "remote-tracking branch" } else { "branch" };
    for &short in &opts.names {
        let full = if short.windows(2).any(|s| s == b"@{") {
            let selected = deletion_name(
                &ctx.repo.config,
                &upstreams,
                mappings.as_mut(),
                store,
                short,
                prefix,
                Some(&mut warned),
            )?;
            selectors.push(Selection::Operand(short, selected.clone()));
            let Some(full) = selected else {
                eprintln!("error: {kind} '{}' not found", String::from_utf8_lossy(short));
                result = ExitStatus::Failure;
                continue;
            };
            full
        } else {
            [prefix, short].concat()
        };
        let short = full.strip_prefix(prefix).ok_or_else(|| Error::invalid("invalid branch"))?;
        let Ok(name) = RefName::for_deletion(&full) else {
            eprintln!("error: {kind} '{}' not found", String::from_utf8_lossy(short));
            result = ExitStatus::Failure;
            continue;
        };
        let broken = RefName::new(&full).is_err();
        let merge_check = !broken && !opts.force && !opts.remote;
        // branch_get("HEAD") selects the checkout for tracking, not for deletion.
        let owner = if short == b"HEAD" { head.name.strip_prefix(b"refs/heads/") } else { Some(short) };
        let tracked = owner.filter(|_| merge_check).and_then(|b| upstream::find(&upstreams, b));
        if push && let Some(row) = tracked {
            // A missing or occupied branch can become eligible while we wait for locks.
            selectors.push(Selection::MergeRemote(full.clone(), row.remote));
        }
        if let Some((path, bisect)) = protected.get(&full)? {
            let reason = if bisect { " for bisect" } else { "" };
            eprintln!(
                "error: cannot delete branch '{}' used by worktree at '{}'{reason}",
                String::from_utf8_lossy(short),
                path.display()
            );
            result = ExitStatus::Failure;
            continue;
        }
        let target = match store.read(name)? {
            Some(target) => target,
            None => {
                eprintln!("error: {kind} '{}' not found", String::from_utf8_lossy(short));
                result = ExitStatus::Failure;
                continue;
            }
        };
        let mut merge_evidence = None;
        if let Target::Direct(id, _) = target
            && merge_check
        {
            // Missing, checked-out and forced branches do not need remote resolution.
            if !checked {
                crate::transfer::config::check_services(&ctx.repo.config, Some(&ctx.repo.layout))?;
                checked = true;
            }
            check_checkout |= short == b"HEAD";
            if let (Some(pass), Some(row)) = (&mut mappings, tracked) {
                pass.register(row.remote);
            }
            // Only an eligible tip needs a merge base. Cache local spellings, not
            // resolutions of every configured branch in the repository.
            let base = if let Some(row) = tracked {
                let warn = warned.insert(row.owner.to_vec());
                let base = if row.needs_lookup() {
                    use std::collections::btree_map::Entry;
                    let target = match local.entry(row.merge) {
                        Entry::Occupied(slot) => slot.into_mut(),
                        Entry::Vacant(slot) => {
                            slot.insert(upstream::LocalTarget::read(&ctx.repo.config, store, row.merge)?)
                        }
                    };
                    if warn {
                        for key in &target.dangling {
                            upstream::warn_dangling(key);
                        }
                    }
                    // A dangling literal falls back to HEAD. Replay the failed lookup too.
                    (!target.dangling.contains(&target.name)).then_some(target.name.as_slice())
                } else {
                    (!row.target.is_empty()).then_some(row.target.as_slice())
                };
                if warn {
                    row.warn_additional(&ctx.repo.config, store)?;
                }
                base
            } else {
                None
            };
            let upstream = base
                .map(|target| {
                    let name =
                        upstream::candidate(target).ok_or_else(|| Error::unsupported("special upstream name"))?;
                    store.resolve(name)
                })
                .transpose()?;
            let raw = upstream.as_ref().and_then(|r| r.id);
            let tip = raw
                .map(|id| {
                    ranges::peel(&objects, id, &mut scratch)?
                        .ok_or_else(|| Error::invalid(format!("object {id} is not a commit")))
                })
                .transpose()?;
            let walk = match &mut history {
                Some(walk) => walk,
                None => history.insert(ranges::history(ctx, &objects)?),
            };
            let merged = tip.or(head.id).map(|base| walk.is_ancestor(id, base)).transpose()?.unwrap_or(false);
            let label = String::from_utf8_lossy(short);
            if let (Some(base), Some(current), Some(reference)) = (tip, head.id, &upstream)
                && base != current
                && walk.is_ancestor(id, current)? != merged
            {
                let name = String::from_utf8_lossy(&reference.name);
                if merged {
                    eprintln!(
                        "warning: deleting branch '{label}' that has been merged to\n         '{name}', but not yet merged to HEAD"
                    );
                } else {
                    eprintln!(
                        "warning: not deleting branch '{label}' that is not yet merged to\n         '{name}', even though it is merged to HEAD"
                    );
                }
            }
            merge_evidence = Some(merged);
            if crate::deletion::branch(false, true, merge_evidence) {
                if let Some(base) = base
                    && bases.insert(base.to_vec(), raw).is_some_and(|prior| prior != raw)
                {
                    return Err(Error::invalid("merge target changed during branch deletion"));
                }
                if tip.is_none() {
                    bases.insert(b"HEAD".to_vec(), head.id);
                }
            } else {
                eprintln!("error: the branch '{label}' is not fully merged");
                if ctx.repo.config.boolean("advice.forcedeletebranch", true)? {
                    eprintln!("hint: If you are sure you want to delete it, run 'git branch -D {label}'");
                    if ctx.repo.config.raw("advice.forcedeletebranch").is_none() {
                        eprintln!(
                            "hint: Disable this message with \"git config set --global advice.forceDeleteBranch false\""
                        );
                    }
                }
                result = ExitStatus::Failure;
                continue;
            }
        }
        if !opts.quiet {
            let hex;
            let previous = match &target {
                Target::Symbolic(s) => s.as_slice(),
                Target::Direct(..) if broken => b"broken",
                Target::Direct(id, _) => {
                    hex = id.hex();
                    revision::abbreviated(&objects, *id, &hex, minimum)?
                }
            };
            messages.push([b"Deleted ".as_slice(), kind.as_bytes(), b" ", short, b" (was ", previous, b")."].concat());
        }
        names.push(refs::UnconditionalDelete(full));
        observed.push((target, merge_evidence));
    }
    if crate::refs::duplicate_deletion(&names) {
        return Ok(ExitStatus::Failure);
    }
    // Keep the hook's null old ID, but recheck tips, checkouts and merge evidence under the branch locks.
    if !deletion::publish(ctx, store, &names, opts, || {
        let occupied = protected::Protected::read(ctx, store, None)?;
        if let Some(pass) = &mut mappings {
            deletion::check_push_sources(&ctx.repo)?;
            pass.restart();
        }
        for event in selectors {
            match event {
                Selection::Operand(input, expected) => {
                    if deletion_name(&ctx.repo.config, &upstreams, mappings.as_mut(), store, input, prefix, None)?
                        != expected
                    {
                        return Err(Error::invalid("branch selector changed during deletion"));
                    }
                }
                Selection::MergeRemote(name, remote) => {
                    if let Some(pass) = &mut mappings
                        && occupied.get(&name)?.is_none()
                        && matches!(store.read(RefName::new(&name)?)?, Some(Target::Direct(..)))
                    {
                        pass.register(remote);
                    }
                }
            }
        }
        for (&merge, expected) in &local {
            if upstream::LocalTarget::read(&ctx.repo.config, store, merge)? != *expected {
                return Err(Error::invalid("local upstream changed during branch deletion"));
            }
        }
        if check_checkout && store.resolve(RefName::new(b"HEAD")?)?.name != head.name {
            return Err(Error::invalid("checkout changed during branch deletion"));
        }
        for (base, &expected) in &bases {
            if upstream::target_id(store, base)? != expected {
                return Err(Error::invalid("merge target changed during branch deletion"));
            }
        }
        for (refs::UnconditionalDelete(name), (target, merged)) in names.iter().zip(&observed) {
            let unchanged = store.read(RefName::for_deletion(name)?)?.as_ref() == Some(target);
            let checked_out = unchanged && occupied.get(name)?.is_some();
            if !crate::deletion::branch(checked_out, unchanged, *merged) {
                return Err(Error::invalid("branch changed or checked out during deletion"));
            }
        }
        Ok(())
    })? {
        return Ok(ExitStatus::Failure);
    }
    for message in messages {
        ctx.line(&message)?;
    }
    Ok(result)
}

fn description<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, opts: &Options<'_>) -> Result<ExitStatus> {
    use config::editor;
    if opts.names.len() > 1 {
        return Err(Error::invalid("cannot edit description of more than one branch"));
    }
    let mut branch = ConfigBranch::read(ctx, store, opts)?;
    let short = branch
        .full
        .strip_prefix(b"refs/heads/")
        .ok_or_else(|| Error::invalid("cannot give description to detached HEAD"))?;
    let Some(before) = existing(store, &branch.full)? else {
        if opts.names.is_empty() || in_use(ctx, store, &branch.full)?.is_some() {
            eprintln!("error: no commit on branch '{}' yet", String::from_utf8_lossy(short));
        } else {
            eprintln!("error: no branch named '{}'", String::from_utf8_lossy(short));
        }
        return Ok(ExitStatus::Failure);
    };
    let key = [b"branch.".as_slice(), short, b".description"].concat();
    let old = ctx.repo.config.entries().rev().find(|(_, k, _)| *k == key).and_then(|(_, _, v)| v);
    let mut template = old.unwrap_or_default().to_vec();
    if !template.ends_with(b"\n") {
        template.push(b'\n');
    }
    let c = editor::comment(ctx)?;
    // Git builtin/branch.c:edit_branch_description.
    template.extend_from_slice(
        &[
            c,
            b" Please edit the description for the branch\n",
            c,
            b"   ",
            short,
            b"\n",
            c,
            b" Lines starting with '",
            c,
            b"' will be stripped.\n",
        ]
        .concat(),
    );
    let raw = match editor::edit(ctx, "EDIT_DESCRIPTION", &template) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("error: {e}");
            return Ok(ExitStatus::Failure);
        }
    };
    let mut value = Vec::new();
    editor::strip(&raw, Some(c), &mut value);
    if !value.is_empty() || old.is_some() {
        branch.check(ctx, store, opts, Some(before))?;
        let edit = config::LocalPair::ReplaceAll(&key, (!value.is_empty()).then_some(value.as_slice()));
        config::set_local_checked(ctx, &[edit])?;
    }
    Ok(ExitStatus::Success)
}

pub(crate) fn in_use<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    branch: &[u8],
) -> Result<Option<(PathBuf, bool)>> {
    protected::Protected::read(ctx, store, None)?.get(branch)
}
