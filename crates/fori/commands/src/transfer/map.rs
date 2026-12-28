//! Collect one advertisement in flat storage. Keep transport order until
//! refspec expansion; FETCH_HEAD orders merge, other, then tracking-only rows.
use super::{
    config::Remote,
    refspec::{Mode, Spec},
    transport_error,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_net::session::{Negotiated, Session};
use fori_refs::RefName;
use std::{
    collections::{HashMap, HashSet},
    io,
    ops::Range,
};

#[derive(Default)]
pub(crate) struct Listing<H: HashKind> {
    names: Vec<u8>,
    rows: Vec<Tip<Range<usize>, H>>,
    pub head: Option<Vec<u8>>,
}

#[derive(Clone, Copy)]
struct Tip<N, H: HashKind> {
    name: N,
    id: Id<H>,
    peeled: Option<Id<H>>,
}

impl<H: HashKind> Listing<H> {
    pub(crate) fn read(peer: Negotiated) -> Result<(Self, Session<H>)> {
        let mut list = Self::default();
        let session = peer
            .list::<H>(|item| {
                if item.name == b"HEAD" {
                    list.head = item.symref.map(<[u8]>::to_vec);
                }
                let Some(id) = item.id else { return Ok(()) };
                if let Some(base) = item.name.strip_suffix(b"^{}") {
                    if let Some(tip) = list.rows.last_mut()
                        && list.names.get(tip.name.clone()) == Some(base)
                    {
                        tip.peeled = Some(id);
                    }
                    return Ok(());
                }
                if id.is_null() || RefName::new(item.name).is_err() {
                    return Err(io::Error::other("invalid advertised reference"));
                }
                let start = list.names.len();
                list.names.extend_from_slice(item.name);
                list.rows.push(Tip { name: start..list.names.len(), id, peeled: item.peeled });
                Ok(())
            })
            .map_err(transport_error)?;
        Ok((list, session))
    }

    pub(crate) fn stale(&self, refs: &dyn fori_refs::RefStore<H>, specs: &[Spec<'_>]) -> Result<Vec<(Vec<u8>, Id<H>)>> {
        let mut inverse = Vec::new();
        for spec in specs {
            let Some(dst) = spec.destination else { continue };
            if !spec.source.starts_with(b"refs/")
                || ![b"refs/remotes/".as_slice(), b"refs/tags/"].iter().any(|p| dst.starts_with(p))
            {
                return Err(Error::unsupported("prune outside tracking and tag namespaces"));
            }
            inverse.push(Spec { mode: Mode::Normal, source: dst, destination: Some(spec.source) });
        }
        if inverse.is_empty() {
            return Ok(Vec::new());
        }
        let advertised: HashSet<_> = self.tips().map(|tip| tip.name).collect();
        let mut stale = Vec::new();
        let mut source = Vec::new();
        crate::ranges::ref_pages(refs, b"refs/", |page| {
            'local: for row in page.rows().filter(|row| row.symbolic.is_none()) {
                let mut tracked = false;
                for spec in inverse.iter().filter(|spec| spec.matches(row.name)) {
                    spec.expand(row.name, &mut source)?;
                    if excluded(specs, &source) || advertised.contains(source.as_slice()) {
                        continue 'local;
                    }
                    tracked = true;
                }
                if tracked {
                    stale.push((row.name.to_vec(), row.id));
                }
            }
            Ok(())
        })?;
        Ok(stale)
    }

    fn tips(&self) -> impl Iterator<Item = Tip<&[u8], H>> {
        self.rows.iter().map(|row| Tip { name: &self.names[row.name.clone()], id: row.id, peeled: row.peeled })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Entry {
    Merge,
    Other,
    AutoTag,
    Tracking,
}

pub(crate) struct Mapping<'a, H: HashKind> {
    pub source: &'a [u8],
    pub id: Id<H>,
    pub force: bool,
    pub entry: Entry,
    dest: Range<usize>,
}
impl<H: HashKind> Mapping<'_, H> {
    pub(crate) fn destination<'b>(&self, arena: &'b [u8]) -> Option<&'b [u8]> {
        (!self.dest.is_empty()).then(|| &arena[self.dest.clone()])
    }
}

#[derive(Default)]
pub(crate) struct Plan<'a, H: HashKind> {
    pub destinations: Vec<u8>,
    pub rows: Vec<Mapping<'a, H>>,
    scratch: Vec<u8>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Tags {
    #[default]
    Auto,
    All,
    None,
}

fn excluded(specs: &[Spec<'_>], name: &[u8]) -> bool {
    specs.iter().any(|s| s.mode == Mode::Exclude && s.matches(name))
}

fn shorthand(name: &[u8], src: &[u8]) -> bool {
    [b"refs/".as_slice(), b"refs/heads/", b"refs/tags/", b"refs/remotes/"]
        .iter()
        .any(|p| name.strip_prefix(*p) == Some(src))
}

impl<'a, H: HashKind> Plan<'a, H> {
    fn add(&mut self, spec: Spec<'_>, name: &'a [u8], id: Id<H>, entry: Entry) -> Result<()> {
        spec.expand(name, &mut self.scratch)?;
        let start = self.destinations.len();
        self.destinations.extend_from_slice(&self.scratch);
        self.rows.push(Mapping {
            source: name,
            id,
            entry,
            force: spec.mode == Mode::Force,
            dest: start..self.destinations.len(),
        });
        Ok(())
    }

    fn dedup(&mut self) -> Result<()> {
        let mut seen = HashMap::new();
        let mut conflict = false;
        let arena = &self.destinations;
        self.rows.retain(|row| {
            let Some(dst) = row.destination(arena) else { return true };
            if let Some(source) = seen.insert(dst, row.source) {
                conflict |= source != row.source;
                false
            } else {
                true
            }
        });
        if conflict {
            return Err(Error::invalid("multiple sources for the same fetch destination"));
        }
        Ok(())
    }

    pub(crate) fn select(
        list: &'a Listing<H>,
        remote: &Remote<'_>,
        explicit: &[Spec<'_>],
        configured: &[Spec<'_>],
        tags: Tags,
    ) -> Result<Self> {
        let mut plan = Self::default();
        let default = [Spec::fetch(b"HEAD")?];
        let specs = if !explicit.is_empty() {
            explicit
        } else if !configured.is_empty() || !remote.merge.is_empty() {
            configured
        } else {
            &default
        };
        for (i, &spec) in specs.iter().enumerate() {
            if spec.mode == Mode::Exclude {
                continue;
            }
            let mut found = false;
            for tip in list.tips() {
                if !spec.matches(tip.name) && (spec.wildcard() || !shorthand(tip.name, spec.source)) {
                    continue;
                }
                found = true;
                let merge = !explicit.is_empty()
                    || remote.merge.contains(&tip.name)
                    || (i == 0 && !spec.wildcard() && remote.merge.is_empty());
                if !excluded(specs, tip.name) {
                    plan.add(spec, tip.name, tip.id, if merge { Entry::Merge } else { Entry::Other })?;
                }
                if !spec.wildcard() {
                    break;
                }
            }
            if !found && !spec.wildcard() {
                return Err(Error::invalid("couldn't find remote ref"));
            }
        }
        if explicit.is_empty() {
            for &name in &remote.merge {
                if !plan.rows.iter().any(|row| row.source == name)
                    && let Some(tip) = list.tips().find(|tip| tip.name == name)
                    && !excluded(specs, name)
                {
                    plan.add(Spec::fetch(name)?, tip.name, tip.id, Entry::Merge)?;
                }
            }
        }
        let primary = plan.rows.len();
        if tags == Tags::All || tags == Tags::Auto && !plan.destinations.is_empty() {
            let tag = Spec::fetch(b"refs/tags/*:refs/tags/*")?;
            let wanted: HashSet<_> = plan.rows.iter().map(|row| row.id).collect();
            for tip in list.tips().filter(|tip| tag.matches(tip.name)) {
                if !excluded(specs, tip.name) && (tags == Tags::All || wanted.contains(&tip.peeled.unwrap_or(tip.id))) {
                    plan.add(tag, tip.name, tip.id, if tags == Tags::Auto { Entry::AutoTag } else { Entry::Other })?;
                }
            }
        }
        if !explicit.is_empty() {
            for &spec in configured.iter().filter(|s| s.mode != Mode::Exclude && s.destination.is_some()) {
                for i in 0..primary {
                    let row = &plan.rows[i];
                    if spec.matches(row.source) && !excluded(configured, row.source) {
                        plan.add(spec, row.source, row.id, Entry::Tracking)?;
                    }
                }
            }
        }
        plan.dedup()?;
        plan.rows.sort_by_key(|row| row.entry);
        Ok(plan)
    }
}
