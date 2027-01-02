use super::{
    Input, checkout, integrate,
    options::{self, FastForward, Options},
};
use crate::{
    Context, ExitStatus,
    effects::{hooks::Hook, refs, sequence},
    pull::autostash::Saved,
    ranges, revision, stage, switch,
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    crate::commit::warn_auto(ctx);
    match ctx.repo.layout.format {
        Format::Sha1 => standalone::<Sha1>(ctx, args),
        Format::Sha256 => standalone::<Sha256>(ctx, args),
    }
}

pub(crate) struct PullDefaults(Vec<OsString>);

pub(crate) struct CheckedPull<'a> {
    opts: Options<'a>,
    diff: Option<crate::diff_tree::LogDiff>,
}

pub(crate) fn preflight_pull(ctx: &Context<'_>, branch: &[u8]) -> Result<PullDefaults> {
    options::branch(ctx, branch).map(PullDefaults)
}

impl PullDefaults {
    pub(crate) fn check<'a, H: HashKind>(
        &'a self,
        ctx: &Context<'_>,
        args: &'a [OsString],
        verify_initial: bool,
    ) -> Result<CheckedPull<'a>> {
        let opts = options::parse(ctx, &self.0, args, || Err(Error::invalid("missing pull merge target")))?;
        if requires_staged_refusal(&opts) {
            return Err(Error::unsupported("pull merge strategy"));
        }
        if opts.verify_signatures || verify_initial {
            crate::signature::preflight_paths(ctx)?;
        }
        if opts.commit && ctx.repo.config.get("i18n.commitencoding").is_some() {
            return Err(Error::unsupported("merge commit encoding"));
        }
        let diff = (opts.stat && !opts.quiet).then(|| super::stat::prepare(ctx, opts.compact)).transpose()?;
        crate::rerere::enabled(ctx)?;
        let snapshot = pending_index::<H>(ctx, false, "Pulling", opts.autostash)?;
        if ctx.repo.config.boolean("core.sparsecheckout", false)? {
            let index = &snapshot.index;
            if opts.ours || opts.squash || opts.autostash || !opts.methods.is_empty() || opts.ff == FastForward::Never {
                return Err(Error::unsupported("sparse pull strategy"));
            }
            super::preflight::index(ctx, index)?;
        } else if opts.ff == FastForward::Only && !opts.autostash {
            super::preflight::fetch_before_ff_only(ctx, &snapshot.index)?;
        } else {
            super::preflight::checked_index(ctx, &snapshot.index, true)?;
        }
        Ok(CheckedPull { opts, diff })
    }
}

impl CheckedPull<'_> {
    pub(crate) fn upkeep(self) -> Option<crate::commit::Auto> {
        self.opts.upkeep
    }

    pub(crate) fn verify_initial<H: HashKind>(
        mut self,
        ctx: &mut Context<'_>,
        objects: &fori_odb::ObjectStore<H>,
        next: Id<H>,
    ) -> Result<Id<H>> {
        self.opts.verify_signatures = true;
        let replacements = ranges::replacements(ctx)?;
        super::verify::tips(ctx, objects, &self.opts, &replacements, &[next])?;
        replacements.resolve(next)
    }
}

pub(crate) fn pull<H: HashKind>(
    ctx: &mut Context<'_>,
    checked: CheckedPull<'_>,
    action: &[u8],
    recursive: bool,
    expected: (&[u8], Option<Id<H>>),
    receipt: &[u8],
) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    let resolved = store.resolve(RefName::new(b"HEAD")?)?;
    if (resolved.name.as_slice(), resolved.id) != expected {
        return Err(Error::invalid("HEAD changed during pull"));
    }
    let mut opts = checked.opts;
    opts.action = Some(action);
    execute(ctx, store, resolved, opts, checked.diff, recursive, Some(receipt))
}

fn requires_staged_refusal(opts: &Options<'_>) -> bool {
    opts.methods.len() > 1 || opts.methods.iter().any(|s| matches!(*s, b"resolve" | b"octopus"))
}

fn failed_strategy<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    backup: Option<Id<H>>,
    opts: &Options<'_>,
    octopus: bool,
) -> Result<ExitStatus> {
    if opts.methods.len() > 1 {
        for method in &opts.methods {
            ctx.line(&[b"Trying merge strategy ".as_slice(), method, b"..."].concat())?;
        }
        eprintln!("No merge strategy handled the merge.");
    } else {
        let method = opts.methods.first().copied().unwrap_or(if octopus { b"octopus" } else { b"ort" });
        eprintln!("Merge with strategy {} failed.", String::from_utf8_lossy(method));
    }
    // Checkout refused before replacing any path. Leave the originals
    // untouched rather than resetting them and applying the backup, but
    // publish the same AUTO_MERGE tree as stash apply --index.
    if let Some(id) = backup {
        let mut raw = Vec::new();
        objects.read(&id, &mut raw)?;
        let stash = fori_history::Commit::<H>::parse(&raw)?;
        let tree = stash.tree;
        let mut parents = stash.parents();
        let base = parents.next().ok_or_else(|| Error::corrupt("missing stash parent"))?;
        let index = parents.next().ok_or_else(|| Error::corrupt("missing stash index"))?;
        let index_tree = revision::tree(objects, index, &mut Vec::new())?;
        let staged = revision::tree(objects, base, &mut Vec::new())? != index_tree;
        sequence::restore_backup(ctx, objects, index_tree, tree, staged)?;
    } else {
        // Git's restore_state runs read-tree --reset even without a stash.
        // Repair only the cache, never reset a peer's staged or worktree edits.
        let base = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if base.index.extension(b"sdir").is_none()
            && base.index.cache_tree()?.is_some_and(|tree| tree.valid.is_none())
            && base.index.conflicts().next().is_none()
            && let Some(tip) = revision::head::<H>(&ctx.repo.layout)?.id
        {
            let tree = revision::tree(objects, tip, &mut Vec::new())?;
            let store = stage::Store(objects).materialize(ctx)?;
            if store.can_skip_subtrees()
                && fori_diff::merge::staged_paths(&store, tree, &base.index)?.is_empty()
                && let Some(lock) = crate::effects::index::LockedIndex::optional(ctx, base)
            {
                let updates = crate::effects::index::Updates::for_image(lock.base());
                let mut checked = lock.check(ctx, updates)?;
                checked.prime(ctx, &crate::read_tree::unpack(&store, Some(tree), |_, _| Ok(()))?)?;
                checked.refresh(ctx)?;
            }
        }
    }
    Ok(ExitStatus::Code(2))
}

mod octopus;
type Fetched<H> = Vec<(Id<H>, Vec<u8>)>;
fn fetched<H: HashKind>(raw: &[u8]) -> Result<Fetched<H>> {
    let mut selected = Vec::new();
    for line in raw.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
        let mut fields = line.splitn(3, |b| *b == b'\t');
        let id = Id::parse(fields.next().unwrap_or_default())?;
        match fields.next() {
            Some(b"not-for-merge") => continue,
            Some(b"") => {}
            _ => return Err(Error::invalid("malformed FETCH_HEAD")),
        }
        let description = fields.next().ok_or_else(|| Error::invalid("missing FETCH_HEAD description"))?;
        if selected.len() >= 64 {
            return Err(Error::unsupported("more than 64 octopus heads"));
        }
        selected.push((id, description.to_vec()));
    }
    if selected.is_empty() {
        return Err(Error::invalid("no merge head in FETCH_HEAD"));
    }
    Ok(selected)
}

fn source<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn fori_refs::RefStore<H>,
    objects: &fori_odb::ObjectStore<H>,
    name: &[u8],
) -> Result<Option<revision::Revision<H>>> {
    let resolved = if name.starts_with(b":/") {
        ranges::commit(ctx, objects, name).map(|id| revision::Revision { id, name: None, mode: None })
    } else {
        revision::resolve_as::<H>(ctx, name, revision::ambiguity::Hint::Committish, false)
    };
    match resolved {
        Err(e) if revision::unresolved_operand(&e) => (),
        result => return result.map(Some),
    }

    let mut suggestions = Vec::new();
    ranges::ref_pages(store, b"refs/remotes/", |page| {
        for row in page.rows() {
            if row.name.rsplit(|&c| c == b'/').next() == Some(name) {
                suggestions.push(crate::update_ref::shorten(store, row.name)?.to_vec());
            }
        }
        Ok(())
    })?;
    eprintln!("merge: {} - not something we can merge", String::from_utf8_lossy(name));
    match suggestions.len() {
        0 => (),
        1 => eprintln!("\nDid you mean this?"),
        _ => eprintln!("\nDid you mean one of these?"),
    }
    for suggestion in suggestions {
        eprintln!("\t{}", String::from_utf8_lossy(&suggestion));
    }
    Ok(None)
}

fn report_collision(path: &[u8]) {
    eprintln!("error: untracked working tree file '{}' would be overwritten by merge", String::from_utf8_lossy(path));
}

fn original<H: HashKind>(ctx: &Context<'_>, store: &dyn fori_refs::RefStore<H>, before: Id<H>) -> Result<()> {
    let edit = Edit {
        name: RefName::new(b"ORIG_HEAD")?,
        change: Change::Set(before),
        // ORIG_HEAD records the observed tip; only HEAD is a compare-and-swap.
        expected: Expected::Any,
        follow: Follow::Dereference,
        message: b"updating ORIG_HEAD",
    };
    refs::publish(ctx, store, &[edit], false)
}

fn pending_index<H: HashKind>(
    ctx: &Context<'_>,
    pull: bool,
    action: &str,
    autostash: bool,
) -> Result<stage::Snapshot<H>> {
    let layout = &ctx.repo.layout;
    let store = refs::store::<H>(ctx)?;
    if !pull && let Some(id) = store.resolve(RefName::new(b"MERGE_AUTOSTASH")?)?.id {
        return Err(crate::stash::Recovery::pending("MERGE_AUTOSTASH", id));
    }
    let snapshot = stage::Snapshot::<H>::read(&layout.index_file)?;
    let advice = ctx.repo.config.boolean("advice.resolveconflict", true)?;
    if snapshot.index.conflicts().len() > 0 {
        eprintln!("error: {action} is not possible because you have unmerged files.");
        if autostash && store.resolve(RefName::new(b"refs/stash")?)?.id.is_some() {
            eprintln!("hint: If a previous autostash conflicted, check 'git stash list' for saved changes.");
        }
        if advice {
            eprintln!(
                "hint: Fix them up in the work tree, and then use 'git add/rm <file>'\nhint: as appropriate to mark resolution and make a commit."
            );
        }
        return Err(Error::invalid("Exiting because of an unresolved conflict."));
    }
    let marker = layout.git_dir.join("MERGE_HEAD");
    let hint = if advice { "\nPlease, commit your changes before you merge." } else { "" };
    if marker.try_exists().map_err(|e| Error::io("stat", marker, e))? {
        return Err(Error::invalid(format!("You have not concluded your merge (MERGE_HEAD exists).{hint}")));
    }
    // Unlike MERGE_HEAD, CHERRY_PICK_HEAD lives in the reference backend.
    if store.read(RefName::new(b"CHERRY_PICK_HEAD")?)?.is_some() {
        return Err(Error::invalid(format!(
            "You have not concluded your cherry-pick (CHERRY_PICK_HEAD exists).{hint}"
        )));
    }
    if store.read(RefName::new(b"REVERT_HEAD")?)?.is_some() {
        return Err(Error::unsupported("operation in progress"));
    }
    Ok(snapshot)
}
fn standalone<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    let head = RefName::new(b"HEAD")?;
    let resolved = store.resolve(head)?;
    let defaults = options::branch(ctx, &resolved.name)?;
    if let [arg] = args
        && arg == "--continue"
    {
        let upkeep = crate::commit::Auto::settings(ctx)?;
        return crate::sequence::continue_merge(ctx, &*store, upkeep, false);
    }
    if let [arg] = args
        && (arg == "--quit" || arg == "--abort")
    {
        let saved = store.resolve(RefName::new(b"MERGE_AUTOSTASH")?)?.id;
        if arg == "--abort" {
            if !ctx.repo.layout.git_dir.join("MERGE_HEAD").exists() {
                return Err(Error::invalid("There is no merge to abort (MERGE_HEAD missing)."));
            }
            if let Some(id) = saved {
                let head = store.resolve(RefName::new(b"HEAD")?)?.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
                let objects = ctx.objects::<H>()?;
                let tree = revision::tree(&objects, head, &mut Vec::new())?;
                let restore = super::restore::Restore::plan(ctx, &objects, id, tree)?;
                restore.detach(ctx, &*store)?;
                let status = crate::reset::run(ctx, &[OsString::from("--merge")])?;
                if status == ExitStatus::Success {
                    restore.apply(ctx, &objects, &*store)?;
                }
                return Ok(status);
            }
            return crate::reset::run(ctx, &[OsString::from("--merge")]);
        }
        let saved = saved.map(|id| Saved::resume(ctx, id)).transpose()?;
        sequence::finish_merge(ctx, &*store)?;
        if let Some(saved) = saved {
            saved.save(ctx)?;
        }
        return Ok(ExitStatus::Success);
    }
    let targets = &mut Vec::new();
    let opts = options::parse(ctx, &defaults, args, || {
        *targets = options::upstream(&ctx.repo.config, &*store, &resolved.name)?;
        Ok(targets)
    })?;
    execute(ctx, store, resolved, opts, None, false, None)
}

fn execute<H: HashKind>(
    ctx: &mut Context<'_>,
    store: Box<dyn fori_refs::RefStore<H>>,
    resolved: fori_refs::Resolved<H>,
    request: Options<'_>,
    prepared: Option<crate::diff_tree::LogDiff>,
    recursive: bool,
    receipt: Option<&[u8]>,
) -> Result<ExitStatus> {
    let mut opts: Options<'_> = request;
    let action = opts.action;
    let diffstat = |ctx: &Context<'_>| match prepared {
        Some(diff) => Ok(diff),
        None => super::stat::prepare(ctx, opts.compact),
    };
    let autostash = opts.autostash;
    let rerere = crate::rerere::enabled(ctx)?;
    if rerere && opts.rerere_auto == Some(true) {
        crate::working::check_write_config(ctx)?;
    }
    let objects = ctx.objects::<H>()?;
    let mut tips = match (opts.name, receipt) {
        (b"FETCH_HEAD", Some(raw)) => fetched::<H>(raw)?,
        (b"FETCH_HEAD", None) => fetched::<H>(&crate::bounded::fetch_head(ctx)?)?,
        _ => Vec::new(),
    };
    // If every fetched commit is already integrated, use the ordinary
    // up-to-date path (including ORIG_HEAD and operation-state checks).
    if tips.len() > 1
        && opts.other.is_empty()
        && !recursive
        && let Some(before) = resolved.id
    {
        let mut history = ranges::history(ctx, &objects)?;
        let mut integrated = true;
        for (id, _) in &tips {
            if objects.header(id)?.0 != fori_core::ObjectKind::Commit || !history.is_ancestor(*id, before)? {
                integrated = false;
                break;
            }
        }
        if integrated {
            tips.truncate(1);
        }
    }
    let hex;
    let action_text;
    let mut reduced = None;
    let group = if tips.len() > 1 || !opts.other.is_empty() {
        if recursive || (!tips.is_empty() && !opts.other.is_empty()) {
            return Err(Error::unsupported("recursive or mixed FETCH_HEAD octopus"));
        }
        let before = resolved.id.ok_or_else(|| Error::invalid("Cannot merge multiple branches into empty head."))?;
        let Some(group) = octopus::group(ctx, &*store, &objects, before, &resolved.name, &opts, tips)? else {
            return Ok(ExitStatus::Failure);
        };
        if opts.action.is_none() {
            let names = if group.names.is_empty() {
                group.raw.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ").into_bytes()
            } else {
                group.names.join(&b' ')
            };
            action_text = [b"merge ".as_slice(), &names].concat();
            opts.action = Some(&action_text);
        }
        if let [name] = group.names.as_slice() {
            opts.name = name;
            reduced = group.raw.first().copied();
            None
        } else {
            hex = group.raw.first().unwrap_or(&before).hex();
            opts.name = hex.as_bytes();
            if group.heads.len() == 1 {
                opts.message = Some(group.title);
                None
            } else {
                (!group.heads.is_empty()).then_some(group)
            }
        }
    } else {
        if let Some((id, description)) = tips.pop() {
            hex = id.hex();
            opts.name = hex.as_bytes();
            opts.fetched = Some(description);
        }
        None
    };
    let name = opts.name;
    if resolved.id.is_none() {
        if opts.squash {
            return Err(Error::invalid("Squash commit into empty head not supported yet"));
        }
        if opts.ff == FastForward::Never {
            return Err(Error::invalid("Non-fast-forward commit does not make sense into an empty head"));
        }
    }
    // Pin both the unpeeled tag and its commit once. Reading a moving ref
    // again could put a different object into MERGE_HEAD than we verified.
    let Some(source) = source(ctx, &*store, &objects, name)? else { return Ok(ExitStatus::Failure) };
    if reduced.is_some_and(|id| id != source.id) {
        return Err(Error::invalid("merge source changed during reduction"));
    }
    let (next, kind) = fori_history::peel(&objects, source.id, fori_history::Peel::Tags, &mut Vec::new())?;
    if kind != fori_core::ObjectKind::Commit {
        let name = String::from_utf8_lossy(name);
        eprintln!("error: {name}: expected commit type, but the object dereferences to {} type", kind.name());
        eprintln!("merge: {name} - not something we can merge");
        return Ok(ExitStatus::Failure);
    }
    // Keep logical parent IDs, but check out the same commit bytes we authenticate.
    let replacements = if opts.verify_signatures { ranges::replacements(ctx)? } else { Default::default() };
    let sparse_forward = group.is_none()
        && !opts.ours
        && !opts.squash
        && !autostash
        && !recursive
        && opts.methods.is_empty()
        && opts.ff != FastForward::Never
        && source.id == next
        && ctx.repo.config.boolean("core.sparsecheckout", false)?
        && match resolved.id {
            Some(before) => ranges::history(ctx, &objects)?.is_ancestor(before, next)?,
            None => false,
        };
    let sparse_merge = !sparse_forward
        && group.is_none()
        && !autostash
        && !recursive
        && opts.methods.len() <= 1
        && opts.ff != FastForward::Only
        && resolved.id.is_some()
        && ctx.repo.config.boolean("core.sparsecheckout", false)?;
    let snapshot = if sparse_merge || sparse_forward {
        let snapshot = pending_index::<H>(ctx, false, "Merging", autostash)?;
        super::preflight::sparse_merge(ctx, &snapshot.index)?;
        snapshot
    } else {
        let snapshot = pending_index::<H>(ctx, action.is_some(), "Merging", autostash)?;
        super::preflight::checked_index(ctx, &snapshot.index, action.is_some())?;
        snapshot
    };
    if requires_staged_refusal(&opts) && (autostash || resolved.id.is_none()) {
        return Err(Error::unsupported("merge strategy"));
    }
    let Some(before) = resolved.id else {
        // builtin/merge.c:read_empty uses read-tree -m -u from the empty
        // tree. It does not write ORIG_HEAD or run the post-merge hook.
        let tree = revision::tree(&objects, replacements.resolve(next)?, &mut Vec::new())?;
        let empty = fori_core::hash_object(fori_core::ObjectKind::Tree, b"")?;
        let mut plan = fori_diff::merge::Plan::default();
        plan.trees.insert(empty, Vec::new());
        super::preflight::target(ctx, &objects, empty, tree, Some(&plan))?;
        super::verify::tips(ctx, &objects, &opts, &replacements, &[next])?;
        if !switch::transition(
            ctx,
            &objects,
            None,
            tree,
            (switch::Operation::ReadTree, switch::Ignored::Overwrite),
            true,
        )? {
            return Err(Error::invalid("read-tree failed"));
        }
        let edit = Edit {
            name: RefName::new(b"HEAD")?,
            expected: Expected::Missing,
            follow: Follow::Dereference,
            change: Change::Set(next),
            message: b"initial pull",
        };
        refs::publish(ctx, &*store, &[edit], false)?;
        return Ok(ExitStatus::Success);
    };
    let mut graph = ranges::history(ctx, &objects)?;
    let pull_root = recursive.then(|| ctx.root().map(std::path::Path::to_owned)).transpose()?;
    let children = pull_root.as_deref().map(|root| switch::nested::Pull::new(root, action.unwrap_or(b"pull")));
    if sparse_merge && !opts.ours && graph.is_ancestor(before, next)? {
        return Err(Error::unsupported("sparse merge strategy for fast-forward"));
    }
    if graph.is_ancestor(next, before)? {
        if let Some(report) = &children {
            let tree = crate::revision::tree(&objects, before, &mut Vec::new())?;
            if !report.apply(ctx, &objects, tree, tree)? {
                return Ok(ExitStatus::Failure);
            }
        }
        original(ctx, &*store, before)?;
        if !opts.quiet {
            ctx.line(if opts.squash { b"Already up to date. (nothing to squash)" } else { b"Already up to date." })?;
        }
        sequence::finish_merge(ctx, &*store)?;
        if !opts.quiet
            && let Some(report) = children
        {
            ctx.out.write_all(&report.output()).map_err(crate::output_error)?;
        }
        return Ok(ExitStatus::Success);
    }
    if source.id != next && opts.ff != FastForward::Only && super::describe::throwaway(&*store, &objects, source.id)? {
        opts.ff = FastForward::Never;
    }
    let mut scratch = Vec::new();
    let old = revision::tree(&objects, before, &mut scratch)?;
    let octopus = group.is_some();
    let heads = group.as_ref().map_or(std::slice::from_ref(&next), |group| group.heads.as_slice());
    let squash = opts.squash.then(|| super::squash::message(ctx, &objects, before, heads)).transpose()?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    if octopus || opts.ff == FastForward::Never || (!sparse_forward && !graph.is_ancestor(before, next)?) {
        let verify =
            |ctx: &mut Context<'_>, tips: &[Id<H>]| super::verify::tips(ctx, &objects, &opts, &replacements, tips);
        let bases = graph.merge_bases(before, &[next])?;
        if !opts.unrelated && bases.is_empty() {
            verify(ctx, heads)?;
            original(ctx, &*store, before)?;
            return Err(Error::invalid("refusing to merge unrelated histories"));
        }
        if opts.ff == FastForward::Only {
            verify(ctx, heads)?;
            original(ctx, &*store, before)?;
            if ctx.repo.config.boolean("advice.diverging", true)? {
                eprintln!(
                    "hint: Diverging branches can't be fast-forwarded, you need to either:\nhint:\nhint: \tgit merge --no-ff\nhint:\nhint: or:\nhint:\nhint: \tgit rebase\nhint:\nhint: Disable this message with \"git config set --global advice.diverging false\""
                );
            }
            return Err(Error::invalid("Not possible to fast-forward, aborting."));
        }
        let (mut source, mut message) =
            super::describe::describe(ctx, &objects, &opts, &resolved.name, before, next, source)?;
        let mut output = Vec::new();
        let keep_head = group.as_ref().is_none_or(|g| g.keep_head);
        let fallback = group.as_ref().is_some_and(|g| g.fallback);
        if let Some(group) = group {
            output = group.progress;
            source.heads = group.raw;
            source.parents = group.heads;
            source.signed_tags = group.signed_tags;
            message = group.title;
        }
        if octopus && !fallback && opts.methods.iter().any(|m| matches!(*m, b"ort" | b"recursive")) {
            // Explicit two-head strategies reject the reduced parent list
            // after creating the autostash, without attempting a checkout.
            verify(ctx, &source.parents)?;
            original(ctx, &*store, before)?;
            let saved = if autostash { Saved::create(ctx, &objects, before)? } else { None };
            eprintln!("error: Not handling anything other than two heads merge.");
            let status = failed_strategy(ctx, &objects, None, &opts, true)?;
            if let Some(saved) = saved {
                saved.apply(ctx)?;
            }
            return Ok(status);
        }
        let strategy = fori_diff::merge::Options { labels: [b"", b"HEAD", name], ..opts.strategy };
        let staged = if autostash {
            Vec::new()
        } else {
            fori_diff::merge::staged_paths(&stage::Store(&objects).materialize(ctx)?, old, &snapshot.index)?
        };
        // Each built-in strategy requires the index to match HEAD. A dirty
        // index fails before any leg needs to compute its result tree.
        let resolve = opts.methods.as_slice() == [b"resolve"] && !octopus && bases.len() == 1;
        if requires_staged_refusal(&opts)
            && staged.is_empty()
            && !resolve
            && !(octopus && (fallback || opts.methods.as_slice() == [b"octopus"]))
        {
            return Err(Error::unsupported("merge strategy"));
        }
        if fallback && !staged.is_empty() {
            return Err(Error::unsupported("merge strategy list with staged changes"));
        }
        let mut automatic = octopus::Automatic::default();
        let (mut merged, label) = if octopus && !opts.ours && staged.is_empty() {
            let (merged, legs) =
                octopus::fold(ctx, &objects, &snapshot, (before, old), &source.parents, &mut output, autostash)?;
            automatic = legs;
            if fallback {
                if !merged.plan.clean() || !automatic.failed.is_empty() {
                    return Err(Error::unsupported("another merge strategy after a failed octopus"));
                }
                output.splice(0..0, *b"Trying merge strategy octopus...\n");
            }
            (merged, Vec::new())
        } else if opts.ours || !staged.is_empty() {
            (fori_diff::merge::Merged { root: old, plan: Default::default() }, Vec::new())
        } else {
            match integrate(ctx, &objects, Input::Resolved([before, next], bases), &strategy) {
                Err(e) if crate::effects::driver::failed(&e) => {
                    original(ctx, &*store, before)?;
                    eprintln!("error: failed to execute internal merge");
                    return failed_strategy(ctx, &objects, None, &opts, false);
                }
                result => result?,
            }
        };
        if resolve && staged.is_empty() {
            if !merged.plan.clean() || !merged.plan.messages.is_empty() || !merged.plan.gitlink_forwards.is_empty() {
                return Err(Error::unsupported("merge-resolve needs automatic merge"));
            }
            output.extend_from_slice(b"Trying really trivial in-index merge...\nWonderful.\n");
        }
        let sparse_dirty = if sparse_merge && !opts.ours && staged.is_empty() {
            snapshot.sparse_rules(ctx, true)?;
            let dirty = super::preflight::sparse_conflicts(ctx, &objects, &snapshot.index, old, &merged)?;
            if action.is_some() && dirty.is_empty() {
                return Err(Error::unsupported("non-fast-forward sparse pull"));
            }
            dirty
        } else {
            Vec::new()
        };
        let clean = merged.plan.clean();
        if !opts.squash && (!clean || !opts.commit) {
            message.push(b'\n');
        }
        if !merged.plan.conflicts.is_empty() {
            let prefix = crate::config::editor::comment(ctx)?;
            super::conflicts(&mut message, &merged.plan, prefix, opts.cleanup == crate::commit::Cleanup::Scissors);
        }
        if clean && opts.commit && ctx.repo.config.get("i18n.commitencoding").is_some() {
            return Err(Error::unsupported("merge commit encoding"));
        }
        super::messages::display_with_children(&mut output, &merged.plan, [b"HEAD", name], false, Some(ctx))?;
        let collision = if !octopus && !autostash && staged.is_empty() {
            super::preflight::incoming(ctx, &objects, old, merged.root, Some(&merged.plan))?
        } else {
            super::preflight::target(ctx, &objects, old, merged.root, Some(&merged.plan))?;
            None
        };
        let diff = (clean && opts.commit && opts.stat && !opts.quiet).then(|| diffstat(ctx)).transpose()?;
        // Even without --autostash, merge saves tracked changes for a
        // failed strategy. Keep its unreferenced WIP and index commits.
        if !staged.is_empty() {
            // A saved index cannot be reapplied through a non-directory
            // parent. Refuse before saving or resetting any staged paths.
            let work = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
            for name in &staged {
                if work.blocker(fori_core::RepoPath::new(name)?)?.is_some() {
                    return Err(Error::unsupported("staged merge backup obstructed by a parent file"));
                }
            }
        }
        if !source.signed_tags.is_empty() && (!clean || !opts.commit) && !opts.squash {
            return Err(Error::unsupported("pending signed tag merge"));
        }
        // A known lock must not leave a checked-out merge without its recovery files.
        // Publication still takes each lock in case another writer arrives later.
        if staged.is_empty() && automatic.failed.is_empty() && !opts.squash && (!clean || !opts.commit) {
            let layout = &ctx.repo.layout;
            let ort = !opts.ours && !octopus && !resolve;
            let names = ["MERGE_HEAD.lock", "MERGE_MODE.lock", "MERGE_MSG.lock"]
                .into_iter()
                .chain((ort && !clean).then_some("MERGE_LABELS.lock"))
                .chain((ort && layout.ref_storage == fori_repo::RefStorage::Files).then_some("AUTO_MERGE.lock"));
            crate::sequence::check_locks(names.map(|name| layout.git_dir.join(name)))?;
        }
        source.annotate(ctx, &mut message)?;
        verify(ctx, &source.parents)?;
        let mut backup = None;
        let refresh = if autostash {
            None
        } else {
            let refresh = sequence::Strategy::check(ctx, &objects, snapshot)?;
            if (refresh.dirty || !staged.is_empty())
                && crate::stash::create(ctx, &*store, false, &[], Some(&mut backup))? != ExitStatus::Success
            {
                return Err(Error::invalid("stash failed"));
            }
            Some(refresh)
        };
        let backup = backup.map(|captured| captured.id);
        if !staged.is_empty() || !sparse_dirty.is_empty() {
            original(ctx, &*store, before)?;
            if let Some(refresh) = refresh {
                refresh.publish(ctx, &objects)?;
            }
            eprintln!("error: Your local changes to the following files would be overwritten by merge:");
            if sparse_dirty.is_empty() {
                eprintln!("  {}", String::from_utf8_lossy(&staged.join(&b' ')));
            } else {
                super::install(&objects, &merged.plan)?;
                for path in sparse_dirty {
                    eprintln!("\t{}", String::from_utf8_lossy(&path));
                }
                eprintln!("Please commit your changes or stash them before you merge.\nAborting");
            }
            return failed_strategy(ctx, &objects, backup, &opts, octopus);
        }
        if !automatic.failed.is_empty() {
            super::install(&objects, &merged.plan)?;
            original(ctx, &*store, before)?;
            ctx.out.write_all(&output).map_err(crate::output_error)?;
            use std::io::Write;
            let mut stderr = std::io::stderr().lock();
            stderr.write_all(&automatic.failed).map_err(crate::output_error)?;
            drop(stderr);
            return failed_strategy(ctx, &objects, backup, &opts, true);
        }
        if !automatic.paths.is_empty() && !clean {
            super::install(&objects, &automatic.prior)?;
        } else {
            super::install(&objects, &merged.plan)?;
        }
        let stats = if let Some(diff) = diff {
            super::stat::render(diff, &objects, old, merged.root, minimum)?
        } else {
            Vec::new()
        };
        original(ctx, &*store, before)?;
        let saved = if autostash { Saved::create(ctx, &objects, before)? } else { None };
        let refresh = match refresh {
            Some(refresh) => refresh,
            None => sequence::Strategy::check(ctx, &objects, stage::Snapshot::read(&ctx.repo.layout.index_file)?)?,
        };
        refresh.publish(ctx, &objects)?;
        // Ort has written its tentative trees even when checkout cannot
        // displace a file belonging to the child repository.
        if let Some(path) = collision {
            report_collision(&path);
            return failed_strategy(ctx, &objects, backup, &opts, false);
        }
        // Simple read-tree strategies do not publish ort's AUTO_MERGE tree.
        let installed = if !automatic.paths.is_empty() {
            std::mem::swap(&mut automatic.paths, &mut merged.plan.conflicts);
            let installed = checkout::staged(ctx, &objects, old, &merged, true)?;
            std::mem::swap(&mut automatic.paths, &mut merged.plan.conflicts);
            installed
        } else if (octopus || resolve) && !opts.ours {
            switch::protected_transition(
                ctx,
                &objects,
                [old, merged.root],
                (switch::Operation::Integrate, switch::Ignored::Overwrite),
                None,
            )?
        } else {
            let strategy = clean && backup.is_none() && !autostash && !octopus && !resolve;
            opts.ours || checkout::install_with(ctx, &objects, old, &merged, [&label, b"HEAD", name], strategy)?
        };
        if !installed {
            // A failed strategy is distinct from a completed merge with
            // conflicts, and from refusal on the fast-forward path.
            let status = failed_strategy(ctx, &objects, backup, &opts, octopus)?;
            if let Some(saved) = saved {
                saved.apply(ctx)?;
            }
            return Ok(status);
        }
        ctx.out.write_all(&output).map_err(crate::output_error)?;
        if !automatic.paths.is_empty() {
            for (path, stages) in automatic.paths {
                let image = stage::Snapshot::read(&ctx.repo.layout.index_file)?;
                let mut cursor = image.index.cursor();
                for (stage, expected) in (1..=3).zip(stages) {
                    if cursor.get(&path, stage)?.map(|e| fori_diff::Item { id: e.id, mode: e.mode }) != expected {
                        return Err(Error::invalid("index changed during octopus merge"));
                    }
                }
                let status = crate::merge_one_file::apply(ctx, image, &path, crate::merge_index::Stages(stages))?;
                if (status != ExitStatus::Success) != merged.plan.conflicts.contains_key(&path) {
                    return Err(Error::invalid("unexpected octopus merge result"));
                }
            }
            if !clean {
                eprintln!("fatal: merge program failed");
            } else if crate::commit::prepare(ctx, &objects, false)?.tree != merged.root {
                return Err(Error::invalid("index changed during octopus merge"));
            }
        }
        if clean && opts.commit {
            let Some(id) = super::commit::record(
                ctx,
                &objects,
                &opts,
                (keep_head.then_some(before), source),
                merged.root,
                &message,
            )?
            else {
                return Ok(ExitStatus::Failure);
            };
            let report = if octopus && !opts.ours {
                b"Merge made by the 'octopus' strategy.".as_slice()
            } else if resolve {
                b"In-index merge".as_slice()
            } else if opts.methods.as_slice() == [b"subtree"] {
                b"Merge made by the 'subtree' strategy.".as_slice()
            } else if opts.ours {
                b"Merge made by the 'ours' strategy.".as_slice()
            } else if opts.recursive {
                b"Merge made by the 'recursive' strategy.".as_slice()
            } else {
                b"Merge made by the 'ort' strategy."
            };
            finish(ctx, &*store, &opts, before, id, report, &stats)?;
            if let Some(saved) = saved {
                super::restore::Restore::from_ref(ctx, &objects, &*store, merged.root)?;
                saved.restored();
            }
            sequence::finish_merge(ctx, &*store)?;
            return Ok(ExitStatus::Success);
        }
        if let Some(text) = squash {
            super::squash::publish(ctx, &text, &[], &reflog_action(&opts))?;
            if !clean {
                sequence::state(ctx, "MERGE_MSG", &message)?;
            }
        } else {
            sequence::pending_merge(ctx, &source.heads, opts.ff == FastForward::Never, &message)?;
        }
        if clean {
            eprintln!("Automatic merge went well; stopped before committing as requested");
            if autostash {
                ctx.line(b"When finished, apply stashed changes with `git stash pop`")?;
            }
            // An ordinary stop is not a failure to recover from.
            if let Some(saved) = saved {
                saved.restored();
            }
            return Ok(ExitStatus::Success);
        }
        if rerere {
            crate::rerere::record_with::<H>(ctx, opts.rerere_auto)?;
        }
        super::submodule_advice(&merged.plan, &ctx.repo.config)?;
        ctx.line(b"Automatic merge failed; fix conflicts and then commit the result.")?;
        if autostash {
            ctx.line(b"When finished, apply stashed changes with `git stash pop`")?;
        }
        if let Some(saved) = saved {
            saved.restored();
        }
        return Ok(ExitStatus::Failure);
    }
    let target = revision::tree(&objects, replacements.resolve(next)?, &mut scratch)?;
    drop(graph);
    let objects = super::prepare_blobs(ctx, &objects, [(Some(old), target)])?.unwrap_or(objects);
    if sparse_forward
        && !fori_diff::merge::staged_paths(&stage::Store(&objects).materialize(ctx)?, old, &snapshot.index)?.is_empty()
    {
        return Err(Error::unsupported("sparse fast-forward with staged changes"));
    }
    let collision = if !autostash && children.is_none() {
        super::preflight::incoming(ctx, &objects, old, target, None)?
    } else {
        super::preflight::target(ctx, &objects, old, target, None)?;
        None
    };
    let stats = if opts.stat && !opts.quiet {
        super::stat::render(diffstat(ctx)?, &objects, old, target, minimum)?
    } else {
        Vec::new()
    };
    super::verify::tips(ctx, &objects, &opts, &replacements, &[next])?;
    let ignored = if opts.preserve_ignored { switch::Ignored::Preserve } else { switch::Ignored::Overwrite };
    let sparse_result = if sparse_forward && collision.is_none() {
        let save = || original(ctx, &*store, before);
        let applied = switch::sparse_forward(ctx, &objects, [old, target], next, ignored, &snapshot.index, &save)?;
        if !applied {
            save()?;
        }
        Some(applied)
    } else {
        original(ctx, &*store, before)?;
        None
    };
    if !opts.quiet {
        let (a, b) = (before.hex(), next.hex());
        ctx.line(
            &[
                b"Updating ".as_slice(),
                revision::abbreviated(&objects, before, &a, minimum)?,
                b"..",
                revision::abbreviated(&objects, next, &b, minimum)?,
            ]
            .concat(),
        )?;
    }
    if let Some(path) = collision {
        report_collision(&path);
        return Ok(ExitStatus::Failure);
    }
    let saved = if autostash { Saved::create(ctx, &objects, before)? } else { None };
    // Git passes this flag to checkout_fast_forward, but ort always
    // allows replacement of ignored files on a divergent merge.
    let applied = if let Some(applied) = sparse_result {
        applied
    } else if let Some(report) = &children {
        report.apply(ctx, &objects, old, target)?
    } else {
        switch::transition_to_commit(
            ctx,
            &objects,
            Some(old),
            target,
            (switch::Operation::Integrate, ignored),
            next,
            None,
        )?
    };
    if !applied {
        if let Some(saved) = saved {
            saved.apply(ctx)?;
        }
        return Ok(ExitStatus::Failure);
    }
    let text = if opts.message.is_some() {
        b"Fast-forward (no commit created; -m option ignored)".as_slice()
    } else {
        b"Fast-forward"
    };
    if let Some(message) = squash {
        if !opts.quiet {
            ctx.line(text)?;
        }
        super::squash::publish(ctx, &message, &stats, &reflog_action(&opts))?;
        if let Some(saved) = saved {
            super::restore::Restore::from_ref(ctx, &objects, &*store, target)?;
            saved.restored();
        }
        sequence::finish_merge(ctx, &*store)?;
        return Ok(ExitStatus::Success);
    }
    finish(ctx, &*store, &opts, before, next, text, &stats)?;
    if !opts.quiet
        && let Some(report) = children
    {
        ctx.out.write_all(&report.output()).map_err(crate::output_error)?;
    }
    if let Some(saved) = saved {
        super::restore::Restore::from_ref(ctx, &objects, &*store, target)?;
        saved.restored();
    }
    sequence::finish_fast_forward(ctx, &*store)?;
    Ok(ExitStatus::Success)
}

fn reflog_action(opts: &Options<'_>) -> Vec<u8> {
    std::env::var_os("GIT_REFLOG_ACTION").map_or_else(
        || opts.action.map_or_else(|| [b"merge ".as_slice(), opts.name].concat(), <[u8]>::to_vec),
        |s| s.as_bytes().to_vec(),
    )
}

fn finish<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn fori_refs::RefStore<H>,
    opts: &Options<'_>,
    before: Id<H>,
    next: Id<H>,
    text: &[u8],
    stats: &[u8],
) -> Result<()> {
    let head = RefName::new(b"HEAD")?;
    if !opts.quiet {
        ctx.line(text)?;
    }
    let action = reflog_action(opts);
    let message = [action.as_slice(), b": ", text].concat();
    let update = Edit {
        name: head,
        change: Change::Set(next),
        expected: Expected::Id(before),
        follow: Follow::Dereference,
        message: &message,
    };
    refs::publish(ctx, store, &[update], false)?;
    if let Some(auto) = &opts.upkeep {
        auto.notify::<H>(ctx, opts.quiet);
    }
    ctx.out.write_all(stats).map_err(crate::output_error)?;
    ctx.hook(Hook::PostMerge(false, &action))?;
    Ok(())
}
