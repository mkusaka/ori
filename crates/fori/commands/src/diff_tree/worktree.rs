use super::{
    AttrWalk, Command, Output,
    queue::{Queue, name},
};
use crate::{stage, working};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use fori_diff::{Change, Intent, Item, staged};
use fori_index::{Comparison, StatOptions};
use fori_repo::Repository;
use fori_work::{Cleaned, Cleaner, FileStat, Observation, ObservedRead, Selection, Untracked, scan_pages};

// Revision counts are parsed first; named stages in the remaining arguments win.
pub(super) fn stage_args(args: &mut std::borrow::Cow<'_, [std::ffi::OsString]>) -> Result<(Option<u8>, bool)> {
    let mut quiet = false;
    let mut named = None;
    let mut count = None;
    let mut kept: Option<Vec<_>> = None;
    let end = args.iter().position(super::options::ends_options).unwrap_or(args.len());
    let mut iter = args[..end].iter().enumerate();
    while let Some((i, arg)) = iter.next() {
        let value = arg.as_encoded_bytes();
        let number = match value {
            b"--base" | b"--ours" | b"--theirs" => {
                named = Some(match value {
                    b"--base" => 1,
                    b"--ours" => 2,
                    _ => 3,
                });
                None
            }
            b"-q" => {
                quiet = true;
                None
            }
            b"-n" | b"--max-count" => Some(
                iter.next()
                    .ok_or_else(|| {
                        Error::invalid(if value == b"-n" {
                            "-n requires an argument"
                        } else {
                            "Option '--max-count' requires a value"
                        })
                    })?
                    .1
                    .as_encoded_bytes(),
            ),
            [b'-', digits @ ..] if digits.first().is_some_and(u8::is_ascii_digit) => Some(digits),
            _ if let Some(n) = value.strip_prefix(b"-n").or_else(|| value.strip_prefix(b"--max-count=")) => Some(n),
            _ => {
                if let Some(ref mut flags) = kept {
                    flags.push(arg.clone());
                }
                continue;
            }
        };
        kept.get_or_insert_with(|| args[..i].to_vec());
        if let Some(n) = number {
            let n = std::str::from_utf8(n)
                .ok()
                .and_then(|s| s.parse::<i32>().ok())
                .ok_or_else(|| Error::invalid(format!("'{}': not an integer", String::from_utf8_lossy(n))))?;
            count = match n {
                -1 => None,
                ..0 => Some(2),
                _ => Some(n.min(4) as u8),
            };
        }
    }
    if let Some(mut flags) = kept {
        flags.extend_from_slice(&args[end..]);
        *args = std::borrow::Cow::Owned(flags);
    }
    Ok((named.or(count), quiet))
}

pub(super) fn blob<H: HashKind>(
    ctx: &crate::Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    path: &[u8],
) -> Result<(Item<H>, Vec<u8>, u32)> {
    let base = crate::ls_files::snapshot::<H>(&ctx.repo)?;
    let stat = match fori_work::literal(&ctx.repo, &base.index, path, Untracked::Unfiltered)? {
        fori_work::Literal::Tracked { stat: Some(file), .. } | fori_work::Literal::Untracked(file) => file,
        _ => return Err(Error::invalid("expected a worktree file")),
    };
    let policy = working::policy(ctx)?;
    let initial_mode = working::mode(&stat, None, policy)?;
    let mut reader = store.reader();
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| {
        if reader.read(id, buf)? != ObjectKind::Blob {
            return Err(Error::corrupt("expected blob"));
        }
        Ok(())
    })?;
    let mut bytes = Vec::new();
    let (item, read) = read_side(&mut cleaner, path, &stat, (initial_mode, policy, false), &mut bytes)?;
    let item = if read.is_some() { item } else { None };
    Ok((item.unwrap_or(Item { id: Id::null(), mode: 0 }), bytes, initial_mode))
}

fn read_side<H: HashKind, F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<()>>(
    cleaner: &mut Cleaner<'_, H, F>,
    path: &[u8],
    file: &FileStat,
    (prior, policy, verify): (u32, StatOptions, bool),
    bytes: &mut Vec<u8>,
) -> Result<(Option<Item<H>>, Option<Cleaned>)> {
    let read = if verify {
        ObservedRead::Content(cleaner.read(path, file, bytes)?)
    } else {
        cleaner.read_observed(path, file, bytes)?
    };
    let (stat, read) = match read {
        ObservedRead::Content(read) => (read.stat, Some(read)),
        ObservedRead::Changed(stat) => (stat, None),
        ObservedRead::Missing => return Ok((None, None)),
    };
    let mode = working::mode(&stat, Some(prior), policy)?;
    Ok((Some(Item { mode, id: hash_object(ObjectKind::Blob, bytes)? }), read))
}

pub(super) struct Plans<H: HashKind> {
    pub parent: Option<Refresh<H>>,
    pub children: Vec<super::gitlinks::ChildRefresh<H>>,
}

pub(super) struct Refresh<H: HashKind> {
    pub base: stage::Snapshot<H>,
    pub updates: working::Updates<H>,
}

/// A tracked file whose index entry only needs new stat data, if its content is unchanged.
fn stale<H: HashKind>(e: &fori_index::Entry<'_, H>, f: &FileStat, policy: StatOptions, empty: bool) -> Result<bool> {
    Ok(e.stage == 0
        && e.mode != fori_diff::DIRECTORY
        && !e.flags.intent_to_add
        && !e.flags.skip_worktree
        && !e.flags.assume_valid
        && f.mode & 0o170000 != 0o040000
        && e.stat.compare(e.mode, &f.stat, f.mode, policy, empty, false) != Comparison::Clean
        && working::mode(f, Some(e.mode), policy)? == e.mode)
}

// The tree/index walk omits unchanged paths. Merge its exceptions with the
// ordered tracked slots, retaining tree-only deletions between slots.
pub(super) fn compare<H: HashKind>(
    output: &mut Output<'_, '_, H>,
    repo: &Repository,
    overrides: &[std::ffi::OsString],
    policy: StatOptions,
    (command, refresh): (Command, bool),
    tree: Option<Id<H>>,
    base: stage::Snapshot<H>,
) -> Result<Plans<H>> {
    let verify = output.opts.verify_worktree;
    let plumbing_selection = matches!(command, Command::Files | Command::Index)
        && (output.opts.rotate.is_some() || !output.opts.find_objects.is_empty());
    let mut plans = Plans { parent: None, children: Vec::new() };
    if let Some(links) = &mut output.links {
        links.check_index(&base.index)?;
    }
    let mut watch = crate::monitor::query(repo, &base)?;
    if watch.reuse && !verify && tree.is_none() && !output.paths.has_object_mode() {
        return Ok(plans);
    }
    let auto = command == Command::Diff && repo.config.boolean("diff.autorefreshindex", true)?;
    let reveal = repo.config.boolean("core.sparsecheckout", false)?
        && !repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?;
    let mut updates = working::Updates::for_image(&base);
    let mut outside = Vec::new();
    let mut candidates = Vec::new();
    let mut delta = Queue::default();
    let empty_tree = tree.is_some() && tree == Some(hash_object(ObjectKind::Tree, b"")?);
    if tree.is_some() && !empty_tree {
        staged(&stage::Store(output.store), tree, &base.index, Intent::Show, |c| {
            delta.add(c, false);
            Ok(())
        })?;
    }
    let mut changes = delta.pairs.iter().peekable();
    let mut reader = output.store.reader();
    let mut source = crate::check_attr::PathAttributes::new(repo, overrides, &base.index, |id, buf| {
        if reader.read(id, buf)? != ObjectKind::Blob {
            return Err(Error::corrupt("expected blob"));
        }
        Ok(())
    })?;
    let mut bytes = Vec::new();
    let mut conflict = Vec::new();
    let mut combined = false;
    let mut patch_width = output.opts.default_abbrev;
    let mut stages = base.index.cursor();
    // Quiet mode drops the default combined patch, not an explicit --cc.
    let combine = tree.is_none()
        && (output.opts.combined_tree
            || output.opts.patch && !output.opts.quiet && output.opts.worktree_stage.is_none());
    output.batches.defer |= combine && base.index.conflicts().len() != 0;
    let mut conflict_item = None;
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    let timestamp = base.timestamp();
    let scope = if command == Command::Diff {
        fori_work::ScanPlan::paths(repo, &base.index, output.paths)?
    } else {
        Default::default()
    };
    let mut slots = Vec::new();
    let mut stats = Vec::new();
    let selection = if !verify
        && !empty_tree
        && command == Command::Diff
        && !scope.active()
        && !output.paths.needs_attributes()
        && !output.paths.has_object_mode()
        && watch.scope().active()
    {
        // An omitted ordinary clean slot's worktree side equals the index.
        // The ordered staged-delta merge below still emits its tree-side changes.
        let scan = watch.scan_incremental(repo, &base, Untracked::No, true)?;
        let watched = watch.scope();
        for (slot, stat) in base.index.slots().zip(scan.tracked) {
            if watched.tracked(base.index.path(slot)?) {
                slots.push(slot);
                stats.push(stat);
            }
        }
        Selection::Observed(&slots, &stats)
    } else if scope.active() {
        for slot in base.index.slots() {
            if scope.selected(slot) {
                slots.push(slot);
            }
        }
        Selection::Slots(&slots)
    } else {
        Selection::All(Untracked::No)
    };
    scan_pages(repo, &base.index, selection, |page| {
        for (slot, obs) in page.tracked() {
            let e = base.index.entry(slot)?;
            if e.mode == fori_diff::DIRECTORY {
                continue;
            }
            // In the usual index/worktree comparison a clean slot cannot
            // contribute a pair. Skip path matching and object-id copies.
            let comparison = if let Observation::Present(f) = &obs {
                let cmp = e.stat.compare(e.mode, &f.stat, f.mode, policy, e.id == empty, false);
                // A directory stat cannot vouch for the gitlink: its HEAD
                // lives below .git and need not touch the directory at all.
                let clean = e.stage == 0
                    && e.mode != 0o160000
                    && !e.flags.intent_to_add
                    && cmp == Comparison::Clean
                    && !e.stat.is_racy(e.mode, timestamp, policy.nanoseconds);
                if tree.is_none() && clean {
                    continue;
                }
                Some((cmp, clean))
            } else {
                None
            };
            let path = e.path;
            // An absent intent-to-add file is a deletion of the index's
            // empty blob, but a comparison against a tree has no such base.
            let missing_slot = tree.is_none() && matches!(obs, Observation::Missing);
            let mut before = (!empty_tree
                && (!e.flags.intent_to_add || missing_slot || tree.is_none() && !output.opts.hide_intent))
                .then_some(Item { mode: e.mode, id: e.id });
            while let Some(p) = changes.peek() {
                let key = name(&delta.paths, p.path.clone())?;
                if key > path {
                    break;
                }
                let old = (p.old.mode != 0).then_some(p.old);
                let after = (p.new.mode != 0).then_some(p.new);
                changes.next();
                if key == path {
                    before = old;
                    break;
                }
                // A staged delta without a physical slot can also be a skipped leaf.
                let attrs = AttrWalk::Index.resolve(&mut source, output.paths, key)?;
                output.push_with_attrs(Change { before: old, after, path: key, unmerged: false }, attrs.as_ref())?;
            }
            let matched = if let Some(attrs) = AttrWalk::Index.resolve(&mut source, output.paths, path)? {
                output.paths.matches(path, Some(&attrs))?
            } else if e.mode == 0o160000 {
                output.paths.matches_directory(path, false)?
            } else {
                output.paths.matches(path, None)?
            };
            if !path.starts_with(&output.opts.relative) || !matched {
                // Once a selected stat-only difference triggers refresh, Git
                // also refreshes clean entries outside the pathspec.
                if refresh
                    && auto
                    && let Observation::Present(f) = obs
                    && stale(&e, &f, policy, e.id == empty)?
                {
                    outside.push((slot, f));
                }
                continue;
            }
            if e.stage != 0 {
                let first = conflict != path;
                if first {
                    conflict.clear();
                    conflict.extend_from_slice(path);
                    combined = false;
                    conflict_item = None;
                    if plumbing_selection
                        && matches!(obs, Observation::Present(_))
                        && (output.opts.bodies() || output.opts.detection != super::Detection::Off)
                        && matches!(
                            source.cleaner.indexed_attributes(path)?.get(b"filter"),
                            fori_repo::Attribute::Value(_)
                        )
                    {
                        return Err(Error::unsupported("clean filter before worktree selection"));
                    }
                }
                let combined_names = output.opts.names != super::Names::None;
                if combine {
                    let show = output.opts.patch || combined_names;
                    // Modify/delete conflicts have no second comparison. Git
                    // emits U followed by an ordinary diff against stage 2.
                    if first && let (Some(ours), Some(theirs)) = (stages.get(path, 2)?, stages.get(path, 3)?) {
                        combined = true;
                        // Two-stage conflicts bypass the ordinary queue, even for stat or check alone.
                        if !show {
                            continue;
                        }
                        let parents = [ours, theirs].map(|side| Item { mode: side.mode, id: side.id });
                        bytes.clear();
                        let mode = if let Observation::Present(f) = obs {
                            let gitlink = f.mode & 0o170000 == 0o040000 && parents.iter().any(|p| p.mode == 0o160000);
                            if combined_names {
                                if gitlink { 0o160000 } else { working::mode(&f, Some(e.mode), policy)? }
                            } else if gitlink {
                                // The worktree side of a combined patch has a null
                                // header ID, even when its payload names a child HEAD.
                                let id = crate::ls_files::gitlink::<H>(repo, overrides, path)?.unwrap_or_else(Id::null);
                                bytes.extend_from_slice(b"Subproject commit ");
                                bytes.extend_from_slice(id.hex().as_bytes());
                                bytes.push(b'\n');
                                0o160000
                            } else {
                                read_side(&mut source.cleaner, path, &f, (e.mode, policy, verify), &mut bytes)?
                                    .0
                                    .map_or(0, |item| item.mode)
                            }
                        } else {
                            0
                        };
                        let result = Item { mode, id: Id::null() };
                        let path = output.opts.display_path(path);
                        let combined = super::combined::Combined {
                            path,
                            parents: &parents,
                            sources: &[],
                            result,
                            work: Some(&bytes),
                        };
                        let batch = &mut output.batches;
                        let width = if output.opts.names == super::Names::None {
                            if patch_width == 0 && !output.opts.full_index {
                                patch_width = crate::revision::auto_minimum(output.store)?;
                            }
                            patch_width
                        } else {
                            batch.minimum()?
                        };
                        combined.render(
                            output.store,
                            output.opts,
                            batch.high,
                            width,
                            output.opts.names,
                            &mut output.render.patch,
                        )?;
                        output.out.write_all(&output.render.patch).map_err(crate::output_error)?;
                        output.render.clear_patch();
                    }
                    if combined {
                        continue;
                    }
                }
                if tree.is_none() {
                    if first {
                        let after = match obs {
                            Observation::Present(f) => {
                                let mode = if f.mode & 0o170000 == 0o040000 && e.mode == 0o160000 {
                                    e.mode
                                } else {
                                    working::mode(&f, Some(e.mode), policy)?
                                };
                                Some(Item { mode, id: Id::null() })
                            }
                            Observation::Missing => None,
                        };
                        let mut change = Change { path, before: None, after, unmerged: true };
                        let side = if output.opts.detection == super::Detection::Copies {
                            stages.get(path, output.opts.worktree_stage.unwrap_or(2))?
                        } else {
                            None
                        };
                        let search = output.opts.pickaxe.is_some();
                        if (side.is_some() || search)
                            && change.after.is_some_and(|item| item.mode != 0o160000)
                            && let Observation::Present(file) = obs
                        {
                            change.after =
                                read_side(&mut source.cleaner, path, &file, (e.mode, policy, verify), &mut bytes)?.0;
                            if let Some(item) = &mut change.after {
                                output.queue.remember(item.id, &bytes);
                                conflict_item = Some(*item);
                                if let Some(side) = side {
                                    let equal = item.id == side.id && item.mode == side.mode;
                                    if equal && auto && !search {
                                        item.id = Id::null();
                                    } else if output.opts.reverse || equal {
                                        change.before = Some(*item);
                                    }
                                }
                            }
                        }
                        if output.opts.detection != super::Detection::Off
                            && conflict_item.is_none()
                            && change.after.is_some_and(|item| item.mode != 0o160000)
                            && let Observation::Present(file) = obs
                        {
                            candidates.push((output.queue.pairs.len(), slot, file));
                        }
                        if search && side.is_none() && conflict_item.is_some() {
                            output.selected(change, true)?;
                        } else {
                            output.push_matched(change, after.is_some_and(|item| item.mode == 0o160000))?;
                        }
                    }
                    if e.stage != output.opts.worktree_stage.unwrap_or(2) {
                        continue;
                    }
                    if let Some(item) = conflict_item {
                        let known = output.opts.reverse && output.opts.detection == super::Detection::Copies;
                        if !auto || before != Some(item) {
                            output.selected(Change { path, before, after: Some(item), unmerged: false }, !known)?;
                        }
                        continue;
                    }
                } else if !first {
                    continue;
                }
            }
            let mut unknown = false;
            let mut raced = false;
            let mut dirty = *b"..";
            let mut ignore = crate::status::submodules::Ignore::Untracked;
            if e.mode == 0o160000 || before.is_some_and(|i| i.mode == 0o160000) {
                if let Some(links) = &mut output.links {
                    ignore = links.policy(path, output.opts)?;
                }
                if ignore == crate::status::submodules::Ignore::All {
                    continue;
                }
            }
            // In a sparse checkout a present file is logically unskipped.
            // Keep a manually set skip bit authoritative in ordinary repos.
            let skipped = e.flags.skip_worktree && (!reveal || matches!(obs, Observation::Missing));
            let after = if skipped || e.flags.assume_valid {
                Some(Item { mode: e.mode, id: e.id })
            } else if let (Observation::Present(f), Some((cmp, clean))) = (obs, comparison) {
                if clean {
                    Some(Item { mode: e.mode, id: e.id })
                } else if f.mode & 0o170000 == 0o040000 {
                    let tip = if e.mode == 0o160000
                        && let Some(links) = &output.links
                    {
                        links.inspect::<H>(path, ignore, output.opts, &mut plans.children)?.map(|(id, state)| {
                            dirty = state;
                            id
                        })
                    } else {
                        crate::ls_files::gitlink::<H>(repo, overrides, path)?
                    };
                    match tip {
                        Some(id) => {
                            unknown = e.mode != 0o160000 || e.id != id;
                            Some(Item { mode: 0o160000, id })
                        }
                        None if e.mode == 0o160000 => Some(Item { mode: e.mode, id: e.id }),
                        None => None,
                    }
                } else {
                    let mode = working::mode(&f, Some(e.mode), policy)?;
                    let opts = output.opts;
                    let raw_id = opts.content_exit && opts.names == super::Names::Raw;
                    let detection = opts.detection != super::Detection::Off || opts.break_rewrites;
                    // A stat-dirty file has no worktree ID at pickaxe time. Reject a
                    // miss before cleaning it, unless detection may supply an ID.
                    if plumbing_selection
                        && cmp != Comparison::Clean
                        && !detection
                        && !opts.find_objects.is_empty()
                        && !opts.find_objects.contains(Id::<H>::null().as_bytes())
                        && !before.is_some_and(|old| opts.find_objects.contains(old.id.as_bytes()))
                    {
                        continue;
                    }
                    if plumbing_selection
                        && (detection || opts.bodies() || raw_id || cmp == Comparison::Clean)
                        && matches!(
                            source.cleaner.indexed_attributes(path)?.get(b"filter"),
                            fori_repo::Attribute::Value(_)
                        )
                    {
                        return Err(Error::unsupported("clean filter before worktree selection"));
                    }
                    if !output.opts.bodies()
                        && !raw_id
                        && ((!auto && e.stage != 0)
                            // Plumbing reports a stale index stat even if the
                            // file would clean to the very same blob. Only a
                            // racy *match* still requires checking contents.
                            || (!auto && cmp != Comparison::Clean)
                            || (before.is_some_and(|old| old.id == e.id)
                                && !e.flags.intent_to_add
                                && (matches!(cmp, Comparison::ModeChanged | Comparison::TypeChanged)
                                    || cmp == Comparison::DataChanged && e.stat.size != 0)))
                    {
                        // Detection keeps the queue intact until the walk finishes.
                        // Defer reading a stat-only pair until it has a counterpart.
                        if output.opts.detection != super::Detection::Off
                            && (before.is_none()
                                || output.opts.reverse && output.opts.detection == super::Detection::Copies)
                        {
                            candidates.push((output.queue.pairs.len(), slot, f));
                        }
                        output.selected(
                            Change { path, before, after: Some(Item { mode, id: Id::null() }), unmerged: false },
                            true,
                        )?;
                        continue;
                    }
                    // A regular modification is not a rename candidate. If
                    // the selected output needs only its ID, stream the hash.
                    let contentless = !opts.bodies()
                        && !opts.break_rewrites
                        && (opts.detection == super::Detection::Off
                            || opts.detection == super::Detection::Renames
                                && before.is_some_and(|item| item.mode & 0o170000 == 0o100000)
                                && mode & 0o170000 == 0o100000);
                    let streamed = if contentless { source.cleaner.hash_large_raw(path, &f, !verify)? } else { None };
                    let has_body = streamed.is_none();
                    let (after, read) = if let Some((read, id)) = streamed {
                        let mode = working::mode(&read.stat, Some(e.mode), policy)?;
                        (Some(Item { mode, id }), Some(read))
                    } else {
                        read_side(&mut source.cleaner, path, &f, (e.mode, policy, verify), &mut bytes)?
                    };
                    if let Some(item) = after {
                        raced = read.is_none();
                        if refresh
                            && auto
                            && e.stage == 0
                            && !e.flags.intent_to_add
                            && let Some(read) = read
                        {
                            updates.filter_ran |= read.filter_ran;
                            if cmp == Comparison::Clean {
                                updates.compared(slot);
                            } else if item.id == e.id && item.mode == e.mode && before == after {
                                updates.push(path, working::Action::Refresh(read.stat.stat));
                            }
                        }
                        if !auto && e.stage != 0 && before == after && opts.names != super::Names::None {
                            output.selected(Change { path, before, after, unmerged: false }, true)?;
                            continue;
                        }
                        unknown = raced
                            || item.id != e.id
                            || item.mode != e.mode
                            || e.flags.intent_to_add
                            || !auto && cmp != Comparison::Clean;
                        if has_body
                            && (before != after || raced)
                            && (output.opts.bodies() || output.opts.detection != super::Detection::Off)
                        {
                            output.queue.remember(item.id, &bytes);
                        }
                    }
                    after
                }
            } else {
                None
            };
            // diff-index -m compares missing paths as if their indexed
            // content were checked out. Staged edits still produce pairs.
            let after = after.or_else(|| output.opts.match_missing.then_some(Item { mode: e.mode, id: e.id }));
            if before != after || raced || dirty != *b".." {
                output.with_dirty(Change { path, before, after, unmerged: false }, unknown, dirty)?;
            }
        }
        Ok(())
    })?;
    for p in changes {
        let path = name(&delta.paths, p.path.clone())?;
        let attrs = AttrWalk::Index.resolve(&mut source, output.paths, path)?;
        output.push_with_attrs(
            Change {
                path,
                before: (p.old.mode != 0).then_some(p.old),
                after: (p.new.mode != 0).then_some(p.new),
                unmerged: false,
            },
            attrs.as_ref(),
        )?;
    }
    let mut includes = |path: &[u8]| {
        let attrs = AttrWalk::Index.resolve(&mut source, output.paths, path)?;
        output.paths.matches(path, attrs.as_ref())
    };
    output.queue.unchanged(&stage::Store(output.store), tree, &mut includes, output.opts)?;
    // In a files-to-index comparison the unchanged tracked side is the
    // index minus the changed paths, including when deletions reverse to adds.
    if tree.is_none()
        && output.opts.harder
        && output.opts.detection == super::Detection::Copies
        && output.queue.pairs.iter().any(|p| p.status == b'A')
    {
        let mut changed = std::collections::HashSet::new();
        for pair in &output.queue.pairs {
            changed.insert(name(&output.queue.paths, pair.path.clone())?.to_vec());
        }
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if entry.stage == 0 && !entry.flags.intent_to_add && !changed.contains(entry.path) && includes(entry.path)?
            {
                output.queue.copy_source(entry.path, Item { mode: entry.mode, id: entry.id });
            }
        }
    }
    // A present conflict is a detection destination even though its status stays U.
    if output.opts.detection != super::Detection::Off
        && output.queue.pairs.iter().any(|p| p.status == b'A' || p.status == b'U' && p.new.mode != 0)
        && output.queue.pairs.iter().any(|p| p.rename_source(output.opts.detection))
    {
        // Detection hashes candidates even when the patch reader already has their bytes.
        for pair in &mut output.queue.pairs {
            let candidate =
                if output.opts.reverse { pair.rename_source(output.opts.detection) } else { pair.status == b'A' };
            if candidate {
                pair.unknown = false;
            }
        }
        for (i, slot, file) in candidates {
            let entry = base.index.entry(slot)?;
            let (item, read) =
                read_side(&mut source.cleaner, entry.path, &file, (entry.mode, policy, verify), &mut bytes)?;
            let raced = item.is_some() && read.is_none();
            updates.filter_ran |= read.is_some_and(|read| read.filter_ran);
            let pair = output.queue.pairs.get_mut(i).ok_or_else(|| Error::corrupt("missing worktree candidate"))?;
            let side = item.unwrap_or(Item { mode: 0, id: Id::null() });
            if output.opts.reverse && pair.status != b'U' {
                pair.old = side;
            } else {
                pair.new = side;
            }
            if pair.status != b'U' && pair.old == pair.new && !raced {
                pair.status = b'=';
            } else {
                if pair.status != b'U' {
                    pair.status = stage::letter(Change {
                        path: entry.path,
                        before: (pair.old.mode != 0).then_some(pair.old),
                        after: (pair.new.mode != 0).then_some(pair.new),
                        unmerged: false,
                    });
                }
                if let Some(item) = item {
                    output.queue.remember(item.id, &bytes);
                }
            }
        }
    }
    // These are stat-only edits to physical leaves. Keep collapsed rows intact.
    if updates.is_empty() || base.index.extension(b"link").is_some() {
        return Ok(plans);
    }
    if scope.active() && refresh && auto {
        slots.clear();
        for slot in base.index.slots() {
            if !scope.selected(slot) {
                slots.push(slot);
            }
        }
        scan_pages(repo, &base.index, Selection::Slots(&slots), |page| {
            for (slot, obs) in page.tracked() {
                let e = base.index.entry(slot)?;
                if let Observation::Present(f) = obs
                    && stale(&e, &f, policy, e.id == empty)?
                {
                    outside.push((slot, f));
                }
            }
            Ok(())
        })?;
    }
    for (slot, file) in outside {
        let entry = base.index.entry(slot)?;
        if let Ok(Some((read, id))) = source.cleaner.hash_large_raw(entry.path, &file, !verify) {
            if id == entry.id && working::mode(&read.stat, Some(entry.mode), policy)? == entry.mode {
                updates.push(entry.path, working::Action::Refresh(read.stat.stat));
            }
            continue;
        }
        let read = if verify {
            source.cleaner.read(entry.path, &file, &mut bytes).map(ObservedRead::Content)
        } else {
            source.cleaner.read_observed(entry.path, &file, &mut bytes)
        };
        if let Ok(ObservedRead::Content(read)) = read {
            updates.filter_ran |= read.filter_ran;
            if working::mode(&read.stat, Some(entry.mode), policy)? == entry.mode
                && hash_object::<H>(ObjectKind::Blob, &bytes)? == entry.id
            {
                updates.push(entry.path, working::Action::Refresh(read.stat.stat));
            }
        }
    }
    if verify {
        working::preflight_racy(&base, &mut source.cleaner)?;
    } else {
        working::preflight_observed(&base, &mut source.cleaner)?;
    }
    drop(source);
    plans.parent = Some(Refresh { base, updates });
    Ok(plans)
}
