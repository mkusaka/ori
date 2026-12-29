//! Decide which advertised tips may move before starting receive-pack's write phase.
mod objects;
use super::refspec::{Mode, Spec};
use crate::{Context, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::History;
use fori_odb::ObjectStore;
use fori_refs::{RefName, RefStore};
pub(crate) use objects::{Objects, objects};
use std::{collections::HashMap, ops::Range};

pub(crate) struct Candidate<H: HashKind> {
    pub source: Range<usize>,
    pub dest: Range<usize>,
    pub id: Id<H>,
    pub force: bool,
}

#[derive(Default)]
pub(crate) struct Plan<H: HashKind> {
    names: Vec<u8>,
    pub rows: Vec<Candidate<H>>,
    pub errors: Vec<String>,
}

impl<H: HashKind> Plan<H> {
    pub(crate) fn name(&self, range: &Range<usize>) -> Result<&[u8]> {
        self.names.get(range.clone()).ok_or_else(|| Error::invalid("invalid push name"))
    }

    fn add(&mut self, src: &[u8], dst: &[u8], id: Id<H>, force: bool) -> Result<()> {
        RefName::qualified(dst)?;
        let start = self.names.len();
        self.names.extend_from_slice(src);
        let split = self.names.len();
        self.names.extend_from_slice(dst);
        self.rows.push(Candidate { source: start..split, dest: split..self.names.len(), id, force });
        Ok(())
    }

    // builtin/push.c:refspec_append_mapped. Explicit source-only names
    // select a single mapping, never all branches matching that wildcard.
    pub(crate) fn remap(&mut self, index: usize, configured: &[&[u8]], ctx: &Context<'_>) -> Result<()> {
        let Some(row) = self.rows.get(index) else { return Ok(()) };
        let name = self.name(&row.source)?;
        if !name.starts_with(b"refs/") {
            return Ok(());
        }
        let mut destination = Vec::new();
        let mut force = false;
        for raw in configured {
            if !raw.contains(&b':') || matches!(*raw, b":" | b"+:") {
                continue;
            }
            let spec = Spec::fetch(raw)?;
            if spec.matches(name) && spec.destination.is_some() {
                spec.expand(name, &mut destination)?;
                force = spec.mode == Mode::Force;
                break;
            }
        }
        if destination.is_empty()
            && matches!(ctx.repo.config.get("push.default"), Some(b"upstream" | b"tracking"))
            && let Some(branch) = name.strip_prefix(b"refs/heads/")
        {
            let key = [b"branch.", branch, b".merge"].concat();
            let mut targets = ctx.repo.config.entries().filter_map(|(_, k, v)| (k == key).then_some(v).flatten());
            if let Some(target) = targets.next()
                && targets.next().is_none()
            {
                destination.extend_from_slice(target);
            }
        }
        if destination.is_empty() {
            return Ok(());
        }
        RefName::qualified(&destination)?;
        let start = self.names.len();
        self.names.extend_from_slice(&destination);
        let row = self.rows.get_mut(index).ok_or_else(|| Error::invalid("missing push row"))?;
        row.dest = start..self.names.len();
        row.force |= force;
        Ok(())
    }

    pub(crate) fn mirror(&mut self, refs: &dyn RefStore<H>, remote: &HashMap<&[u8], Id<H>>) -> Result<()> {
        let mut stale: std::collections::BTreeSet<_> =
            remote.keys().copied().filter(|name| name.starts_with(b"refs/")).collect();
        crate::ranges::ref_pages(refs, b"refs/", |page| {
            for row in page.rows() {
                stale.remove(row.name);
                self.add(row.name, row.name, row.id, true)?;
            }
            Ok(())
        })?;
        // Resolved enumeration can omit broken symbolic refs. Their absence
        // from the page is not permission to delete the remote counterpart.
        for name in stale {
            if refs.read(RefName::qualified(name)?)?.is_some() {
                return Err(Error::invalid("local ref changed during mirror push"));
            }
            self.add(b"", name, Id::null(), true)?;
        }
        Ok(())
    }

    pub(crate) fn follow_tags(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        refs: &dyn RefStore<H>,
        remote: &HashMap<&[u8], Id<H>>,
    ) -> Result<()> {
        // Walk from the tips the destination would have, not every local head.
        let mut tips = remote.clone();
        for row in &self.rows {
            if !row.id.is_null() {
                tips.insert(self.name(&row.dest)?, row.id);
            }
        }
        let mut buf = Vec::new();
        let mut tags = Vec::new();
        crate::ranges::ref_pages(refs, b"refs/tags/", |page| {
            for row in page.rows() {
                if !tips.contains_key(row.name)
                    && store.header(&row.id)?.0 == ObjectKind::Tag
                    && let Some(commit) = crate::ranges::peel(store, row.id, &mut buf)?
                {
                    tags.push((row.name.to_vec(), row.id, commit));
                }
            }
            Ok(())
        })?;
        if tags.is_empty() {
            return Ok(());
        }
        let mut roots = Vec::new();
        for id in tips.into_values() {
            if store.stored(&id)?
                && let Some(commit) = crate::ranges::peel(store, id, &mut buf)?
            {
                roots.push(commit);
            }
        }
        let mut history = crate::ranges::history(ctx, store)?;
        let seen = history.ancestors(&roots, None)?;
        for (name, id, commit) in tags {
            if seen.contains(&history.position(commit)?) {
                self.add(&name, &name, id, false)?;
            }
        }
        Ok(())
    }

    pub(crate) fn source(
        &mut self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        src: &[u8],
    ) -> Result<Option<revision::Revision<H>>> {
        if !src.starts_with(b"refs/") && RefName::qualified(&[b"refs/heads/", src].concat()).is_ok() {
            let mut found = false;
            for prefix in [b"refs/heads/".as_slice(), b"refs/tags/", b"refs/"] {
                if refs.read(RefName::qualified(&[prefix, src].concat())?)?.is_some() {
                    if found {
                        self.errors.push(format!("src refspec {} matches more than one", String::from_utf8_lossy(src)));
                        return Ok(None);
                    }
                    found = true;
                }
            }
        }
        match revision::resolve::<H>(ctx, src) {
            Ok(revision) => Ok(Some(revision)),
            Err(err) if matches!(err.reason(), fori_core::Reason::Invalid(_)) => {
                self.errors.push(format!("src refspec {} does not match any", String::from_utf8_lossy(src)));
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    pub(crate) fn expand(
        &mut self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        remote: &HashMap<&[u8], Id<H>>,
        raw: &[u8],
        delete: bool,
        prune: bool,
    ) -> Result<()> {
        let force = raw.starts_with(b"+");
        let value = raw.strip_prefix(b"+").unwrap_or(raw);
        if delete && (force || value.contains(&b':')) {
            return Err(Error::invalid("invalid deletion refspec"));
        }
        if value.contains(&b'*') || value == b":" {
            if delete {
                return Err(Error::invalid("wildcard deletion"));
            }
            let spec = Spec::fetch(if value == b":" { b"refs/heads/*:refs/heads/*" } else { value })?;
            if spec.mode == Mode::Exclude {
                return Err(Error::unsupported("negative push refspec"));
            }
            if prune {
                let Some(source) = spec.destination else { return Err(Error::invalid("missing prune destination")) };
                if !source.starts_with(b"refs/") || !spec.source.starts_with(b"refs/") {
                    return Err(Error::unsupported("unqualified prune pattern"));
                }
                let reverse = Spec { source, destination: Some(spec.source), mode: Mode::Normal };
                let mut destinations: Vec<_> = remote.keys().copied().filter(|name| reverse.matches(name)).collect();
                destinations.sort_unstable();
                let mut local = Vec::new();
                for name in destinations {
                    reverse.expand(name, &mut local)?;
                    if refs.read(RefName::qualified(&local)?)?.is_none() {
                        self.add(b"", name, Id::null(), false)?;
                    }
                }
            }
            let mut dst = Vec::new();
            return crate::ranges::ref_pages(refs, b"refs/", |page| {
                for row in page.rows().filter(|r| spec.matches(r.name)) {
                    spec.expand(row.name, &mut dst)?;
                    if value != b":" || remote.contains_key(dst.as_slice()) {
                        self.add(row.name, &dst, row.id, force)?;
                    }
                }
                Ok(())
            });
        }
        let mut parts = value.splitn(2, |&c| c == b':');
        let (src, dst) =
            if delete { (&b""[..], Some(value)) } else { (parts.next().unwrap_or_default(), parts.next()) };
        let (id, full) = if src.is_empty() {
            (Id::null(), None)
        } else {
            let Some(resolved) = self.source(ctx, refs, src)? else { return Ok(()) };
            (resolved.id, resolved.name)
        };
        let base = full.as_deref().unwrap_or(src);
        let source = if src == b"HEAD" { src } else { base };
        let dst = dst.unwrap_or(base);
        if dst.starts_with(b"refs/") {
            return self.add(source, dst, id, force);
        }
        let branch = [b"refs/heads/", dst].concat();
        let tag = [b"refs/tags/", dst].concat();
        // Git remote.c:add_refspec_match: heads, tags and names spelled
        // from the top level win over abbreviated remote-tracking names.
        let top = [b"refs/", dst].concat();
        let mut matches = [&branch, &tag, &top].into_iter().filter(|name| remote.contains_key(name.as_slice()));
        let first = matches.next();
        if matches.next().is_some() {
            self.errors.push(format!("dst refspec {} matches more than one", String::from_utf8_lossy(dst)));
            return Ok(());
        }
        if let Some(target) = first {
            return self.add(source, target, id, force);
        }
        let tracking = [b"refs/remotes/", dst].concat();
        let target = match () {
            _ if remote.contains_key(tracking.as_slice()) => &tracking,
            _ if src.is_empty() => {
                self.errors
                    .push(format!("unable to delete '{}': remote ref does not exist", String::from_utf8_lossy(dst)));
                return Ok(());
            }
            _ if base.starts_with(b"refs/tags/") => &tag,
            _ if base.starts_with(b"refs/heads/") => &branch,
            _ => {
                self.errors.push(unqualified(ctx, id, source, dst)?);
                return Ok(());
            }
        };
        self.add(source, target, id, force)
    }
}

// Git remote.c:show_push_unqualified_ref_name_error. Keep this in the
// ordinary rejection list so a bad destination cancels the entire send.
fn unqualified<H: HashKind>(ctx: &Context<'_>, id: Id<H>, src: &[u8], dst: &[u8]) -> Result<String> {
    let src = String::from_utf8_lossy(src);
    let dst = String::from_utf8_lossy(dst);
    let mut text = format!(
        "The destination you provided is not a full refname (i.e.,\n\
         starting with \"refs/\"). We tried to guess what you meant by:\n\n\
         - Looking for a ref that matches '{dst}' on the remote side.\n\
         - Checking if the <src> being pushed ('{src}')\n  is a ref in \"refs/{{heads,tags}}/\". If so we add a corresponding\n  refs/{{heads,tags}}/ prefix on the remote side.\n\n\
         Neither worked, so we gave up. You must fully qualify the ref."
    );
    if ctx.repo.config.boolean("advice.pushunqualifiedrefname", true)? {
        let (kind, action, prefix) = match ctx.objects::<H>()?.reader().header(&id)?.0 {
            ObjectKind::Commit => ("commit", "create a new branch", "heads"),
            ObjectKind::Tag => ("tag", "create a new tag", "tags"),
            ObjectKind::Tree => ("tree", "tag a new tree", "tags"),
            ObjectKind::Blob => ("blob", "tag a new blob", "tags"),
        };
        text.push_str(&format!(
            "\nhint: The <src> part of the refspec is a {kind} object.\n\
             hint: Did you mean to {action} by pushing to\n\
             hint: '{src}:refs/{prefix}/{dst}'?"
        ));
    }
    Ok(text)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Decision {
    Same,
    Create,
    Delete,
    Advance,
    Force,
    Reject(&'static [u8]),
}

impl Decision {
    pub(crate) fn send(self) -> bool {
        !matches!(self, Self::Same | Self::Reject(_))
    }
}

enum Lease<H: HashKind> {
    Tracking,
    Exact(Id<H>),
}

pub(crate) struct Leases<'a, H: HashKind> {
    all: bool,
    named: Vec<(&'a [u8], Lease<H>)>,
}

impl<'a, H: HashKind> Leases<'a, H> {
    pub(crate) fn parse(ctx: &Context<'_>, all: bool, args: &[&'a [u8]]) -> Result<Self> {
        let mut named = Vec::new();
        for raw in args {
            let mut fields = raw.splitn(2, |b| *b == b':');
            let name = fields.next().ok_or_else(|| Error::invalid("missing lease reference"))?;
            RefName::new(name)?;
            let expected = match fields.next() {
                None => Lease::Tracking,
                Some(b"") => Lease::Exact(Id::null()),
                Some(value) => Lease::Exact(match Id::from_hex(value) {
                    Some(id) => id,
                    None => revision::resolve(ctx, value)?.id,
                }),
            };
            named.push((name, expected));
        }
        Ok(Self { all, named })
    }

    pub(crate) fn expected(
        &self,
        refs: &dyn RefStore<H>,
        name: &[u8],
        tracking: Option<RefName<'_>>,
    ) -> Result<(Option<Id<H>>, bool)> {
        let selected = self.named.iter().find(|(key, _)| {
            *key == name
                || [b"refs/".as_slice(), b"refs/heads/", b"refs/tags/", b"refs/remotes/"]
                    .iter()
                    .any(|prefix| name.strip_prefix(*prefix) == Some(*key))
        });
        match selected {
            Some((_, Lease::Exact(id))) => Ok((Some(*id), false)),
            None if !self.all => Ok((None, false)),
            _ => {
                let current = tracking.map(|local| refs.resolve(local)).transpose()?.and_then(|r| r.id);
                Ok((Some(current.unwrap_or_else(Id::null)), current.is_some()))
            }
        }
    }
}

/// remote.c:is_reachable_in_reflog. Check a tracking lease against local
/// history through the first entry predating the remote-tracking update.
pub(crate) fn includes<H: HashKind>(
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    name: &[u8],
    tracking: RefName<'_>,
    old: Id<H>,
) -> Result<bool> {
    let local = RefName::qualified(name)?;
    if refs.resolve(local)?.id.is_none() {
        return Ok(true);
    }
    if !refs.reflog_exists(local)? {
        return Ok(false);
    }
    let since = if refs.reflog_exists(tracking)? {
        refs.reflog(tracking)?.entries().next_back().map_or(0, |e| e.timestamp)
    } else {
        0
    };
    for entry in refs.reflog(local)?.entries().rev() {
        if entry.new == old
            || (!entry.new.is_null()
                && matches!(store.header(&entry.new), Ok((ObjectKind::Commit, _)))
                && history.is_ancestor(old, entry.new)?)
        {
            return Ok(true);
        }
        if entry.timestamp < since {
            break;
        }
    }
    Ok(false)
}

pub(crate) fn decide<H: HashKind>(
    history: &mut History<'_, H>,
    store: &ObjectStore<H>,
    change: &fori_net::session::push::Update<'_, H>,
    old_present: bool,
    force: bool,
    expected: Option<Id<H>>,
) -> Result<Decision> {
    let (old, new) = (change.old, change.new);
    if old == new && !new.is_null() {
        return Ok(Decision::Same);
    }
    if expected.is_some_and(|id| id != old) {
        return Ok(if !force {
            Decision::Reject(b"stale info")
        } else if new.is_null() {
            Decision::Delete
        } else if old.is_null() {
            Decision::Create
        } else {
            Decision::Force
        });
    }
    if new.is_null() {
        return Ok(Decision::Delete);
    }
    if old.is_null() {
        return Ok(Decision::Create);
    }
    let reason: &'static [u8] = if change.name.starts_with(b"refs/tags/") {
        b"already exists"
    } else if !old_present {
        b"fetch first"
    } else if store.header(&old)?.0 != ObjectKind::Commit || store.header(&new)?.0 != ObjectKind::Commit {
        b"needs force"
    } else if history.is_ancestor(old, new)? {
        return Ok(Decision::Advance);
    } else {
        b"non-fast-forward"
    };
    Ok(if force || expected.is_some() { Decision::Force } else { Decision::Reject(reason) })
}
