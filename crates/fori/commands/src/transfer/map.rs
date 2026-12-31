//! Collect one advertisement in flat storage. Keep transport order until
//! refspec expansion; FETCH_HEAD orders merge, other, then tracking-only rows.
use super::source::{Download, Peer};
use super::{
    config::Remote,
    refspec::{Mode, Spec},
    transport_error,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::RefName;
use std::{
    collections::{HashMap, HashSet},
    io,
    ops::Range,
};

// Keep tombstones out of the live scan when successive children prune
// disjoint ref sets. Neither view is a substitute for publication CAS.
#[derive(Default)]
pub(crate) struct PlannedRefs<H: HashKind> {
    live: std::collections::BTreeMap<Vec<u8>, Id<H>>,
    deleted: HashSet<Vec<u8>>,
}

impl<H: HashKind> PlannedRefs<H> {
    pub(crate) fn manages(name: &[u8]) -> bool {
        name.starts_with(b"refs/tags/")
            || name.starts_with(b"refs/prefetch/")
            || name.starts_with(b"refs/remotes/") && !name.ends_with(b"/HEAD")
    }

    pub(crate) fn record(&mut self, name: &[u8], id: Option<Id<H>>) {
        if !Self::manages(name) {
            return;
        }
        if let Some(id) = id {
            self.deleted.remove(name);
            self.live.insert(name.to_vec(), id);
        } else {
            self.live.remove(name);
            self.deleted.insert(name.to_vec());
        }
    }

    pub(crate) fn contains(&self, name: &[u8]) -> bool {
        self.deleted.contains(name) || self.live.contains_key(name)
    }

    pub(crate) fn expected(&self, name: &[u8], original: Option<Id<H>>) -> Option<Id<H>> {
        if self.deleted.contains(name) { None } else { self.live.get(name).copied().or(original) }
    }
}

// Only a fixed namespace can be checked before expanding a wildcard. Reject
// case aliases of repository state even when running on a case-sensitive disk.
fn custom_namespace(dst: &[u8]) -> bool {
    let Some(rest) = dst.strip_prefix(b"refs/") else { return false };
    let Some(end) = rest.iter().position(|&c| c == b'/') else { return false };
    let name = &rest[..end];
    !name.is_empty()
        && name.is_ascii()
        && !name.contains(&b'*')
        && !matches!(
            name.to_ascii_lowercase().as_slice(),
            b"heads"
                | b"stash"
                | b"notes"
                | b"replace"
                | b"bisect"
                | b"worktree"
                | b"rewritten"
                | b"original"
                | b"namespaces"
                | b"remotes"
                | b"tags"
                | b"prefetch"
        )
}

#[test]
fn custom_prune_requires_an_unprotected_namespace() {
    assert!(custom_namespace(b"refs/hidden/*"));
    for dst in [
        "refs/*",
        "refs/he*ds/main",
        "refs/HEADS/*",
        "refs/stash",
        "refs/notes/*",
        "refs/replace/*",
        "refs/worktree/*",
        "refs/bisect/*",
        "refs/rewritten/*",
        "refs/namespaces/*",
        "HEAD",
    ] {
        assert!(!custom_namespace(dst.as_bytes()), "{dst}");
    }
}

pub(crate) fn dangling<H: HashKind>(
    refs: &dyn fori_refs::RefStore<H>,
    stale: &[(Vec<u8>, Id<H>)],
    dry: bool,
    indent: &[u8],
    out: &mut Vec<u8>,
) -> Result<()> {
    let removed: HashSet<_> = stale.iter().map(|(name, _)| name.as_slice()).collect();
    let verb = if dry { b" will become".as_slice() } else { b" has become" };
    let when = if dry { b" is deleted\n".as_slice() } else { b" was deleted\n" };
    crate::ranges::ref_pages(refs, b"refs/", |page| {
        for row in page.rows() {
            if let Some(target) = row.symbolic
                && removed.contains(target)
            {
                out.extend_from_slice(&[indent, row.name, verb, b" dangling after ", target, when].concat());
            }
        }
        Ok(())
    })
}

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

pub(crate) enum Prune {
    Remote { bare_mirror: bool },
    Fetch { explicit: bool, empty_refmap: bool },
}

// Only an explicit branch subtree may authorize local branch deletion. Never
// extend this to the whole heads namespace or to a configured fetch mapping.
fn branch_subtree(pattern: &[u8]) -> bool {
    pattern.strip_prefix(b"refs/heads/").and_then(|s| s.strip_suffix(b"/*")).is_some_and(|p| !p.is_empty())
}

impl<H: HashKind> Listing<H> {
    /// A checked local clone copies the object database directly. It needs
    /// only the ref names and IDs, not a pack negotiation or peeled tags.
    pub(crate) fn local(layout: &fori_repo::Layout) -> Result<Self> {
        let refs = crate::revision::refs::<H>(layout)?;
        let head = refs.resolve(RefName::new(b"HEAD")?)?;
        let mut list = Self::default();
        if head.name != b"HEAD" {
            list.head = Some(head.name);
        }
        if let Some(id) = head.id {
            list.record(b"HEAD", id, None);
        }
        crate::ranges::ref_pages(&*refs, b"refs/", |page| {
            if let Some(name) = page.broken().next() {
                return Err(Error::invalid(format!(
                    "'{}' has neither a valid OID nor a target",
                    String::from_utf8_lossy(name)
                )));
            }
            for row in page.rows() {
                list.record(row.name, row.id, None);
            }
            Ok(())
        })?;
        Ok(list)
    }

    /// Single-branch clone applies even configured refspecs to just this tip.
    pub(crate) fn only(&self, name: Option<&[u8]>) -> Self {
        let mut selected = Self::default();
        if let Some(name) = name
            && let Some(tip) = self.tips().find(|tip| tip.name == name)
        {
            selected.record(name, tip.id, tip.peeled);
        }
        selected
    }

    fn record(&mut self, name: &[u8], id: Id<H>, peeled: Option<Id<H>>) {
        let start = self.names.len();
        self.names.extend_from_slice(name);
        self.rows.push(Tip { name: start..self.names.len(), id, peeled });
    }

    pub(crate) fn read(peer: Peer) -> Result<(Self, Download<H>)> {
        Self::read_with_haves(peer, None)
    }

    pub(crate) fn read_with_haves(peer: Peer, mut extra: Option<&mut Vec<Id<H>>>) -> Result<(Self, Download<H>)> {
        let mut list = Self::default();
        let http_v2 = matches!(&peer, Peer::Wire(peer) if peer.http_v2());
        let session = peer
            .list::<H>(|item| {
                if http_v2 && RefName::new(item.name).is_err() {
                    eprintln!("warning: remote advertised invalid ref name");
                    return Ok(());
                }
                if item.name == b"HEAD" {
                    list.head = match item.symref {
                        Some(target) if http_v2 && RefName::new(target).is_err() => {
                            eprintln!("warning: remote advertised invalid symref-target");
                            None
                        }
                        target => target.map(<[u8]>::to_vec),
                    };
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
                // receive-pack advertises alternates as repeated .have
                // pseudo-refs. They can be thin bases, never push targets.
                if item.name == b".have"
                    && !id.is_null()
                    && let Some(bases) = extra.as_deref_mut()
                {
                    bases.push(id);
                    return Ok(());
                }
                if id.is_null() || RefName::new(item.name).is_err() {
                    return Err(io::Error::other("invalid advertised reference"));
                }
                list.record(item.name, id, item.peeled);
                Ok(())
            })
            .map_err(transport_error)?;
        Ok((list, session))
    }

    fn resolve(&self, source: &[u8]) -> Option<Tip<&[u8], H>> {
        self.tips()
            .filter_map(|tip| Some((precedence(tip.name, source)?, tip)))
            .min_by_key(|&(rank, _)| rank)
            .map(|(_, tip)| tip)
    }

    pub(crate) fn stale(
        &self,
        refs: &dyn fori_refs::RefStore<H>,
        specs: &[Spec<'_>],
        scope: Prune,
    ) -> Result<Vec<(Vec<u8>, Id<H>)>> {
        self.stale_with_plans(refs, specs, scope, None)
    }

    pub(crate) fn stale_with_plans(
        &self,
        refs: &dyn fori_refs::RefStore<H>,
        specs: &[Spec<'_>],
        scope: Prune,
        planned: Option<&PlannedRefs<H>>,
    ) -> Result<Vec<(Vec<u8>, Id<H>)>> {
        let advertised: HashSet<_> = self.tips().map(|tip| tip.name).collect();
        let mut inverse = Vec::new();
        for spec in specs {
            let Some(dst) = spec.destination else { continue };
            if matches!(scope, Prune::Remote { bare_mirror: true }) && spec.source == b"refs/*" && dst == spec.source {
                inverse.push(*spec);
                continue;
            }
            if !spec.source.starts_with(b"refs/")
                || !([b"refs/remotes/".as_slice(), b"refs/tags/", b"refs/prefetch/"].iter().any(|p| dst.starts_with(p))
                    || matches!(scope, Prune::Fetch { empty_refmap: true, .. }) && custom_namespace(dst)
                    || matches!(scope, Prune::Fetch { explicit: true, .. })
                        && branch_subtree(spec.source)
                        && branch_subtree(dst))
            {
                // An explicit branch mapping whose source was advertised
                // cannot cause a deletion. Keep it in the inverse mapping
                // so overlapping refspecs also see that it is live.
                if !dst.starts_with(b"refs/heads/") || spec.wildcard() || !advertised.contains(spec.source) {
                    return Err(Error::unsupported("prune outside tracking and tag namespaces"));
                }
            }
            inverse.push(Spec { mode: Mode::Normal, source: dst, destination: Some(spec.source) });
        }
        if inverse.is_empty() {
            return Ok(Vec::new());
        }
        let mut stale = Vec::new();
        let mut source = Vec::new();
        let mut consider = |name: &[u8], id| -> Result<()> {
            let mut tracked = false;
            for spec in inverse.iter().filter(|spec| spec.matches(name)) {
                spec.expand(name, &mut source)?;
                if excluded(specs, &source) || advertised.contains(source.as_slice()) {
                    return Ok(());
                }
                tracked = true;
            }
            if tracked {
                stale.push((name.to_vec(), id));
            }
            Ok(())
        };
        crate::ranges::ref_pages(refs, b"refs/", |page| {
            for row in page.rows().filter(|row| row.symbolic.is_none()) {
                if !planned.is_some_and(|planned| planned.contains(row.name)) {
                    consider(row.name, row.id)?;
                }
            }
            Ok(())
        })?;
        if let Some(planned) = planned.filter(|p| !p.live.is_empty()) {
            use std::ops::Bound::{Included, Unbounded};
            // Avoid rescanning all preceding remotes for each disjoint namespace.
            let mut prefixes: Vec<_> =
                inverse.iter().map(|spec| spec.source.split(|&c| c == b'*').next().unwrap_or_default()).collect();
            prefixes.sort_unstable();
            let mut previous: Option<&[u8]> = None;
            for prefix in prefixes {
                if previous.is_some_and(|p| prefix.starts_with(p)) {
                    continue;
                }
                previous = Some(prefix);
                let range = planned.live.range::<[u8], _>((Included(prefix), Unbounded));
                for (name, id) in range.take_while(|(name, _)| name.starts_with(prefix)) {
                    consider(name, *id)?;
                }
            }
            stale.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        }
        Ok(stale)
    }

    // remote.c:guess_remote_head(REMOTE_GUESS_HEAD_ALL). An unborn symref
    // still matters to clone, but cannot select an existing tracking branch.
    pub(crate) fn head_branches(&self) -> impl Iterator<Item = &[u8]> {
        let head = self.advertised().find(|(name, _)| *name == b"HEAD").map(|(_, id)| id);
        self.advertised().filter_map(move |(name, id)| {
            let oid = head?;
            let matches = self.head.as_deref().map_or(id == oid, |target| target == name);
            (matches && name.starts_with(b"refs/heads/")).then_some(name)
        })
    }

    pub(crate) fn unique_head(&self) -> Option<&[u8]> {
        let mut branches = self.head_branches();
        let first = branches.next()?;
        branches.next().is_none().then_some(first)
    }

    pub(crate) fn advertised(&self) -> impl Iterator<Item = (&[u8], Id<H>)> {
        self.tips().map(|tip| (tip.name, tip.id))
    }

    // Negotiation sees the full advertisement, including peeled tag lines,
    // in name order. Keep the original rows intact for FETCH_HEAD and updates.
    pub(super) fn negotiation_ids(&self) -> Vec<Id<H>> {
        let mut rows: Vec<_> = self.tips().collect();
        rows.sort_by_key(|tip| tip.name);
        let mut seen = HashSet::new();
        rows.into_iter()
            .flat_map(|tip| std::iter::once(tip.id).chain(tip.peeled))
            .filter(|id| seen.insert(*id))
            .collect()
    }

    fn tips(&self) -> impl Iterator<Item = Tip<&[u8], H>> {
        // Only record() creates these spans; their storage never leaves this listing.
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
    pub wildcard: bool,
    pub entry: Entry,
    dest: Range<usize>,
}
impl<H: HashKind> Mapping<'_, H> {
    pub(crate) fn destination<'b>(&self, arena: &'b [u8]) -> Option<&'b [u8]> {
        arena.get(self.dest.clone()).filter(|name| !name.is_empty())
    }
}

#[derive(Default)]
pub(crate) struct Plan<'a, H: HashKind> {
    pub destinations: Vec<u8>,
    pub rows: Vec<Mapping<'a, H>>,
    pub follow_tags: bool,
    scratch: Vec<u8>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Tags {
    #[default]
    Auto,
    All,
    None,
}

impl Tags {
    pub(crate) fn may_follow(self, specs: &[Spec<'_>], configured: &[Spec<'_>]) -> bool {
        let selected = if specs.is_empty() { configured } else { specs };
        self == Self::Auto && selected.iter().any(|s| s.destination.is_some())
    }
}

fn excluded(specs: &[Spec<'_>], name: &[u8]) -> bool {
    specs.iter().any(|s| s.mode == Mode::Exclude && s.matches(name))
}

// Git refs.c: ref_rev_parse_rules. Advertisement order is not precedence.
fn precedence(name: &[u8], src: &[u8]) -> Option<usize> {
    crate::revision::REF_RULES
        .iter()
        .position(|&(prefix, suffix)| name.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix)) == Some(src))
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
            wildcard: spec.wildcard(),
            dest: start..self.destinations.len(),
        });
        Ok(())
    }

    fn dedup(&mut self) -> Result<()> {
        let mut seen = HashMap::new();
        let mut conflict = None;
        let arena = &self.destinations;
        self.rows.retain(|row| {
            let Some(dst) = row.destination(arena) else { return true };
            let tracking = row.entry == Entry::Tracking;
            let first = match seen.entry(dst) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert((row.source, tracking));
                    return true;
                }
                std::collections::hash_map::Entry::Occupied(slot) => *slot.get(),
            };
            if first.0 != row.source && conflict.is_none() {
                // Explicit destinations precede incidental tracking mappings.
                let dst = String::from_utf8_lossy(dst);
                let old = String::from_utf8_lossy(first.0);
                let new = String::from_utf8_lossy(row.source);
                if first.1 {
                    conflict = Some(format!("{dst} tracks both {old} and {new}"));
                } else if tracking {
                    eprintln!("warning: {dst} usually tracks {new}, not {old}");
                } else {
                    conflict = Some(format!("Cannot fetch both {old} and {new} to {dst}"));
                }
            }
            false
        });
        if let Some(message) = conflict {
            return Err(Error::invalid(message));
        }
        Ok(())
    }

    /// Recheck after installation: a tag may point at any newly reachable
    /// object (including an interior tree or blob), not just a wanted commit.
    pub(crate) fn backfill(
        &self,
        list: &'a Listing<H>,
        specs: &[Spec<'_>],
        store: &fori_odb::ObjectStore<H>,
    ) -> Result<Self> {
        let mut more = Self::default();
        let tag = Spec::fetch(b"refs/tags/*:refs/tags/*")?;
        let selected: HashSet<_> = self.rows.iter().filter_map(|r| r.destination(&self.destinations)).collect();
        let candidates: Vec<_> = list
            .tips()
            .filter(|t| tag.matches(t.name) && !selected.contains(t.name) && !excluded(specs, t.name))
            .collect();
        let targets: Vec<_> = candidates.iter().map(|t| t.peeled.unwrap_or(t.id)).collect();
        let mut present = Vec::new();
        store.probe(&targets, &mut present)?;
        for (tip, found) in candidates.into_iter().zip(present) {
            if found {
                more.add(tag, tip.name, tip.id, Entry::AutoTag)?;
            }
        }
        Ok(more)
    }

    pub(crate) fn select(
        list: &'a Listing<H>,
        remote: &Remote<'_>,
        explicit: &[Spec<'a>],
        configured: &[Spec<'a>],
        tags: Tags,
        local: Option<&fori_odb::ObjectStore<H>>,
    ) -> Result<Self> {
        let mut plan = Self::default();
        let specs = if explicit.is_empty() { configured } else { explicit };
        // add_merge_config matches the first configured row before applying
        // exclusions. Only unmatched merge names use advertisement precedence.
        let mut pending: HashSet<_> = remote.merge.iter().copied().collect();
        let mut merge_entry = |name: &[u8], first: bool| {
            if !explicit.is_empty() || (first && !remote.has_merge) {
                return Entry::Merge;
            }
            let before = pending.len();
            if before != 0 {
                for &(prefix, suffix) in crate::revision::REF_RULES {
                    if let Some(short) = name.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix)) {
                        pending.remove(short);
                    }
                }
            }
            if pending.len() != before { Entry::Merge } else { Entry::Other }
        };
        for (i, &spec) in specs.iter().enumerate() {
            if spec.mode == Mode::Exclude {
                continue;
            }
            if let Some(id) = Id::<H>::from_hex(spec.source) {
                let entry = merge_entry(spec.source, i == 0);
                if !excluded(specs, spec.source) {
                    plan.add(spec, spec.source, id, entry)?;
                }
                continue;
            }
            let selected = if spec.wildcard() {
                None
            } else {
                Some(
                    list.resolve(spec.source)
                        .ok_or_else(|| {
                            Error::invalid(format!("couldn't find remote ref {}", String::from_utf8_lossy(spec.source)))
                        })?
                        .name,
                )
            };
            for tip in list.tips() {
                if !selected.map_or_else(|| spec.matches(tip.name), |name| name == tip.name) {
                    continue;
                }
                let entry = merge_entry(tip.name, i == 0 && !spec.wildcard());
                if !excluded(specs, tip.name) {
                    plan.add(spec, tip.name, tip.id, entry)?;
                }
                if !spec.wildcard() {
                    break;
                }
            }
        }
        if explicit.is_empty() {
            for &name in &remote.merge {
                if pending.remove(name)
                    && let Some(tip) = list.resolve(name)
                    && !plan.rows.iter().any(|row| row.source == tip.name)
                    && !excluded(specs, tip.name)
                {
                    plan.add(Spec::fetch(tip.name)?, tip.name, tip.id, Entry::Merge)?;
                }
            }
        }
        let primary = plan.rows.len();
        // Opportunistic tracking destinations added below do not enable tag following.
        plan.follow_tags = tags == Tags::Auto && !plan.destinations.is_empty();
        if tags == Tags::All || plan.follow_tags {
            let tag = Spec::fetch(b"refs/tags/*:refs/tags/*")?;
            let mut wanted: HashSet<_> = plan.rows.iter().map(|row| row.id).collect();
            // Git builtin/fetch.c:find_non_local_tags includes targets
            // already present *before* transfer in advertisement order.
            // Only newly reachable targets belong to the later backfill.
            if tags == Tags::Auto
                && let Some(store) = local
            {
                let targets: Vec<_> = list
                    .tips()
                    .filter(|tip| tag.matches(tip.name) && !excluded(specs, tip.name))
                    .map(|tip| tip.peeled.unwrap_or(tip.id))
                    .filter(|id| !wanted.contains(id))
                    .collect();
                let mut present = Vec::new();
                store.probe(&targets, &mut present)?;
                wanted.extend(targets.into_iter().zip(present).filter_map(|(id, found)| found.then_some(id)));
            }
            for tip in list.tips().filter(|tip| tag.matches(tip.name)) {
                if !excluded(specs, tip.name) && (tags == Tags::All || wanted.contains(&tip.peeled.unwrap_or(tip.id))) {
                    plan.add(tag, tip.name, tip.id, if tags == Tags::Auto { Entry::AutoTag } else { Entry::Other })?;
                }
            }
        }
        if !explicit.is_empty() {
            for &spec in configured.iter().filter(|s| s.mode != Mode::Exclude) {
                // Even a destinationless refmap (including an empty one for HEAD)
                // reports its first match, without appending a second receipt.
                if spec.destination.is_none() {
                    if let Some(row) = plan
                        .rows
                        .iter()
                        .take(primary)
                        .filter_map(|row| Some((precedence(row.source, spec.source)?, row)))
                        .min_by_key(|&(rank, _)| rank)
                        .map(|(_, row)| row)
                        && !excluded(configured, row.source)
                    {
                        plan.add(spec, row.source, row.id, Entry::Tracking)?;
                    }
                    continue;
                }
                for i in 0..primary {
                    let row = plan.rows.get(i).ok_or_else(|| Error::invalid("missing primary mapping"))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_checks_the_supplied_storage() {
        let mut row = Mapping {
            source: b"HEAD",
            id: Id::<fori_core::Sha1>::null(),
            force: false,
            wildcard: false,
            entry: Entry::Merge,
            dest: 1..5,
        };
        assert_eq!(row.destination(b"xHEAD"), Some(b"HEAD".as_slice()));
        assert_eq!(row.destination(b"HEAD"), None);
        row.dest = 0..0;
        assert_eq!(row.destination(b""), None);
    }
}
