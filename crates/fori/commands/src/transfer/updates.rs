use super::map::{Entry, Plan};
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
    let mut observed = HashMap::new();
    // The usual mapping needs only refs/remotes/<remote>/, not every remote.
    let mut prefixes =
        specs.iter().chain(configured).filter_map(|s| s.destination).filter_map(|dst| dst.split(|&c| c == b'*').next());
    let Some(mut prefix) = prefixes.next() else { return Ok(observed) };
    for next in prefixes {
        let common = prefix.iter().zip(next).take_while(|(a, b)| a == b).count();
        prefix = prefix.split_at(common).0;
    }
    // Spec::expand qualifies short destinations before publication.
    if !prefix.starts_with(b"refs/") {
        prefix = b"refs/";
    }
    ranges::ref_pages(refs, prefix, |page| {
        observed.extend(page.rows().map(|r| (r.name.to_vec(), r.id)));
        Ok(())
    })?;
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
                let checked_out = |path: &std::path::Path| {
                    Error::invalid(format!(
                        "refusing to fetch into branch '{}' checked out at '{}'",
                        String::from_utf8_lossy(bytes),
                        path.display()
                    ))
                };
                if !update_head && let Some(root) = &layout.worktree {
                    if head.is_none() {
                        head = Some(refs.resolve(RefName::new(b"HEAD")?)?.name);
                    }
                    if head.as_deref() == Some(bytes) {
                        return Err(checked_out(root));
                    }
                }
                if !update_head
                    && layout
                        .common_dir
                        .join("worktrees")
                        .try_exists()
                        .map_err(|e| Error::io("stat", "worktrees", e))?
                    && let Some((root, _)) = crate::branch::change::in_use(ctx, refs, bytes)?
                {
                    return Err(checked_out(&root));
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
            action: Mapping { force: force || row.force, wildcard: row.wildcard },
        });
    }
    if !update_head {
        check_head_aliases(ctx, refs, targets.iter().map(|name| name.as_bytes()))?;
    }
    let mut page = RefPage::default();
    let next = refs.read_batch(Query::Candidates(&targets), &mut page)?;
    let old: HashMap<_, _> =
        complete_destinations(&page, next)?.rows().map(|r| (r.name, (r.id, r.symbolic.is_some()))).collect();
    let mut explicit_symref = false;
    rows.retain_mut(|row| {
        let Some(&(id, symbolic)) = row.dest.and_then(|name| old.get(name.as_bytes())) else { return true };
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
    for row in &rows {
        if let Some(name) = row.dest.map(RefName::as_bytes)
            // Tags can be selected implicitly, outside the requested mappings.
            && !name.starts_with(b"refs/tags/")
            && row.old != Some(row.new)
            && expected(observed, name) != row.old.map_or(Expected::Missing, Expected::Id)
        {
            return Err(Error::invalid(format!(
                "tracking reference '{}' changed during fetch",
                String::from_utf8_lossy(name)
            )));
        }
    }
    Ok(rows)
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

pub(crate) fn decide<'a, H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    rows: Vec<Mapped<'a, H>>,
    empty_tree: Id<H>,
    skip_forced_check: bool,
) -> Result<Vec<Decided<'a, H>>> {
    let mut history = ranges::history(ctx, store)?;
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
    Atomic,
    Each,
    DryRun,
}

// A loose ref may be reachable through a differently spelled worktree HEAD.
// shortcut: fold into branch::change::in_use_batch when it handles physical aliases.
fn check_head_aliases<'a, H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    names: impl Iterator<Item = &'a [u8]>,
) -> Result<()> {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    let layout = &ctx.repo.layout;
    let mut branches = names.filter(|name| name.starts_with(b"refs/heads/")).peekable();
    if layout.ref_storage != fori_repo::RefStorage::Files || branches.peek().is_none() {
        return Ok(());
    }
    let identity = |name: &[u8]| {
        let path = layout.common_dir.join(std::ffi::OsStr::from_bytes(name));
        match path.symlink_metadata() {
            Ok(meta) => Ok(meta.is_file().then(|| (meta.dev(), meta.ino()))),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Ok(None),
            Err(e) => Err(Error::io("inspect branch", path, e)),
        }
    };
    let mut heads = HashMap::new();
    for wt in crate::worktree::registrations(ctx)?.into_iter().filter(|wt| !wt.bare) {
        let head = refs.resolve(RefName::new(&wt.head)?)?.name;
        if head.starts_with(b"refs/heads/")
            && let Some(id) = identity(&head)?
        {
            heads.insert(id, wt.root);
        }
    }
    if !heads.is_empty() {
        for name in branches {
            if let Some(id) = identity(name)?
                && let Some(root) = heads.get(&id)
            {
                return Err(Error::invalid(format!(
                    "refusing to change branch '{}' checked out at '{}'",
                    String::from_utf8_lossy(name),
                    root.display()
                )));
            }
        }
    }
    Ok(())
}

pub(crate) fn check_prune<'a, H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    names: impl Iterator<Item = &'a [u8]> + Clone,
) -> Result<()> {
    for name in names.clone() {
        if name.starts_with(b"refs/heads/")
            && let Some((root, _)) = crate::branch::change::in_use(ctx, refs, name)?
        {
            return Err(Error::invalid(format!(
                "refusing to prune branch '{}' used by worktree at '{}'",
                String::from_utf8_lossy(name),
                root.display()
            )));
        }
    }
    check_head_aliases(ctx, refs, names)
}

// Push and prune report a null old ID to reference-transaction. Keep the
// observation separate from that hook input and check it under the same locks.
pub(crate) fn publish_tracking<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    tracking: &[Edit<'_, H>],
    updates: &[Edit<'_, H>],
) -> Result<()> {
    publish_tracking_with(ctx, refs, tracking, updates, || Ok(()))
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
                expected: row.old.map_or(Expected::Missing, Expected::Id),
                follow: Follow::NoDeref,
                message,
            });
        }
    }
    // Git invokes reference-transaction even for an empty fetch or a dry run.
    match mode {
        Publication::Atomic => publish_tracking_with(ctx, refs, deletions, &edits, prune_receipt).map(|()| Vec::new()),
        Publication::DryRun => effects::refs::publish(ctx, refs, &[], false).map(|()| Vec::new()),
        Publication::Each => effects::refs::publish_partial(ctx, refs, &edits),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FollowHead<'a> {
    Never,
    Create,
    Always,
    Warn(Option<&'a [u8]>),
}

impl<'a> FollowHead<'a> {
    pub(crate) fn parse(value: &'a [u8]) -> Result<Self> {
        match value {
            b"never" => Ok(Self::Never),
            b"create" => Ok(Self::Create),
            b"always" => Ok(Self::Always),
            b"warn" => Ok(Self::Warn(None)),
            _ => value
                .strip_prefix(b"warn-if-not-")
                .map(|name| Self::Warn(Some(name)))
                .ok_or_else(|| Error::invalid("invalid followRemoteHEAD setting")),
        }
    }
}

pub(crate) fn remote_head<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    remote: &[u8],
    head: &[u8],
    policy: FollowHead<'_>,
    out: &mut Vec<u8>,
) -> Result<()> {
    let Some(branch) = head.strip_prefix(b"refs/heads/") else { return Ok(()) };
    // Only a bare push mirror tracks the upstream default directly in
    // HEAD. --mirror=fetch alone sets a refspec but not remote.*.mirror.
    let mirror = ctx.repo.layout.worktree.is_none()
        && std::str::from_utf8(remote)
            .is_ok_and(|name| ctx.repo.config.boolean(&format!("remote.{name}.mirror"), false).unwrap_or(false));
    let prefix = if mirror { b"refs/heads/".to_vec() } else { [b"refs/remotes/", remote, b"/"].concat() };
    let target = [prefix.as_slice(), branch].concat();
    let name = [prefix.as_slice(), b"HEAD"].concat();
    let name = if mirror { RefName::new(b"HEAD")? } else { RefName::qualified(&name)? };
    let target = RefName::qualified(&target)?;
    if refs.read(target)?.is_some() {
        let previous = if let FollowHead::Warn(skip) = policy
            && skip != Some(branch)
        {
            refs.read(name)?
        } else {
            None
        };
        let edit = Edit {
            name,
            expected: if mirror || policy == FollowHead::Always { Expected::Any } else { Expected::Missing },
            change: Change::Symbolic(target),
            follow: Follow::NoDeref,
            message: b"fetch",
        };
        // Even a create-only attempt that finds an existing HEAD runs preparing.
        let committer = ctx.repo.config.reflog_ident()?;
        if let Err(error) = effects::refs::try_publish_as(ctx, refs, &[edit], &committer)?
            && matches!(error.reason(), fori_core::Reason::Io { .. })
        {
            return Err(error);
        }
        if let Some(old) = previous {
            let (description, old_name): (&[u8], Vec<u8>) = match old {
                fori_refs::Target::Symbolic(old) if old != target.as_bytes() => {
                    (b"", old.strip_prefix(prefix.as_slice()).unwrap_or(&old).to_vec())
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
        }
    }
    Ok(())
}
