use super::map::{Entry, Plan};
use crate::{Context, effects, ranges};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::History;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, Query, RefName, RefPage, RefStore};
use std::{collections::HashMap, env, ffi::OsString, os::unix::ffi::OsStrExt};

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

pub(crate) struct Update<'a, H: HashKind> {
    pub source: &'a [u8],
    pub dest: Option<RefName<'a>>,
    pub old: Option<Id<H>>,
    pub new: Id<H>,
    pub entry: Entry,
    pub action: Action,
    force: bool,
}

pub(crate) fn prepare<'a, H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    plan: &'a Plan<'_, H>,
    force: bool,
) -> Result<Vec<Update<'a, H>>> {
    let layout = &ctx.repo.layout;
    let mut targets = Vec::new();
    let mut rows = Vec::with_capacity(plan.rows.len());
    let mut head = None;
    for row in &plan.rows {
        let dest = row.destination(&plan.destinations).map(RefName::qualified).transpose()?;
        if let Some(name) = dest {
            let bytes = name.as_bytes();
            if bytes.starts_with(b"refs/heads/") {
                if layout.worktree.is_some() {
                    if head.is_none() {
                        head = Some(refs.resolve(RefName::new(b"HEAD")?)?.name);
                    }
                    if head.as_deref() == Some(bytes) {
                        return Err(Error::invalid("refusing to fetch into checked out branch"));
                    }
                }
                if layout.common_dir.join("worktrees").try_exists().map_err(|e| Error::io("stat", "worktrees", e))? {
                    return Err(Error::unsupported("fetch into local branch with linked worktrees"));
                }
            } else if !bytes.starts_with(b"refs/remotes/") && !bytes.starts_with(b"refs/tags/") {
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
            action: Action::New,
            force: force || row.force,
        });
    }
    let mut page = RefPage::default();
    refs.read_batch(Query::Candidates(&targets), &mut page)?;
    let mut old = HashMap::new();
    for row in page.rows() {
        if row.symbolic.is_some() {
            return Err(Error::unsupported("symbolic fetch destination"));
        }
        old.insert(row.name, row.id);
    }
    for row in &mut rows {
        row.old = row.dest.and_then(|name| old.get(name.as_bytes()).copied());
    }
    rows.retain(|row| row.entry != Entry::AutoTag || row.old.is_none());
    Ok(rows)
}

impl<H: HashKind> Update<'_, H> {
    fn decide(&self, history: &mut History<'_, H>, store: &ObjectStore<H>) -> Result<Action> {
        let kind = store.header(&self.new)?.0;
        if self.source.starts_with(b"refs/heads/") && kind != ObjectKind::Commit {
            return Err(Error::corrupt("remote branch does not point to a commit"));
        }
        let (Some(old), Some(dest)) = (self.old, self.dest) else { return Ok(Action::New) };
        if old == self.new {
            return Ok(Action::Same);
        }
        if dest.as_bytes().starts_with(b"refs/tags/") {
            return Ok(if self.force { Action::Tag } else { Action::Reject });
        }
        if kind != ObjectKind::Commit || store.header(&old)?.0 != ObjectKind::Commit {
            return Ok(Action::New);
        }
        if history.is_ancestor(old, self.new)? {
            return Ok(Action::Advance);
        }
        Ok(if self.force { Action::Replace } else { Action::Reject })
    }
}

pub(crate) fn decide<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    rows: &mut [Update<'_, H>],
) -> Result<bool> {
    let mut history = ranges::history(ctx, store)?;
    let mut rejected = false;
    for row in rows {
        row.action = row.decide(&mut history, store)?;
        rejected |= row.action == Action::Reject;
    }
    Ok(rejected)
}

pub(crate) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    args: &[OsString],
    rows: &[Update<'_, H>],
    deletions: &[Edit<'_, H>],
    dry_run: bool,
) -> Result<()> {
    let prefix = if let Some(action) = env::var_os("GIT_REFLOG_ACTION") {
        action.as_bytes().to_vec()
    } else {
        let mut action = b"fetch".to_vec();
        for arg in args {
            action.push(b' ');
            action.extend_from_slice(arg.as_bytes());
        }
        action
    };
    let message = |detail: &[u8]| [prefix.as_slice(), b": ", detail].concat();
    let head = message(b"storing head");
    let tag = message(b"storing tag");
    let other = message(b"storing ref");
    let advance = message(b"fast-forward");
    let forced = message(b"forced-update");
    let replace_tag = message(b"updating tag");
    let mut edits = Vec::new();
    if !dry_run {
        edits.extend_from_slice(deletions);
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
    effects::refs::publish(ctx, refs, &edits, false)
}

pub(crate) fn remote_head<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    remote: &[u8],
    head: &[u8],
) -> Result<()> {
    let Some(branch) = head.strip_prefix(b"refs/heads/") else { return Ok(()) };
    let prefix = [b"refs/remotes/", remote, b"/"].concat();
    let target = [prefix.as_slice(), branch].concat();
    let name = [prefix.as_slice(), b"HEAD"].concat();
    let (name, target) = (RefName::qualified(&name)?, RefName::qualified(&target)?);
    if refs.read(target)?.is_some() {
        let edit = Edit {
            name,
            expected: Expected::Missing,
            change: Change::Symbolic(target),
            follow: Follow::NoDeref,
            message: b"fetch",
        };
        // Even a create-only attempt that finds an existing HEAD runs preparing.
        let committer = ctx.repo.config.committer()?;
        let _ = effects::refs::try_publish_as(ctx, refs, &[edit], &committer)?;
    }
    Ok(())
}
