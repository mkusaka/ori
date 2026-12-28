//! Decide which advertised tips may move before starting receive-pack's write phase.
use super::refspec::{Mode, Spec};
use crate::{Context, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::History;
use fori_odb::ObjectStore;
use fori_refs::{RefName, RefStore};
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

    pub(crate) fn expand(
        &mut self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        remote: &HashMap<&[u8], Id<H>>,
        raw: &[u8],
        delete: bool,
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
            let resolved = revision::resolve::<H>(ctx, src)?;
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
        let target = match (remote.contains_key(branch.as_slice()), remote.contains_key(tag.as_slice())) {
            (true, true) => return Err(Error::invalid("ambiguous push destination")),
            (true, false) => branch,
            (false, true) => tag,
            _ if src.is_empty() => return Err(Error::invalid("remote ref does not exist")),
            _ if base.starts_with(b"refs/tags/") => tag,
            _ if base.starts_with(b"refs/heads/") => branch,
            _ => return Err(Error::invalid("push destination must be fully qualified")),
        };
        self.add(source, &target, id, force)
    }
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
    ) -> Result<Option<Id<H>>> {
        let selected = self.named.iter().find(|(key, _)| {
            *key == name
                || [b"refs/".as_slice(), b"refs/heads/", b"refs/tags/", b"refs/remotes/"]
                    .iter()
                    .any(|prefix| name.strip_prefix(*prefix) == Some(*key))
        });
        match selected {
            Some((_, Lease::Exact(id))) => Ok(Some(*id)),
            None if !self.all => Ok(None),
            _ => Ok(Some(match tracking {
                Some(local) => refs.resolve(local)?.id.unwrap_or_else(Id::null),
                None => Id::null(),
            })),
        }
    }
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
        return Ok(Decision::Reject(b"stale info"));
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
