use super::map::{Entry, Plan, Tags};
use crate::{Context, effects, ranges};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::History;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, Query, RefName, RefPage, RefStore};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    New,
    Same,
    Advance,
    Replace,
    Tag,
    Reject,
}
impl Action {
    pub(crate) fn flag(self) -> u8 {
        match self {
            Self::New => b'*',
            Self::Same => b'=',
            Self::Advance => b' ',
            Self::Replace => b'+',
            Self::Tag => b't',
            Self::Reject => b'!',
        }
    }
}

pub(crate) struct Mapping {
    force: bool,
    wildcard: bool,
    peer_changed: bool,
}

pub(crate) type Mapped<'a, H> = Update<'a, H, Mapping>;
pub(crate) type Decided<'a, H> = Update<'a, H, Action>;

pub(crate) struct Update<'a, H: HashKind, State> {
    pub source: &'a [u8],
    pub dest: Option<RefName<'a>>,
    pub old: Option<Id<H>>,
    pub new: Id<H>,
    pub entry: Entry,
    pub action: State,
}

// Take the observation before contacting the peer, not after a delayed advertisement.
pub(crate) fn tracking<H: HashKind>(
    refs: &dyn RefStore<H>,
    specs: &[super::refspec::Spec<'_>],
    configured: &[super::refspec::Spec<'_>],
) -> Result<HashMap<Vec<u8>, Id<H>>> {
    fetch_tracking(refs, specs, configured, Tags::None)
}

pub(crate) fn fetch_tracking<H: HashKind>(
    refs: &dyn RefStore<H>,
    specs: &[super::refspec::Spec<'_>],
    configured: &[super::refspec::Spec<'_>],
    tags: Tags,
) -> Result<HashMap<Vec<u8>, Id<H>>> {
    let mut observed = HashMap::new();
    // The usual mapping needs only refs/remotes/<remote>/, not every remote.
    let mut prefixes =
        specs.iter().chain(configured).filter_map(|s| s.destination).filter_map(|dst| dst.split(|&c| c == b'*').next());
    let tag_prefix = b"refs/tags/".as_slice();
    let mut implicit = tags == Tags::All || tags.may_follow(specs, configured);
    let mut scan = |prefix: &[u8]| {
        ranges::ref_pages(refs, prefix, |page| {
            observed.extend(page.rows().map(|r| (r.name.to_vec(), r.id)));
            Ok(())
        })
    };
    if let Some(mut prefix) = prefixes.next() {
        for next in prefixes {
            let common = prefix.iter().zip(next).take_while(|(a, b)| a == b).count();
            prefix = prefix.split_at(common).0;
        }
        // Spec::expand qualifies short destinations before publication.
        if !prefix.starts_with(b"refs/") {
            prefix = b"refs/";
        }
        if implicit && prefix.starts_with(tag_prefix) {
            prefix = tag_prefix;
        }
        scan(prefix)?;
        implicit &= !tag_prefix.starts_with(prefix);
    }
    // Including tags in the common prefix would scan every other remote too.
    if implicit {
        scan(tag_prefix)?;
    }
    Ok(observed)
}

pub(crate) fn expected<H: HashKind>(observed: &HashMap<Vec<u8>, Id<H>>, name: &[u8]) -> Expected<'static, H> {
    observed.get(name).copied().map_or(Expected::Missing, Expected::Id)
}

#[test]
fn tracking_edits_require_the_original_tip_or_absence() -> Result<()> {
    let old = Id::<fori_core::Sha1>::parse(b"1111111111111111111111111111111111111111")?;
    let name = b"refs/remotes/origin/main";
    let observed = HashMap::from([(name.to_vec(), old)]);
    assert_eq!(expected(&observed, name), Expected::Id(old));
    assert_eq!(expected(&observed, b"refs/remotes/origin/new"), Expected::Missing);
    Ok(())
}

// An incomplete candidate lookup is not evidence that the remaining destinations are absent.
fn complete_destinations<H: HashKind>(page: &RefPage<H>, next: fori_refs::Next) -> Result<&RefPage<H>> {
    if next == fori_refs::Next::More {
        return Err(Error::invalid("incomplete fetch destination lookup"));
    }
    Ok(page)
}

#[test]
fn only_complete_lookups_can_establish_missing_destinations() -> Result<()> {
    let page = RefPage::<fori_core::Sha1>::default();
    assert!(complete_destinations(&page, fori_refs::Next::More).is_err());
    assert!(complete_destinations(&page, fori_refs::Next::Done)?.rows().next().is_none());
    Ok(())
}

pub(crate) fn prepare<'a, H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    plan: &'a Plan<'_, H>,
    observed: &HashMap<Vec<u8>, Id<H>>,
    planned: Option<&super::map::PlannedRefs<H>>,
    force: bool,
    update_head: bool,
) -> Result<Vec<Mapped<'a, H>>> {
    let layout = &ctx.repo.layout;
    let mut targets = Vec::new();
    let mut rows = Vec::with_capacity(plan.rows.len());
    let mut head = None;
    for row in &plan.rows {
        let dest = row.destination(&plan.destinations).map(RefName::qualified).transpose()?;
        if let Some(name) = dest {
            let bytes = name.as_bytes();
            if bytes.starts_with(b"refs/heads/") {
                if !update_head && let Some(root) = &layout.worktree {
                    if head.is_none() {
                        head = Some(refs.resolve(RefName::new(b"HEAD")?)?.name);
                    }
                    if head.as_deref() == Some(bytes) {
                        return Err(checked_out(bytes, root));
                    }
                }
            } else if !bytes.starts_with(b"refs/")
                || bytes.starts_with(b"refs/bisect/")
                || bytes.starts_with(b"refs/rewritten/")
                || bytes.starts_with(b"refs/worktree/")
            {
                return Err(Error::unsupported("fetch destination namespace"));
            }
            targets.push(name);
        }
        rows.push(Update {
            source: row.source,
            dest,
            old: None,
            new: row.id,
            entry: row.entry,
            action: Mapping { force: force || row.force, wildcard: row.wildcard, peer_changed: false },
        });
    }
    if !update_head {
        check_branches(ctx, refs, targets.iter().map(|name| name.as_bytes()))?;
    }
    let mut page = RefPage::default();
    let next = refs.read_batch(Query::Candidates(&targets), &mut page)?;
    let old: HashMap<_, _> =
        complete_destinations(&page, next)?.rows().map(|r| (r.name, (r.id, r.symbolic.is_some()))).collect();
    let mut explicit_symref = false;
    rows.retain_mut(|row| {
        let Some(name) = row.dest.map(RefName::as_bytes) else { return true };
        let mut current = old.get(name).copied();
        // Compare the physical observation, not the earlier child's future edit.
        row.action.peer_changed = observed.get(name).copied() != current.map(|(id, _)| id);
        if let Some(planned) = planned
            && !matches!(current, Some((_, true)))
        {
            current = planned.expected(name, current.map(|(id, _)| id)).map(|id| (id, false));
        }
        let Some((id, symbolic)) = current else { return true };
        if row.entry == Entry::AutoTag {
            return false;
        }
        // Git remote.c:ignore_symref_update excludes symbolic destinations
        // from wildcard expansion, leaving their target to its own update.
        if symbolic {
            explicit_symref |= !row.action.wildcard;
            return false;
        }
        row.old = Some(id);
        true
    });
    if explicit_symref {
        return Err(Error::unsupported("symbolic fetch destination"));
    }
    Ok(rows)
}

// Keep conflicts separate from mapping errors, which can clear FETCH_HEAD.
pub(crate) fn check_tracking<H: HashKind>(rows: &[Mapped<'_, H>]) -> Result<()> {
    rows.iter().try_for_each(Mapped::check_tracking)
}

impl<H: HashKind> Mapped<'_, H> {
    // A want-ref reply can turn a harmless no-op into an overwrite.
    pub(super) fn check_tracking(&self) -> Result<()> {
        if self.action.peer_changed
            && self.old != Some(self.new)
            && let Some(name) = self.dest
        {
            return Err(Error::invalid(format!(
                "tracking reference '{}' changed during fetch",
                String::from_utf8_lossy(name.as_bytes())
            )));
        }
        Ok(())
    }
}

impl<H: HashKind, State> Update<'_, H, State> {
    pub(crate) fn virtual_tree(&self, empty: Id<H>) -> bool {
        self.dest.is_none() && self.new == empty && Id::<H>::from_hex(self.source) == Some(empty)
    }
}

impl<H: HashKind> Mapped<'_, H> {
    fn decide(&self, history: &mut History<'_, H>, store: &ObjectStore<H>, skip_forced_check: bool) -> Result<Action> {
        let kind = store.header(&self.new)?.0;
        if self.source.starts_with(b"refs/heads/") && kind != ObjectKind::Commit {
            return Err(Error::corrupt("remote branch does not point to a commit"));
        }
        if kind != ObjectKind::Commit
            && let Some(dest) = self.dest.filter(|n| n.as_bytes().starts_with(b"refs/heads/"))
        {
            eprintln!(
                "error: trying to write non-commit object {} to branch '{}'",
                self.new,
                String::from_utf8_lossy(dest.as_bytes())
            );
            return Ok(Action::Reject);
        }
        let (Some(old), Some(dest)) = (self.old, self.dest) else { return Ok(Action::New) };
        if old == self.new {
            return Ok(Action::Same);
        }
        if dest.as_bytes().starts_with(b"refs/tags/") {
            return Ok(if self.action.force { Action::Tag } else { Action::Reject });
        }
        if kind != ObjectKind::Commit || store.header(&old)?.0 != ObjectKind::Commit {
            return Ok(Action::New);
        }
        // Skipping display work must not authorize an unforced branch rewrite.
        if self.action.force && skip_forced_check || history.is_ancestor(old, self.new)? {
            return Ok(Action::Advance);
        }
        Ok(if self.action.force { Action::Replace } else { Action::Reject })
    }
}

// Tracking classification and pull preflight must see the same proposed cut.
pub(crate) fn history<'a, H: HashKind>(
    ctx: &Context<'_>,
    store: &'a ObjectStore<H>,
    staged: Option<&super::shallow::Boundary<H>>,
) -> Result<History<'a, H>> {
    let Some(boundary) = staged else { return ranges::history(ctx, store) };
    let mut overrides = ranges::replacements(ctx)?;
    ranges::read_grafts(ctx, &mut overrides)?;
    for &id in boundary.current() {
        overrides.shallow(id);
    }
    Ok(History::new(store, overrides))
}

pub(crate) fn decide<'a, H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    rows: Vec<Mapped<'a, H>>,
    empty_tree: Id<H>,
    skip_forced_check: bool,
    staged: Option<&super::shallow::Boundary<H>>,
) -> Result<Vec<Decided<'a, H>>> {
    let mut history = history(ctx, store, staged)?;
    let mut scratch = Vec::new();
    rows.into_iter()
        .map(|mut row| {
            let action = if row.virtual_tree(empty_tree) {
                row.entry = Entry::Other;
                Action::New
            } else {
                row.decide(&mut history, store, skip_forced_check)?
            };
            if row.entry == Entry::Merge
                && !row.source.starts_with(b"refs/heads/")
                && fori_history::peel(store, row.new, fori_history::Peel::Tags, &mut scratch)?.1 != ObjectKind::Commit
            {
                row.entry = Entry::Other;
            }
            let Update { source, dest, old, new, entry, .. } = row;
            Ok(Decided { source, dest, old, new, entry, action })
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Publication {
    Atomic { update_head: bool },
    Each { update_head: bool },
    DryRun,
}

fn checked_out(name: &[u8], path: &std::path::Path) -> Error {
    Error::invalid(format!(
        "refusing to fetch into branch '{}' checked out at '{}'",
        String::from_utf8_lossy(name),
        path.display()
    ))
}

fn check_branches<'a, H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    names: impl Iterator<Item = &'a [u8]>,
) -> Result<()> {
    if let Some((name, root)) = occupied_branch(ctx, refs, names)? {
        return Err(checked_out(name, &root));
    }
    Ok(())
}

fn occupied_branch<'a, H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    names: impl Iterator<Item = &'a [u8]>,
) -> Result<Option<(&'a [u8], std::path::PathBuf)>> {
    let branches: Vec<_> = names.filter(|name| name.starts_with(b"refs/heads/")).collect();
    let owners = crate::branch::change::in_use_batch(ctx, refs, &branches)?;
    Ok(branches.into_iter().zip(owners).find_map(|(name, owner)| owner.map(|(root, _)| (name, root))))
}

pub(crate) fn check_prune<'a, H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    names: impl Iterator<Item = &'a [u8]>,
) -> Result<()> {
    if let Some((name, root)) = occupied_branch(ctx, refs, names)? {
        return Err(Error::invalid(format!(
            "refusing to prune branch '{}' used by worktree at '{}'",
            String::from_utf8_lossy(name),
            root.display()
        )));
    }
    Ok(())
}

// Push and prune report a null old ID to reference-transaction. Keep the
// observation separate from that hook input and check it under the same locks.
pub(crate) fn publish_tracking<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    tracking: &[Edit<'_, H>],
    updates: &[Edit<'_, H>],
) -> Result<()> {
    let result = publish_tracking_with(ctx, refs, tracking, updates, || Ok(()));
    // Git's update_one_tracking_ref reports the error but keeps the push receipt.
    if tracking.len() == 1
        && updates.is_empty()
        && let Err(error) = &result
        && error.is_required_compaction_failure()
        && matches!(error.reason(), fori_core::Reason::Io { .. })
    {
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), "error: {error}");
        return Ok(());
    }
    result
}

pub(crate) fn prunes_branch<H: HashKind>(deletions: &[Edit<'_, H>]) -> bool {
    deletions.iter().any(|edit| edit.name.as_bytes().starts_with(b"refs/heads/"))
}

// Only touch a deferred receipt after the prepared hook and locked checks,
// never by restoring an old snapshot over a concurrent writer's FETCH_HEAD.
pub(crate) fn publish_tracking_with<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    tracking: &[Edit<'_, H>],
    updates: &[Edit<'_, H>],
    receipt: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if tracking.is_empty() {
        return effects::refs::publish(ctx, refs, updates, false);
    }
    let mut edits: Vec<_> = tracking.iter().map(|edit| Edit { expected: Expected::Any, ..*edit }).collect();
    edits.extend_from_slice(updates);
    effects::refs::publish_with(ctx, refs, &edits, false, || {
        check_prune(
            ctx,
            refs,
            tracking.iter().filter(|e| matches!(e.change, Change::Delete)).map(|e| e.name.as_bytes()),
        )?;
        for edit in tracking {
            let current = match refs.read(edit.name)? {
                Some(fori_refs::Target::Direct(id, _)) => Expected::Id(id),
                None => Expected::Missing,
                Some(fori_refs::Target::Symbolic(_)) => return Err(Error::invalid("symbolic tracking reference")),
            };
            if current != edit.expected {
                return Err(Error::invalid(format!(
                    "tracking reference '{}' changed during transfer",
                    String::from_utf8_lossy(edit.name.as_bytes())
                )));
            }
        }
        receipt()
    })
}

// A peer can check out a destination or redirect it to the same commit
// during transfer. Neither change is detected by comparing IDs alone.
fn check_updates<H: HashKind>(ctx: &Context<'_>, edits: &[Edit<'_, H>], update_head: bool) -> Result<()> {
    let existing = edits.iter().filter_map(|edit| match edit.expected {
        Expected::Direct(id) | Expected::ObservedDirect(id) => Some((edit.name, id)),
        _ => None,
    });
    let names: Vec<_> = existing.clone().map(|(name, _)| name).collect();
    let branches = !update_head && edits.iter().any(|e| e.name.as_bytes().starts_with(b"refs/heads/"));
    if names.is_empty() && !branches {
        return Ok(());
    }
    let refs = effects::refs::store::<H>(ctx)?;
    if branches {
        check_branches(ctx, &*refs, edits.iter().map(|e| e.name.as_bytes()))?;
        if names.is_empty() {
            return Ok(());
        }
    }
    let mut page = RefPage::default();
    let next = refs.read_batch(Query::Candidates(&names), &mut page)?;
    let current: HashMap<_, _> = complete_destinations(&page, next)?
        .rows()
        .filter(|row| row.symbolic.is_none())
        .map(|row| (row.name, row.id))
        .collect();
    for (name, id) in existing {
        if current.get(name.as_bytes()) != Some(&id) {
            return Err(Error::invalid("tracking reference changed during fetch"));
        }
    }
    Ok(())
}

pub(crate) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    prefix: &[u8],
    rows: &[Decided<'_, H>],
    deletions: &[Edit<'_, H>],
    mode: Publication,
    prune_receipt: impl FnOnce() -> Result<()>,
) -> Result<Vec<fori_refs::Rejection>> {
    let message = |detail: &[u8]| [prefix, b": ", detail].concat();
    let head = message(b"storing head");
    let tag = message(b"storing tag");
    let other = message(b"storing ref");
    let advance = message(b"fast-forward");
    let forced = message(b"forced-update");
    let replace_tag = message(b"updating tag");
    let mut edits = Vec::new();
    if mode != Publication::DryRun {
        for row in rows {
            let Some(name) = row.dest else { continue };
            let message = match row.action {
                Action::New if row.source.starts_with(b"refs/heads/") => &head,
                Action::New if row.source.starts_with(b"refs/tags/") => &tag,
                Action::New => &other,
                Action::Advance => &advance,
                Action::Replace => &forced,
                Action::Tag => &replace_tag,
                Action::Same | Action::Reject => continue,
            };
            edits.push(Edit {
                name,
                change: Change::Set(row.new),
                // NoDeref controls the write, not the old-ID comparison. A preparing
                // hook can redirect the slot to another ref at the same commit.
                expected: match row.old {
                    None => Expected::Missing,
                    // Git's update_local_ref reports a null old ID for forced tag updates.
                    Some(id) if row.action == Action::Tag => Expected::ObservedDirect(id),
                    Some(id) => Expected::Direct(id),
                },
                follow: Follow::NoDeref,
                message,
            });
        }
    }
    // Git invokes reference-transaction even for an empty fetch or a dry run.
    match mode {
        Publication::Atomic { update_head } => {
            if deletions.is_empty() {
                effects::refs::publish_with(ctx, refs, &edits, false, || check_updates(ctx, &edits, update_head))?;
            } else {
                publish_tracking_with(ctx, refs, deletions, &edits, || {
                    check_updates(ctx, &edits, update_head)?;
                    prune_receipt()
                })?;
            }
            Ok(Vec::new())
        }
        Publication::DryRun => effects::refs::publish(ctx, refs, &[], false).map(|()| Vec::new()),
        Publication::Each { update_head } => {
            // shortcut: branch occupancy remains pre-lock until partial publication supports a post-prepare check.
            check_updates(ctx, &edits, update_head)?;
            effects::refs::publish_partial(ctx, refs, &edits)
        }
    }
}

enum FollowHead<'a> {
    Never,
    Create,
    Always,
    Warn(Option<&'a [u8]>),
}

impl<'a> FollowHead<'a> {
    fn parse(value: &'a [u8], global: bool) -> Option<Self> {
        match value {
            b"never" => Some(Self::Never),
            b"create" => Some(Self::Create),
            b"always" => Some(Self::Always),
            b"warn" => Some(Self::Warn(None)),
            _ if !global && let Some(branch) = value.strip_prefix(b"warn-if-not-") => Some(Self::Warn(Some(branch))),
            _ => {
                let prefix = if global { "fetch." } else { "" };
                eprintln!(
                    "warning: unrecognized {prefix}followRemoteHEAD value '{}' ignored",
                    String::from_utf8_lossy(value)
                );
                None
            }
        }
    }
}

pub(crate) enum RemoteHead<H: HashKind> {
    Create,
    Warn { skip: Option<Vec<u8>>, advice: bool },
    Replace { previous: Option<fori_refs::Target<H>>, mirror: bool },
}

impl<H: HashKind> RemoteHead<H> {
    pub(crate) fn plan(ctx: &Context<'_>, remote: &[u8], quiet: bool, dry_run: bool) -> Result<Option<Self>> {
        let config = &ctx.repo.config;
        let key = [b"remote.".as_slice(), remote, b".followremotehead"].concat();
        let mut policy = None;
        for (_, k, raw) in config.entries().filter(|(_, k, _)| *k == key) {
            let value =
                raw.ok_or_else(|| Error::invalid(format!("missing value for '{}'", String::from_utf8_lossy(k))))?;
            if let Some(valid) = FollowHead::parse(value, false) {
                policy = Some(valid);
            }
        }
        if policy.is_none()
            && let Some(raw) = config.raw("fetch.followremotehead")
        {
            policy = FollowHead::parse(
                raw.ok_or_else(|| Error::invalid("missing value for 'fetch.followRemoteHEAD'"))?,
                true,
            );
        }
        let policy = policy.unwrap_or(FollowHead::Create);
        if matches!(policy, FollowHead::Never) {
            return Ok(None);
        }
        let mirror = ctx.repo.layout.worktree.is_none()
            && std::str::from_utf8(remote)
                .is_ok_and(|n| config.boolean(&format!("remote.{n}.mirror"), false).unwrap_or(false));
        if !dry_run && (mirror || matches!(policy, FollowHead::Always)) {
            let name = if mirror { b"HEAD".to_vec() } else { [b"refs/remotes/", remote, b"/HEAD"].concat() };
            let previous = effects::refs::store::<H>(ctx)?.read(RefName::new(&name)?)?;
            return Ok(Some(Self::Replace { previous, mirror }));
        }
        if !quiet && let FollowHead::Warn(skip) = policy {
            let advice = super::send::advice(ctx, "advice.fetchremoteheadwarn")?;
            return Ok(Some(Self::Warn { skip: skip.map(<[u8]>::to_vec), advice }));
        }
        Ok((!dry_run).then_some(Self::Create))
    }

    // A detached tracking HEAD can itself be pruned. Only our checked
    // deletion changes the precondition for the subsequent symref update.
    pub(crate) fn plan_prune(&mut self, remote: &[u8], stale: &[(Vec<u8>, Id<H>)]) -> Result<()> {
        if let Self::Replace { previous, mirror: false } = self
            && !stale.is_empty()
        {
            let name = [b"refs/remotes/", remote, b"/HEAD"].concat();
            if let Some((_, old)) = stale.iter().find(|(candidate, _)| *candidate == name) {
                if !matches!(previous, Some(fori_refs::Target::Direct(id, _)) if id == old) {
                    return Err(Error::invalid("remote HEAD changed during fetch"));
                }
                *previous = None;
            }
        }
        Ok(())
    }

    pub(crate) fn apply(
        &self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        remote: &[u8],
        head: &[u8],
        dry_run: bool,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let Some(branch) = head.strip_prefix(b"refs/heads/") else { return Ok(()) };
        let mirror = matches!(self, Self::Replace { mirror: true, .. });
        let prefix = if mirror { b"refs/heads/".to_vec() } else { [b"refs/remotes/", remote, b"/"].concat() };
        let target = [prefix.as_slice(), branch].concat();
        let name = [prefix.as_slice(), b"HEAD"].concat();
        let name = if mirror { RefName::new(b"HEAD")? } else { RefName::qualified(&name)? };
        let target = RefName::qualified(&target)?;
        if refs.resolve(target)?.id.is_none() {
            return Ok(());
        }
        let previous = if let Self::Warn { skip, .. } = self
            && skip.as_deref() != Some(branch)
        {
            refs.read(name)?
        } else {
            None
        };
        let edit = Edit {
            name,
            expected: if matches!(self, Self::Replace { .. }) { Expected::Any } else { Expected::Missing },
            change: Change::Symbolic(target),
            follow: Follow::NoDeref,
            message: b"fetch",
        };
        if let Self::Replace { previous, .. } = self {
            // Expected::Id follows symrefs even with NoDeref. Compare the raw
            // target under lock so a peer's same-ID retarget is preserved.
            let result = effects::refs::publish_with(ctx, refs, &[edit], false, || {
                let current = effects::refs::store::<H>(ctx)?.read(name)?;
                let unchanged = match (&current, previous) {
                    (Some(fori_refs::Target::Direct(a, _)), Some(fori_refs::Target::Direct(b, _))) => a == b,
                    _ => current == *previous,
                };
                if !unchanged {
                    return Err(Error::invalid("remote HEAD changed during fetch"));
                }
                Ok(())
            });
            if let Err(error) = &result
                && let fori_core::Reason::Locked(path) = error.reason()
            {
                if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
                    eprintln!("error: cannot lock references");
                } else {
                    eprintln!(
                        "error: cannot lock ref '{}': {}",
                        String::from_utf8_lossy(name.as_bytes()),
                        crate::reset::lock_message(path)
                    );
                }
                return Ok(());
            }
            return result;
        }
        // Even a create-only attempt that finds an existing HEAD runs preparing.
        if !dry_run {
            let committer = ctx.repo.config.reflog_ident()?;
            if let Err(error) = effects::refs::try_publish_as(ctx, refs, &[edit], &committer)?
                && matches!(error.reason(), fori_core::Reason::Io { .. })
            {
                return Err(error);
            }
        }
        if let Some(old) = previous {
            let (description, old_name): (&[u8], Vec<u8>) = match old {
                fori_refs::Target::Symbolic(old) if old != target.as_bytes() => {
                    let Some(short) = old.strip_prefix(prefix.as_slice()) else { return Ok(()) };
                    (b"", short.to_vec())
                }
                fori_refs::Target::Direct(id, _) => (b"a detached HEAD pointing to ", id.hex().as_bytes().to_vec()),
                _ => return Ok(()),
            };
            // Git builtin/fetch.c:warn_set_head.
            for part in [
                b"'HEAD' at '".as_slice(),
                remote,
                b"' is '",
                branch,
                b"', but we have ",
                description,
                b"'",
                &old_name,
                b"' locally.\n",
            ] {
                out.extend_from_slice(part);
            }
            if matches!(self, Self::Warn { advice: true, .. }) {
                let remote = String::from_utf8_lossy(remote);
                let branch = String::from_utf8_lossy(branch);
                eprintln!(
                    "hint: Run 'git remote set-head {remote} {branch}' to follow the change, or modify\n\
                    hint: either of the 'remote.{remote}.followRemoteHEAD' or 'fetch.followRemoteHEAD'\n\
                    hint: configuration variables to handle the situation differently.\n\
                    hint:\nhint: Using this specific setting\nhint:\n\
                    hint:     git config set remote.{remote}.followRemoteHEAD warn-if-not-{branch}\n\
                    hint:\nhint: will suppress the warning until the remote changes HEAD to something else."
                );
                if ctx.repo.config.raw("advice.fetchremoteheadwarn").is_none() {
                    eprintln!(
                        "hint: Disable this message with \"git config set --global advice.fetchRemoteHEADWarn false\""
                    );
                }
            }
        }
        Ok(())
    }
}
