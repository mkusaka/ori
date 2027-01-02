//! Git builtin/commit.c:442-508,1101-1133,1936-1968. A plain commit publishes the
//! refreshed index first. With -a, hooks may replace the held candidate. After HEAD
//! moves we must not roll it back, even if final index publication fails.
mod editor;
pub(crate) use editor::{
    append_cut, cut_at, draft_prefix, instructions, message_is_empty, read_template, template_path, untouched,
    warn_auto,
};
mod maintenance;
pub(crate) use maintenance::Auto;
mod message;
pub(super) use message::repair_utf8;
pub(crate) use message::{Cleanup, trailer};
pub(crate) mod summary;

use crate::effects::refs;
use crate::effects::{
    index::{Held, Private},
    state,
};
use crate::{
    Context, ExitStatus, add,
    effects::hooks::{Hook, Outcome},
    output_error, revision,
    stage::Snapshot,
    status, working,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use message::Options;
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
};

fn check_partial(merge: bool, pick: bool) -> Result<()> {
    if merge {
        return Err(Error::invalid("cannot do a partial commit during a merge."));
    }
    if pick {
        return Err(Error::invalid("cannot do a partial commit during a cherry-pick."));
    }
    Ok(())
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    editor::warn_auto(ctx);
    let Some(mut opts) = Options::parse(ctx, args)? else { return Ok(ExitStatus::Usage) };
    ctx.root()?;
    if opts.dry {
        if !opts.paths.is_empty() || (opts.amend_only && !opts.amend) {
            return status::partial_preview(ctx, &opts.status, &opts.paths, opts.include);
        }
        return status::preview(ctx, &opts.status, opts.all, opts.amend);
    }
    working::policy(ctx)?;
    let config = &ctx.repo.config;
    if config.raw("core.fsmonitor").is_some() {
        crate::effects::index::check_write_config(ctx)?;
    }
    ctx.storage()?;
    let mut pending = false;
    let mut merge = None;
    for state in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "MERGE_AUTOSTASH",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
    ] {
        let path = ctx.repo.layout.git_dir.join(state);
        if path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
            if state == "MERGE_HEAD" && (args.is_empty() || !opts.edit) {
                merge = Some(crate::bounded::Budget::new(64 * 65).file(&path)?);
                continue;
            }
            if state == "MERGE_AUTOSTASH" && merge.is_some() && args.is_empty() {
                continue;
            }
            if matches!(state, "CHERRY_PICK_HEAD" | "REVERT_HEAD" | "sequencer") {
                pending = true;
                continue;
            }
            // A stopped mailbox leaves ordinary commits and amends to the user.
            if state == "rebase-apply" {
                continue;
            }
            // An interactive edit/break pauses between picks. An ordinary
            // commit or amend there neither consumes nor advances the todo.
            if state == "rebase-merge" && path.join("interactive").is_file() {
                let msg = ctx.repo.layout.git_dir.join("MERGE_MSG");
                if !msg.try_exists().map_err(|e| Error::io("stat", &msg, e))? {
                    continue;
                }
                // A plain manual resolution edits MERGE_MSG. Only rebase
                // --continue consumes the stopped pick.
                if (args.is_empty() || (opts.all && opts.supplied && !opts.edit))
                    && !opts.amend
                    && opts.reuse.is_none()
                    && opts.autosquash.is_none()
                    && merge.is_none()
                    && !pending
                    && path.join("stopped-sha").is_file()
                {
                    continue;
                }
            }
            return Err(Error::unsupported("in-progress operation"));
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => record::<Sha1>(ctx, &mut opts, pending, merge.as_deref()),
        Format::Sha256 => record::<Sha256>(ctx, &mut opts, pending, merge.as_deref()),
    }
}

pub(crate) struct Candidate<H: HashKind> {
    pub(crate) tree: Id<H>,
    lock: Option<Held>,
}

pub(crate) fn prepare<H: HashKind>(ctx: &mut Context<'_>, objects: &ObjectStore<H>, all: bool) -> Result<Candidate<H>> {
    prepare_with_blobs(ctx, objects, all, None)
}

fn prepare_with_blobs<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    all: bool,
    mut blobs: Option<&mut summary::Bodies<H>>,
) -> Result<Candidate<H>> {
    let snapshot = Snapshot::<H>::read_for_scan(&ctx.repo.layout.index_file)?;
    let scan_phase = fori_core::trace::region("commit", "scan");
    let (locked, updates) = if all {
        add::selected_with_blobs(ctx, snapshot, &[], &[], blobs.as_deref_mut())?
    } else {
        let base = &snapshot;
        let mut previous = None;
        let mut line = Vec::new();
        for slot in base.index.conflicts() {
            let entry = base.index.entry(slot)?;
            if entry.stage == 0 || previous == Some(entry.path) {
                continue;
            }
            previous = Some(entry.path);
            line.clear();
            line.extend_from_slice(b"U\t");
            fori_diff::quote_path(&mut line, entry.path, ctx.repo.config.boolean("core.quotepath", true)?);
            ctx.line(&line)?;
        }
        if previous.is_some() {
            let _ = writeln!(std::io::stderr(), "error: Committing is not possible because you have unmerged files.");
            return Err(Error::invalid("Exiting because of an unresolved conflict."));
        }
        let watch = crate::monitor::query(&ctx.repo, base)?;
        let scan = fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No)?;
        let (reservation, mut updates) = status::refresh_after(
            ctx,
            base,
            objects,
            &scan,
            Some(status::Refresh::Commit { scope: Default::default() }),
            |_, _, _, _| {},
            || working::LockedIndex::reserve(ctx, base),
        )?;
        updates.force_write = false;
        watch.apply(&ctx.repo, base, &scan, crate::monitor::Pass::Refresh, &mut updates)?;
        (reservation.bind(snapshot)?, updates)
    };
    let mut checked = if all { locked.check(ctx, updates)? } else { locked.check_observed(ctx, updates)? };
    drop(scan_phase);
    let tree = match blobs {
        Some(bodies) => checked.tree_with(ctx, objects, |id, data| bodies.remember(id, data))?,
        None => checked.tree(ctx, objects)?,
    };
    let _index = fori_core::trace::region("commit", "index-write");
    let held = if all {
        Some(checked.close(ctx)?)
    } else {
        checked.publish(ctx)?;
        None
    };
    Ok(Candidate { tree, lock: held })
}

type PartialCandidate<H> = (Candidate<H>, Option<Private>);

struct StagedPaths<H: HashKind> {
    checked: crate::effects::index::CheckedIndex<H>,
    staged: Id<H>,
    undo: Option<working::Updates<H>>,
    has_head: bool,
}

pub(super) struct Selection<H: HashKind> {
    base: Snapshot<H>,
    specs: Vec<Vec<u8>>,
    removed: Vec<Vec<u8>>,
    undo: working::Updates<H>,
    recollapse: Option<crate::sparse_checkout::Rules>,
    has_head: bool,
    include: bool,
}

fn partial<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    opts: &Options,
    head: Option<Id<H>>,
) -> Result<Option<PartialCandidate<H>>> {
    let base = Snapshot::read(&ctx.repo.layout.index_file)?;
    Selection::new(ctx, objects, base, head, &opts.paths, opts.include)?
        .map(|plan| plan.prepare(ctx, objects))
        .transpose()
}

impl<H: HashKind> Selection<H> {
    pub(super) fn new(
        ctx: &Context<'_>,
        objects: &ObjectStore<H>,
        base: Snapshot<H>,
        head: Option<Id<H>>,
        paths: &[OsString],
        include: bool,
    ) -> Result<Option<Self>> {
        let patterns = (!paths.is_empty()
            && (ctx.repo.config.pathspec_defaults.icase()?
                || paths
                    .iter()
                    .any(|p| p.as_bytes().starts_with(b":") || p.as_bytes().iter().any(|b| b"*?[\\".contains(b)))))
        .then(|| ctx.repo.config.pathspec(&ctx.repo.layout.prefix, paths))
        .transpose()?;
        let sparse = base.index.has_sparse_directories();
        let materialized = sparse && crate::sparse_checkout::materialized_directory(ctx, &base)?;
        let expand = sparse
            && (!include
                || patterns.is_some()
                || materialized
                || paths.iter().any(|path| path.as_bytes().ends_with(b"/")));
        let physical_hits = if sparse
            && include
            && !materialized
            && let Some(spec) = patterns.as_ref().filter(|spec| !spec.needs_attributes())
        {
            // --include obtains its seen marks from diff-files, which can
            // see the sparse directory row but not its absent leaves.
            let mut seen = vec![None; paths.len()];
            let mut cursor = base.index.cursor();
            while let Some(row) = cursor.advance()? {
                spec.match_index(row.path, row.mode == 0o160000, None, &mut seen)?;
            }
            Some(
                seen.into_iter()
                    .zip(spec.exclusions())
                    .map(|(matched, excluded)| matched.is_some() || excluded)
                    .collect::<Vec<_>>(),
            )
        } else {
            None
        };
        let recollapse = base.sparse_rules(ctx, expand)?;
        let base = if expand { crate::sparse_checkout::expand_snapshot(ctx, base)?.0 } else { base };
        let mut hits = Vec::new();
        let ordered = patterns.as_ref().is_some_and(fori_repo::Pathspec::has_icase_exact);
        let mut attrs = patterns
            .as_ref()
            .map(|spec| crate::check_attr::path_attributes(ctx, &base.index, objects, spec))
            .transpose()?
            .flatten();
        let mut specs = if let Some(patterns) = &patterns {
            if base.index.extension(b"sdir").is_some() {
                return Err(Error::unsupported("partial commit with sparse patterns"));
            }
            hits = patterns.exclusions();
            let mut selected = Vec::new();
            if ordered {
                // A private index is matched in order after overlaying HEAD's missing rows.
                use std::borrow::Cow;
                let mut rows = Vec::with_capacity(base.index.len());
                for slot in base.index.slots() {
                    let entry = base.index.entry(slot)?;
                    rows.push((Cow::Borrowed(entry.path), entry.mode));
                }
                if !include {
                    crate::stage::changes(objects, head, &base.index, false, |change| {
                        if let Some(old) = change.before.filter(|_| change.after.is_none()) {
                            rows.push((Cow::Owned(change.path.to_vec()), old.mode));
                        }
                        Ok(())
                    })?;
                    rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                }
                let mut seen = vec![None; paths.len()];
                for (path, mode) in rows {
                    let rules = attrs
                        .as_mut()
                        .map(|attrs| attrs.resolve_entry(patterns, &path, mode == 0o160000))
                        .transpose()?;
                    if patterns.match_index(&path, mode == 0o160000, rules.as_ref(), &mut seen)? {
                        selected.push(path.into_owned());
                    }
                }
                for (hit, seen) in hits.iter_mut().zip(seen) {
                    *hit |= seen.is_some();
                }
            } else {
                for slot in base.index.slots() {
                    let entry = base.index.entry(slot)?;
                    let directory = entry.mode == 0o160000;
                    let rules =
                        attrs.as_mut().map(|attrs| attrs.resolve_entry(patterns, entry.path, directory)).transpose()?;
                    patterns.mark_matches_entry(entry.path, directory, rules.as_ref(), &mut hits)?;
                    if patterns.matches_entry(entry.path, directory, rules.as_ref())? {
                        selected.push(entry.path.to_vec());
                    }
                }
            }
            selected
        } else {
            paths
                .iter()
                .map(|arg| add::normalize(&ctx.repo.layout.prefix, arg.as_bytes()))
                .collect::<Result<Vec<_>>>()?
        };
        let mut conflicts = Vec::new();
        for slot in base.index.conflicts() {
            let path = base.index.path(slot)?;
            if conflicts.last() != Some(&path) {
                if !specs.iter().any(|spec| add::matches(spec, path)) {
                    return Err(Error::unsupported("partial commit with unselected unmerged entries"));
                }
                conflicts.push(path);
            }
        }
        if base.index.extension(b"sdir").is_some() {
            if !include {
                return Err(Error::unsupported("private commit index with sparse directories"));
            }
            for path in &specs {
                if !base.materialized(path)? {
                    return Err(Error::unsupported("commit path needs sparse index expansion"));
                }
            }
        }
        let literals =
            patterns.is_none().then(|| fori_repo::LiteralSet::new(specs.iter().map(Vec::as_slice))).flatten();
        let mut undo = working::Updates::for_image(&base);
        let mut removed = Vec::new();
        if !include {
            let mut cursor = base.index.cursor();
            crate::stage::changes(objects, head, &base.index, false, |change| {
                let directory = change.gitlink();
                let selected = if ordered {
                    specs.binary_search_by(|path| path.as_slice().cmp(change.path)).is_ok()
                } else if let Some(patterns) = &patterns {
                    let rules = attrs
                        .as_mut()
                        .map(|attrs| attrs.resolve_entry(patterns, change.path, directory))
                        .transpose()?;
                    patterns.mark_matches_entry(change.path, directory, rules.as_ref(), &mut hits)?;
                    patterns.matches_entry(change.path, directory, rules.as_ref())?
                } else if let Some(set) = &literals {
                    set.matches(change.path)
                } else {
                    specs.iter().any(|spec| fori_repo::matches_literal_entry(spec, change.path, directory))
                };
                let skipped =
                    recollapse.is_some() && cursor.get(change.path, 0)?.is_some_and(|entry| entry.flags.skip_worktree);
                if selected && !skipped {
                    if change.after.is_none() && !change.unmerged {
                        if recollapse.as_ref().is_some_and(|rules| !rules.includes(change.path)) {
                            return Err(Error::unsupported(
                                "partial commit with a staged deletion outside sparse checkout",
                            ));
                        }
                        removed.push(change.path.to_vec());
                    }
                } else {
                    let action = match change.before {
                        Some(old) => {
                            working::Action::Stage(0, old.id, old.mode, Default::default(), Default::default())
                        }
                        None => working::Action::Remove,
                    };
                    undo.push(change.path, action);
                }
                Ok(())
            })?;
        }
        removed.sort_unstable();
        let mut unmatched = false;
        if patterns.is_some() {
            for (matched, raw) in physical_hits.unwrap_or(hits).into_iter().zip(paths) {
                if !matched {
                    unmatched = true;
                    crate::work_path::unmatched(raw)?;
                }
            }
            if !ordered {
                specs.extend_from_slice(&removed);
            }
        } else {
            for (spec, raw) in specs.iter().zip(paths) {
                let leaf = spec.strip_suffix(b"/").unwrap_or(spec);
                if !spec.is_empty()
                    && !base
                        .index
                        .cursor()
                        .get(leaf, 0)?
                        .is_some_and(|entry| fori_repo::matches_literal_entry(spec, entry.path, entry.mode == 0o160000))
                    && conflicts.binary_search(&leaf).is_err()
                    && base.index.directory(spec).is_empty()
                    && !removed.iter().any(|p| add::matches(spec, p))
                {
                    unmatched = true;
                    crate::work_path::unmatched(raw)?;
                }
            }
        }
        if unmatched {
            return Ok(None);
        }
        if recollapse.is_some() {
            // Skipped rows satisfy a path argument without being staged into either index.
            if patterns.is_some() {
                specs.sort_unstable();
            }
            let mut cursor = base.index.cursor();
            let mut selected = removed.clone();
            while let Some(entry) = cursor.advance()? {
                if !entry.flags.skip_worktree
                    && if patterns.is_some() {
                        specs.binary_search_by(|path| path.as_slice().cmp(entry.path)).is_ok()
                    } else if let Some(set) = &literals {
                        set.matches(entry.path)
                    } else {
                        specs
                            .iter()
                            .any(|spec| fori_repo::matches_literal_entry(spec, entry.path, entry.mode == 0o160000))
                    }
                {
                    selected.push(entry.path.to_vec());
                }
            }
            specs = selected;
        }
        drop(attrs);
        Ok(Some(Self { base, specs, removed, undo, recollapse, has_head: head.is_some(), include }))
    }

    pub(super) fn projected(&self, ctx: &Context<'_>) -> Result<Snapshot<H>> {
        if !self.include {
            let merge = ctx.repo.layout.git_dir.join("MERGE_HEAD");
            check_partial(
                merge.try_exists().map_err(|e| Error::io("stat", &merge, e))?,
                revision::refs::<H>(&ctx.repo.layout)?.resolve(RefName::new(b"CHERRY_PICK_HEAD")?)?.id.is_some(),
            )?;
        }
        if !self.removed.is_empty() {
            return Err(Error::unsupported("partial preview of staged deletion"));
        }
        Ok(self.base.projected(self.undo.project(ctx, &self.base)?))
    }

    pub(super) fn matches(&self, path: &[u8], gitlink: bool) -> bool {
        self.specs.iter().any(|spec| fori_repo::matches_literal_entry(spec, path, gitlink))
    }

    fn stage(self, ctx: &mut Context<'_>, objects: &ObjectStore<H>) -> Result<StagedPaths<H>> {
        let Self { base, specs, removed, undo, recollapse, has_head, include } = self;
        let (locked, mut updates) = if specs.is_empty() {
            // An empty --only selects nothing, unlike an empty add pathspec.
            let updates = working::Updates::for_image(&base);
            (working::LockedIndex::after_preflight(ctx, base)?, updates)
        } else {
            add::selected(ctx, base, &specs, &removed)?
        };
        let base = locked.base();
        let remaining = fori_work::ScanPlan::remaining(&base.index, &specs)?;
        let scan = fori_work::scan_scoped(&ctx.repo, &base.index, fori_work::Untracked::No, remaining.scope())?;
        let (_, refresh) = status::refresh_after(
            ctx,
            base,
            objects,
            &scan,
            Some(status::Refresh::Commit { scope: remaining.scope() }),
            |_, _, _, _| {},
            || Ok(()),
        )?;
        updates.merge_refresh(refresh, base)?;
        updates.force_write |= recollapse.is_some();
        let mut checked = locked.check(ctx, updates)?;
        // The published index needs its own TREE, including changes deliberately
        // omitted from the temporary commit index (builtin/commit.c:537).
        let staged = checked.tree(ctx, objects)?;
        if let Some(rules) = recollapse {
            checked.recollapse(ctx, &rules)?;
            if crate::sparse_checkout::advise_expansion(ctx)? {
                crate::sparse_checkout::expansion_advice(ctx);
            }
        }
        Ok(StagedPaths { checked, staged, undo: (!include).then_some(undo), has_head })
    }

    pub(super) fn preview(self, ctx: &mut Context<'_>, objects: &ObjectStore<H>) -> Result<()> {
        let StagedPaths { checked, undo, has_head, .. } = self.stage(ctx, objects)?;
        if let Some(undo) = undo { checked.preview_partial(ctx, undo, has_head) } else { checked.close(ctx)?.discard() }
    }

    fn prepare(self, ctx: &mut Context<'_>, objects: &ObjectStore<H>) -> Result<PartialCandidate<H>> {
        let StagedPaths { checked, staged, undo, has_head } = self.stage(ctx, objects)?;
        let (tree, held, temporary) = if let Some(undo) = undo {
            let (tree, held, temp) = checked.partial(ctx, objects, undo, has_head)?;
            (tree, held, Some(temp))
        } else {
            (staged, checked.close(ctx)?, None)
        };
        Ok((Candidate { tree, lock: Some(held) }, temporary))
    }
}

fn record<H: HashKind>(
    ctx: &mut Context<'_>,
    opts: &mut Options,
    pending: bool,
    merge: Option<&[u8]>,
) -> Result<ExitStatus> {
    if !opts.trailers.is_empty() {
        crate::mail::record_trailers(&ctx.repo.config, Some(ctx.root()?), &opts.trailers, None)?;
    }
    let draft_path = ctx.repo.layout.git_dir.join("COMMIT_EDITMSG");
    crate::sequence::check_locks([draft_path.with_extension("lock")])?;
    let prior_draft = crate::prune_packed::Stamp::get(&draft_path)?;
    let rerere = crate::rerere::enabled(ctx)?;
    if rerere {
        crate::rerere::preflight_commit::<H>(ctx)?;
    }
    let signing = match &opts.signing {
        message::Signing::Config => ctx.repo.config.boolean("commit.gpgsign", false)?.then_some(&[][..]),
        message::Signing::Disabled => None,
        message::Signing::Key(key) => Some(key.as_slice()),
    };
    let encoding = ctx
        .repo
        .config
        .get("i18n.commitencoding")
        .filter(|e| !e.eq_ignore_ascii_case(b"utf-8") && !e.eq_ignore_ascii_case(b"utf8"));
    if encoding.is_some_and(|e| e.is_empty() || e.contains(&b'\n')) {
        return Err(Error::invalid("invalid commit encoding"));
    }
    let encoding = encoding.map(<[u8]>::to_vec);
    let mut editor = editor::Editor::prepare(ctx, opts)?;
    let automatic = editor::automatic(ctx);
    let mut cleanup_prefix = if !opts.edit && (opts.cleanup == message::Cleanup::Strip || opts.verbose > 0) {
        Some(crate::config::editor::comment(ctx)?.to_vec())
    } else {
        None
    };
    let upkeep = maintenance::Auto::settings(ctx)?;
    let refs = refs::store::<H>(ctx)?;
    let head = refs.resolve(RefName::new(b"HEAD")?)?;
    // Reftable has no loose marker for a paused single pick.
    let replay = if pending || matches!(ctx.repo.layout.ref_storage, fori_repo::RefStorage::Reftable) {
        let pick = refs.resolve(RefName::new(b"CHERRY_PICK_HEAD")?)?.id;
        let revert = refs.resolve(RefName::new(b"REVERT_HEAD")?)?.id;
        match (pick, revert) {
            (Some(id), None) => Some(state::Replay::Pick(id)),
            (None, Some(id)) => Some(state::Replay::Revert(id)),
            (None, None) if !pending => None,
            _ => return Err(Error::unsupported("in-progress operation")),
        }
    } else {
        None
    };
    if opts.reset_author && !opts.amend && opts.reuse.is_none() && !matches!(replay, Some(state::Replay::Pick(_))) {
        return Err(Error::invalid("--reset-author can be used only with -C, -c or --amend."));
    }
    if merge.is_some() && (replay.is_some() || head.id.is_none()) {
        return Err(Error::unsupported("overlapping merge state"));
    }
    if opts.amend_only || (!opts.include && !opts.paths.is_empty()) {
        check_partial(merge.is_some(), matches!(replay, Some(state::Replay::Pick(_))))?;
    }
    if merge.is_some() && opts.edit {
        return crate::sequence::continue_merge(ctx, &*refs, upkeep, opts.quiet);
    }
    if (replay.is_some() || merge.is_some())
        && (opts.amend
            || !opts.paths.is_empty()
            || opts.patch
            || opts.interactive
            || opts.reuse.is_some()
            || opts.autosquash.is_some())
    {
        return Err(Error::unsupported("partial or rewritten replay commit"));
    }
    let commit_state = state::CommitState::capture(ctx, &*refs, &head, merge, replay)?;
    let objects = ctx.objects::<H>()?;
    let rewrite = if opts.amend && !opts.skip_rewrite_hook {
        Some(crate::notes::rewrite::Rewrite::prepare(ctx, &*refs, &objects, "notes.rewrite.amend")?)
    } else {
        None
    };
    let minimum = if opts.quiet {
        revision::configured_minimum::<H>(&ctx.repo.config)?;
        None
    } else {
        Some(revision::minimum(&ctx.repo.config, &objects)?)
    };
    let mut old = Vec::new();
    let current = if let Some(id) = head.id {
        if objects.read(&id, &mut old)? != ObjectKind::Commit {
            return Err(Error::corrupt("HEAD is not a commit"));
        }
        Some(Commit::<H>::parse(&old)?)
    } else {
        None
    };
    let mut author;
    let committer = ctx.repo.config.committer()?;
    let mut parents = Vec::new();
    let mut extra = Vec::new();
    if opts.amend {
        let commit = current.as_ref().ok_or_else(|| Error::invalid("You have nothing to amend."))?;
        parents.extend(commit.parents());
        author = if opts.reset_author {
            ctx.repo.config.author()?
        } else {
            commit.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("author"))?.to_vec()
        };
        for header in commit.headers() {
            if ![b"tree".as_slice(), b"parent", b"author", b"committer", b"encoding", b"gpgsig", b"gpgsig-sha256"]
                .iter()
                .any(|key| header.value(key).is_some())
            {
                extra.extend_from_slice(header.bytes);
            }
        }
    } else {
        author = ctx.repo.config.author()?;
        if let (Some(raw), Some(tip)) = (merge, head.id) {
            parents = crate::sequence::merge_parents(ctx, &objects, tip, raw)?;
        } else {
            parents.extend(head.id);
        }
    }
    let mut reused = opts.squash_message(ctx)?;
    let squash = reused.is_some();
    if let Some(state::Replay::Pick(id)) = replay
        && !opts.reset_author
    {
        let mut bytes = Vec::new();
        if objects.read(&id, &mut bytes)? != ObjectKind::Commit {
            return Err(Error::corrupt("CHERRY_PICK_HEAD is not a commit"));
        }
        let picked = Commit::<H>::parse(&bytes)?;
        author = picked.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("author"))?.to_vec();
        opts.picked = true;
    }
    // A clean edited revert supplies MERGE_MSG without setting REVERT_HEAD.
    let merge_message = if opts.supplied || opts.reuse.is_some() || opts.amend {
        false
    } else {
        let path = ctx.repo.layout.git_dir.join("MERGE_MSG");
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() => true,
            Ok(_) => return Err(Error::invalid("invalid MERGE_MSG")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => replay.is_some() || merge.is_some(),
            Err(e) => return Err(Error::io("stat", path, e)),
        }
    };
    // squash_message already appended MERGE_MSG before cleaning the combined draft.
    let mut has_cut = false;
    if merge_message && !squash {
        let text = crate::effects::message::Message::merge_text(ctx)?;
        // Git checks the existing MERGE_MSG before selecting an automatic prefix.
        if opts.cleanup == message::Cleanup::Scissors
            && let Some(editor) = &editor
        {
            has_cut = cut_at(&text, &editor.prefix) < text.len();
        }
        reused = Some(text);
    }
    // MERGE_MSG and SQUASH_MSG override the draft, not the final template check.
    let template = if opts.supplied || opts.reuse.is_some() {
        None
    } else if let Some(path) = &opts.template {
        (!path.as_os_str().is_empty()).then(|| path.clone())
    } else {
        template_path(ctx)?
    };
    if let Some(rev) = &opts.reuse {
        let spec = [rev.as_bytes(), b"^{commit}"].concat();
        let source = revision::resolve::<H>(ctx, &spec)?;
        let mut bytes = Vec::new();
        if objects.read(&source.id, &mut bytes)? != ObjectKind::Commit {
            return Err(Error::invalid("expected a commit for -C"));
        }
        let commit = Commit::<H>::parse(&bytes)?;
        if commit.headers().any(|h| h.value(b"encoding").is_some()) {
            return Err(Error::unsupported("reuse of encoded commit message"));
        }
        if !opts.reset_author {
            author =
                commit.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("author"))?.to_vec();
        }
        let mut text = commit.message().to_vec();
        if opts.cleanup != message::Cleanup::Verbatim {
            message::clean(&mut text)?;
        }
        reused = Some(text);
    }
    let mut prefix = Vec::new();
    if let Some((fixup, target)) = &opts.autosquash {
        let id = crate::ranges::commit(ctx, &objects, target.as_bytes())?;
        let mut bytes = Vec::new();
        objects.read(&id, &mut bytes)?;
        let commit = Commit::<H>::parse(&bytes)?;
        // Autosquash subjects use the new commit's encoding, not logOutputEncoding.
        let output = encoding.as_deref().unwrap_or(b"UTF-8");
        let mut converted = Vec::new();
        let commit = if commit.encoding().unwrap_or(b"UTF-8").eq_ignore_ascii_case(output) {
            commit
        } else {
            let codec = crate::log::Encoding::parse(output)?;
            Commit::<H>::parse(codec.convert(commit.encoding(), &bytes, &mut converted)?)?
        };
        use message::Autosquash;
        prefix.extend_from_slice(match fixup {
            Autosquash::Fixup => b"fixup! ",
            Autosquash::Squash => b"squash! ",
            Autosquash::Amend | Autosquash::Reword => b"amend! ",
        });
        if opts.reuse.as_ref() != Some(target) {
            for (i, line) in commit
                .message()
                .split(|&b| b == b'\n')
                .skip_while(|s| s.is_empty())
                .take_while(|s| !s.is_empty())
                .enumerate()
            {
                if i > 0 {
                    prefix.push(b' ');
                }
                prefix.extend_from_slice(line.trim_ascii_end());
            }
            prefix.push(b'\n');
        }
        if matches!(fixup, Autosquash::Amend | Autosquash::Reword) {
            let mut original = commit.message();
            // A second amend! must not copy the previous instruction into
            // the replacement body. Keep only its text after the subject.
            if original.starts_with(b"amend!") {
                original = original
                    .windows(2)
                    .position(|s| s == b"\n\n")
                    .and_then(|pos| original.get(pos.saturating_add(2)..))
                    .unwrap_or_default();
            }
            reused = Some(original.to_vec());
        }
    }
    opts.override_author(&mut author)?;
    let identity = opts.summary_identity(&author, &committer)?;
    let quote = ctx.repo.config.boolean("core.quotepath", true)?;
    let old_tree = if opts.amend {
        parents.first().map(|p| revision::tree(&objects, *p, &mut Vec::new())).transpose()?
    } else {
        current.as_ref().map(|c| c.tree)
    };
    let author_env = author_environment(&author)?;
    if automatic && reused.is_none() && editor.is_some() && template.is_none() {
        reused = Some(opts.read()?);
    }
    // Prepare optional status text before reserving either index: unsupported
    // display modes must not be discovered after a hook or object write.
    let mut draft = if let Some(editor) = &editor
        && opts.paths.is_empty()
        && !opts.interactive
        && !opts.patch
        && parents.len() < 2
    {
        editor.status(ctx, opts, old_tree, &author, &committer)?
    } else {
        editor::Draft::default()
    };
    let mut blobs = summary::Bodies::default();
    let (mut candidate, temporary) = if opts.patch || opts.interactive {
        let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let selected = if opts.patch {
            let specs = opts.paths.iter().map(|p| p.as_bytes().to_vec()).collect::<Vec<_>>();
            add::patch::plan(ctx, base, &specs, add::patch::Mode::Configured(opts.patch_settings))?
        } else {
            add::interactive::plan(ctx, base, &opts.paths)?
        };
        let candidate = match selected {
            Some(mut checked) => {
                let tree = checked.tree(ctx, &objects)?;
                Candidate { tree, lock: Some(checked.close(ctx)?) }
            }
            None => prepare(ctx, &objects, false)?,
        };
        (candidate, None)
    } else if opts.paths.is_empty() && !opts.amend_only {
        (prepare_with_blobs(ctx, &objects, opts.all, (!opts.quiet).then_some(&mut blobs))?, None)
    } else {
        let Some(selected) = partial(ctx, &objects, opts, head.id)? else {
            return Ok(if opts.include { ExitStatus::Fatal } else { ExitStatus::Failure });
        };
        selected
    };
    // The preflight projection cannot see how -a resolves unmerged entries.
    // Render the checked candidate, without publishing it before the editor.
    if opts.all
        && replay.is_some()
        && !draft.comments.is_empty()
        && let (Some(editor), Some(lock)) = (&editor, &candidate.lock)
    {
        let original = std::mem::replace(&mut ctx.repo.layout.index_file, lock.path().to_owned());
        let staged = editor.status(ctx, opts, old_tree, &author, &committer);
        ctx.repo.layout.index_file = original;
        draft = staged?;
    }
    ctx.author_env = Some(author_env);
    let layout = &ctx.repo.layout;
    let index = temporary
        .as_ref()
        .map(Private::editable_path)
        .or_else(|| candidate.lock.as_ref().map(Held::path))
        .unwrap_or(&layout.index_file);
    let pre = if opts.verify { ctx.commit_hook(Hook::PreCommit(index), opts.edit)? } else { Outcome::Absent };
    if pre == Outcome::Veto {
        return Ok(ExitStatus::Failure);
    }
    let mut message = match reused {
        Some(text) => text,
        None => match &template {
            Some(path) => read_template(path)?,
            None => opts.read()?,
        },
    };
    if !prefix.is_empty() {
        if !message.is_empty() && prefix.ends_with(b"\n") {
            prefix.push(b'\n');
        }
        prefix.append(&mut message);
        message = prefix;
    }
    opts.finish(&mut message, &committer, ctx)?;
    if automatic {
        let ch = match editor::choose_comment(&message) {
            Ok(ch) => ch,
            Err(error) => {
                crate::effects::sequence::save_failed_message(ctx, &message, prior_draft)?;
                return Err(error);
            }
        };
        if let Some(editor) = &mut editor {
            editor.set_prefix(ch, &mut draft.comments);
        } else if cleanup_prefix.is_some() {
            cleanup_prefix = Some(vec![ch]);
        }
    }
    if let Some(editor) = &editor
        && opts.include_status
    {
        editor.append_status(&mut message, opts, draft, has_cut);
    }
    let draft = crate::effects::message::Message::replay_checked(ctx, &message, prior_draft)?;
    // Git decides emptiness from the original candidate, even when pre-commit replaced it.
    let empty = fori_core::hash_object::<H>(ObjectKind::Tree, b"")?;
    let compare = if pre == Outcome::Passed && !opts.amend && !opts.allow_empty {
        let now = refs.resolve(RefName::new(b"HEAD")?)?.id;
        if now == head.id {
            old_tree
        } else {
            now.map(|id| revision::tree(&objects, id, &mut Vec::new())).transpose()?
        }
    } else {
        old_tree
    };
    // FROM_MERGE permits an unchanged tree even when parent reduction leaves only HEAD.
    if merge.is_none() && !opts.allow_empty && parents.len() < 2 && candidate.tree == compare.unwrap_or(empty) {
        // This is already a failed commit, not a refusal. Optional diagnostics
        // must neither publish an index refresh nor replace that exit status.
        if let Ok(report) = status::empty_commit(ctx, &opts.status, opts.include.then_some(opts.paths.as_slice())) {
            ctx.out.write_all(&report).map_err(output_error)?;
        } else {
            ctx.out.write_all(b"nothing to commit, working tree clean\n").map_err(output_error)?;
        }
        return Ok(ExitStatus::Failure);
    }
    if pre == Outcome::Passed {
        let after = Snapshot::<H>::read(index)?;
        candidate.tree = crate::stage::index_tree(&objects, &after.index)?;
    }
    let message_arg = draft.argument(ctx)?;
    let prepare_message = match &opts.reuse {
        Some(rev) => Hook::ReuseMessage(index, message_arg, rev),
        None if opts.supplied => Hook::PrepareMessage(index, message_arg),
        None if squash => Hook::SquashMessage(index, message_arg),
        None if merge_message => Hook::ResolutionMessage(index, message_arg),
        None => Hook::Draft(index, message_arg, template.is_some()),
    };
    if ctx.commit_hook(prepare_message, opts.edit)? == Outcome::Veto {
        return Ok(ExitStatus::Failure);
    }
    if let Some(editor) = &editor
        && !editor.run(ctx, index, draft.path())?
    {
        let _ = writeln!(std::io::stderr(), "error: there was a problem with the editor");
        return Ok(ExitStatus::Failure);
    }
    if opts.verify && ctx.commit_hook(Hook::CommitMessage(index, message_arg), opts.edit)? == Outcome::Veto {
        return Ok(ExitStatus::Failure);
    }
    if let Some(lock) = &temporary {
        lock.seal_edit()?;
    }
    let mut message = draft.read()?;
    let cleanup_prefix = editor.map(|e| e.prefix).or(cleanup_prefix);
    if (opts.cleanup == message::Cleanup::Scissors || opts.verbose > 0)
        && let Some(prefix) = &cleanup_prefix
    {
        message.truncate(cut_at(&message, prefix));
    }
    if message.contains(&0) {
        return Err(Error::invalid("NUL in commit message"));
    }
    let strip_prefix = if opts.cleanup == message::Cleanup::Strip { cleanup_prefix.as_deref() } else { None };
    if opts.cleanup != message::Cleanup::Verbatim {
        let raw = std::mem::take(&mut message);
        crate::config::editor::strip(&raw, strip_prefix, &mut message);
    }
    if !opts.allow_empty_message
        && (message.is_empty() || opts.cleanup != message::Cleanup::Verbatim)
        && message_is_empty(&message)
    {
        let _ = writeln!(std::io::stderr(), "Aborting commit due to empty commit message.");
        return Ok(ExitStatus::Failure);
    }
    if !opts.allow_empty_message
        && opts.cleanup != message::Cleanup::Verbatim
        && let Some(path) = &template
        && untouched(&message, path, strip_prefix)?
    {
        let _ = writeln!(std::io::stderr(), "Aborting commit; you did not edit the message.");
        return Ok(ExitStatus::Failure);
    }
    if !opts.allow_empty_message
        && opts.autosquash.is_some()
        && message.starts_with(b"amend! ")
        && message
            .windows(2)
            .position(|s| s == b"\n\n")
            .and_then(|pos| message.get(pos.saturating_add(2)..))
            .is_none_or(|body| body.trim_ascii().is_empty())
    {
        let _ = writeln!(std::io::stderr(), "Aborting commit due to empty commit message body.");
        return Ok(ExitStatus::Failure);
    }
    let mut body = Commit::prefix(candidate.tree, parents.iter().copied(), &author, &committer);
    body.push(b'\n');
    if let Some(encoding) = &encoding {
        body.extend_from_slice(b"encoding ");
        body.extend_from_slice(encoding);
        body.push(b'\n');
    }
    body.extend_from_slice(&extra);
    body.push(b'\n');
    body.extend_from_slice(&message);
    if encoding.is_none() {
        repair_utf8(&mut body);
    }
    if let Some(key) = signing {
        let signature = crate::signature::sign(ctx, &body, Some(key))?;
        insert_signature(&mut body, &signature, H::FORMAT)?;
    }
    let store_phase = fori_core::trace::region("commit", "commit-object");
    let mut transaction = objects.transaction();
    let id = transaction.write(ObjectKind::Commit, &body)?;
    let reused = !transaction.staged(&id);
    transaction.commit_one(id, ObjectKind::Commit, &body)?;
    if reused {
        let mut stored = Vec::new();
        if objects.read(&id, &mut stored)? != ObjectKind::Commit || stored != body {
            return Err(Error::corrupt("stored commit"));
        }
    }
    drop(store_phase);
    let title = message.split(|c| *c == b'\n').next().unwrap_or_default();
    let action = std::env::var_os("GIT_REFLOG_ACTION").unwrap_or_else(|| {
        if opts.amend {
            "commit (amend)"
        } else if head.id.is_none() {
            "commit (initial)"
        } else if merge.is_some() {
            "commit (merge)"
        } else if matches!(replay, Some(state::Replay::Pick(_))) {
            "commit (cherry-pick)"
        } else {
            "commit"
        }
        .into()
    });
    let log = [action.as_bytes(), b": ", title].concat();
    let edit = Edit {
        name: RefName::new(b"HEAD")?,
        expected: head.id.map_or(Expected::Missing, Expected::Id),
        change: Change::Set(id),
        follow: Follow::Dereference,
        message: &log,
    };
    if let Some(raw) = merge
        && crate::bounded::Budget::new(64 * 65).file(&ctx.repo.layout.git_dir.join("MERGE_HEAD"))? != raw
    {
        return Err(Error::invalid("MERGE_HEAD changed during commit"));
    }
    state::commit(ctx, &*refs, &objects, edit, &committer, candidate.lock, commit_state)?;
    // The temporary partial-commit index is only for pre-publication hooks.
    let retired = temporary.map(Private::discard).transpose().inspect_err(|_| refs::warn_head(&edit));
    if rerere {
        crate::rerere::record::<H>(ctx)?;
    }
    let after_output = minimum.is_some()
        && retired.is_ok()
        && rewrite.is_none()
        && upkeep.as_ref().is_some_and(|auto| auto.after_output(ctx));
    if !after_output && let Some(auto) = &upkeep {
        auto.notify::<H>(ctx, opts.quiet);
    }
    let _ = ctx.commit_hook(Hook::PostCommit, opts.edit);
    if let (Some(rewrite), Some(old)) = (rewrite, head.id) {
        rewrite.amended_as(ctx, &*refs, &objects, format!("{old} {id}\n").as_bytes(), Some(&author));
    }
    retired?;
    let output = (|| {
        if let Some(minimum) = minimum {
            let _phase = fori_core::trace::region("commit", "summary");
            let hex = id.hex();
            let short = revision::abbreviated(&objects, id, &hex, minimum)?;
            let mut subject = Vec::new();
            crate::pretty::commit_subject(&message, &mut subject);
            subject.extend_from_slice(&identity);
            let title = subject.as_slice();
            if parents.len() > 1 {
                let name = head.name.strip_prefix(b"refs/heads/").unwrap_or(b"detached HEAD");
                ctx.line(&[b"[".as_slice(), name, b" ", short, b"] ", title].concat())?;
            } else {
                summary::print_configured(
                    ctx.out,
                    (&objects, &mut blobs),
                    // Ordinary commit uses the default limit, unlike sequencer summaries.
                    (&head.name, head.id.is_none(), quote, 1000),
                    short,
                    title,
                    old_tree,
                    candidate.tree,
                )?;
            }
        }
        Ok(ExitStatus::Success)
    })();
    if after_output && let Some(auto) = upkeep {
        let flush = ctx.out.flush();
        auto.notify::<H>(ctx, opts.quiet);
        output?;
        flush.map_err(crate::output_error)?;
        return Ok(ExitStatus::Success);
    }
    output
}

pub(super) fn insert_signature(body: &mut Vec<u8>, signature: &[u8], format: Format) -> Result<()> {
    let separator = body.windows(2).position(|w| w == b"\n\n").ok_or_else(|| Error::corrupt("commit headers"))?;
    let text = body.split_off(separator.saturating_add(1));
    body.extend_from_slice(match format {
        Format::Sha1 => b"gpgsig",
        Format::Sha256 => b"gpgsig-sha256",
    });
    for line in signature.split_inclusive(|&c| c == b'\n') {
        body.push(b' ');
        body.extend_from_slice(line);
    }
    body.extend_from_slice(&text);
    Ok(())
}

pub(super) fn author_environment(ident: &[u8]) -> Result<[OsString; 3]> {
    let invalid = || Error::corrupt("author identity");
    let mut fields = ident.splitn(2, |b| *b == b'<');
    let name = fields.next().ok_or_else(invalid)?.trim_ascii_end();
    let mut tail = fields.next().ok_or_else(invalid)?.splitn(2, |b| *b == b'>');
    let email = tail.next().ok_or_else(invalid)?;
    if name.is_empty() {
        return Err(Error::invalid(format!("empty ident name (for <{}>) not allowed", String::from_utf8_lossy(email))));
    }
    let stamp = tail.next().ok_or_else(invalid)?.trim_ascii_start();
    let mut date = OsString::from("@");
    date.push(OsStr::from_bytes(stamp));
    Ok([OsStr::from_bytes(name).to_owned(), OsStr::from_bytes(email).to_owned(), date])
}
