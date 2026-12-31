//! Decide which advertised tips may move before starting receive-pack's write phase.
mod objects;
use super::refspec::{Mode, Spec};
use crate::{Context, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::History;
use fori_odb::ObjectStore;
use fori_refs::{RefName, RefStore};
pub(crate) use objects::{Objects, Walk, objects};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

pub(crate) struct Candidate<H: HashKind> {
    pub source: Range<usize>,
    pub dest: Range<usize>,
    pub id: Id<H>,
    pub force: bool,
    pub peerless: bool,
}

// Git's get_local_heads checks the part after refs/ as a multi-component ref.
// An explicit revision can still name an object outside this set.
fn local_head(name: &[u8]) -> bool {
    name.strip_prefix(b"refs/").is_some_and(|tail| tail.contains(&b'/'))
}

fn inverse(spec: Spec<'_>) -> Result<Spec<'_>> {
    Ok(Spec {
        source: spec.destination.ok_or_else(|| Error::invalid("missing push destination"))?,
        destination: Some(spec.source),
        mode: spec.mode,
    })
}

/// Explicit updates reserve their destinations before patterns are matched.
/// Matching `:` is the fallback in both directions, regardless of argument order.
#[derive(Default)]
pub(crate) struct Patterns<'a> {
    maps: Vec<Spec<'a>>,
    matching: Option<Mode>,
    excluded_names: HashSet<&'a [u8]>,
    excluded_patterns: Vec<Spec<'a>>,
}

impl<'a> Patterns<'a> {
    pub(crate) fn parse<H: HashKind>(&mut self, raw: &'a [u8]) -> Result<bool> {
        let invalid = || Error::invalid(format!("invalid refspec '{}'", String::from_utf8_lossy(raw)));
        if let Some(source) = raw.strip_prefix(b"^") {
            if source.is_empty() || Id::<H>::from_hex(source).is_some() {
                return Err(invalid());
            }
            let source = if source == b"@" { b"HEAD" } else { source };
            RefName::check_onelevel_pattern(source).map_err(|_| invalid())?;
            if source.contains(&b'*') {
                self.excluded_patterns.push(Spec { source, destination: None, mode: Mode::Exclude });
            } else {
                self.excluded_names.insert(source);
            }
            return Ok(true);
        }
        let value = raw.strip_prefix(b"+").unwrap_or(raw);
        let mode = if value == raw { Mode::Normal } else { Mode::Force };
        if value.starts_with(b"^") && !value.contains(&b':') {
            return Err(invalid());
        }
        if value != b":" && !value.contains(&b'*') {
            return Ok(false);
        }
        if value == b":" {
            if self.matching.is_none() || mode == Mode::Force {
                self.matching = Some(mode);
            }
        } else if value.contains(&b':') {
            self.maps.push(Spec::fetch(raw).map_err(|_| invalid())?);
        } else {
            RefName::check_onelevel_pattern(value).map_err(|_| invalid())?;
            self.maps.push(Spec { source: value, destination: Some(value), mode });
        }
        Ok(true)
    }

    pub(crate) fn mirror_matching(&mut self) -> Result<()> {
        // In a mirror, ':' falls back to every namespace, including new destinations.
        if let Some(mode) = self.matching.take() {
            self.maps.push(Spec { source: b"refs/*", destination: Some(b"refs/*"), mode });
        }
        self.check_prune()
    }

    pub(crate) fn check_prune(&self) -> Result<()> {
        // A wildcard may carry the namespace itself, as in *:*-copy.
        if self.maps.iter().any(|spec| {
            let dst = spec.destination.unwrap_or(spec.source);
            if dst == spec.source || dst.starts_with(b"refs/") {
                return false;
            }
            let prefix = spec.source.split(|&b| b == b'*').next().unwrap_or_default();
            !b"refs/".starts_with(prefix) || dst.strip_prefix(prefix).is_none_or(|tail| !tail.starts_with(b"*"))
        }) {
            return Err(Error::unsupported("unqualified prune pattern"));
        }
        Ok(())
    }

    pub(crate) fn excluded(&self, name: &[u8]) -> bool {
        self.excluded_names.contains(name) || self.excluded_patterns.iter().any(|p| p.matches(name))
    }

    // A literal inverse like HEAD or heads/main matches a prune rule but can
    // never be a wildcard source. Don't look it up as a revision or a path.
    fn reverse_sources(&self, dest: &[u8], sources: &mut Vec<Vec<u8>>) -> Result<bool> {
        let start = sources.len();
        let mut first_outside = false;
        for spec in &self.maps {
            let reverse = inverse(*spec)?;
            if !reverse.matches(dest) {
                continue;
            }
            let source = if reverse.source == spec.source {
                dest.to_vec()
            } else {
                let mut source = Vec::new();
                reverse.expand_pattern(dest, &mut source)?;
                source
            };
            if local_head(&source) {
                sources.push(source);
            } else {
                if source.starts_with(b"refs/") {
                    RefName::qualified(&source)?;
                }
                first_outside |= sources.len() == start;
            }
        }
        if self.matching.is_some() && dest.starts_with(b"refs/heads/") {
            sources.push(dest.to_vec());
        }
        Ok(first_outside)
    }

    fn routed_elsewhere(&self, source: &[u8], dest: &[u8], out: &mut Vec<u8>) -> Result<bool> {
        Ok(self.mapping(source, out)?.is_some() && out.as_slice() != dest)
    }

    fn mapping(&self, name: &[u8], out: &mut Vec<u8>) -> Result<Option<(Mode, bool)>> {
        for &spec in &self.maps {
            if spec.matches(name) {
                out.clear();
                if spec.destination == Some(spec.source) {
                    out.extend_from_slice(name);
                } else {
                    spec.expand_pattern(name, out)?;
                    if !out.starts_with(b"refs/") {
                        return Err(Error::unsupported("push pattern expands outside refs/"));
                    }
                    RefName::qualified(out)?;
                }
                return Ok(Some((spec.mode, false)));
            }
        }
        if let Some(mode) = self.matching
            && name.starts_with(b"refs/heads/")
        {
            out.clear();
            out.extend_from_slice(name);
            return Ok(Some((mode, true)));
        }
        Ok(None)
    }
}

pub(crate) struct Source<'a, H: HashKind> {
    // A revision can resolve to a full name without matching a local ref.
    pub(crate) named: bool,
    src: &'a [u8],
    dst: Option<&'a [u8]>,
    full: Option<Vec<u8>>,
    id: Id<H>,
    force: bool,
}

enum Match<T> {
    None,
    One(Vec<u8>, T),
    Ambiguous,
}

// remote.c:add_refspec_match. Exact, top-level, head and tag matches
// outrank both abbreviated remote-tracking spellings.
fn ref_match<T>(pattern: &[u8], mut lookup: impl FnMut(&[u8]) -> Result<Option<T>>) -> Result<Match<T>> {
    let mut found = Match::None;
    for &(prefix, suffix) in revision::REF_RULES {
        if prefix == b"refs/remotes/" && !matches!(found, Match::None) && suffix.is_empty() {
            break;
        }
        let name = [prefix, pattern, suffix].concat();
        if let Some(value) = lookup(&name)? {
            if !matches!(found, Match::None) {
                return Ok(Match::Ambiguous);
            }
            found = Match::One(name, value);
        }
    }
    Ok(found)
}

type LocalMatch<H> = Match<(Id<H>, Vec<u8>)>;

fn local_match<H: HashKind>(refs: &dyn RefStore<H>, src: &[u8]) -> Result<LocalMatch<H>> {
    ref_match(src, |name| {
        if !local_head(name) {
            return Ok(None);
        }
        let Ok(reference) = RefName::qualified(name) else { return Ok(None) };
        let resolved = refs.resolve(reference)?;
        Ok(resolved.id.map(|id| (id, resolved.name)))
    })
}

// A child push-check matches refs, not revisions. Keep lookup failures distinct
// from a successful lookup that found no unique source.
pub(crate) fn child_source<H: HashKind>(refs: &dyn RefStore<H>, name: &[u8]) -> Result<bool> {
    Ok(matches!(local_match(refs, name)?, Match::One(..)))
}

pub(crate) fn child_source_error(name: &[u8]) -> Error {
    Error::invalid(format!("src refspec '{}' must name a ref", super::refspec::diagnostic_name(name)))
}

pub(crate) fn child_exclusions(specs: &[Vec<u8>]) -> impl Iterator<Item = &[u8]> {
    specs
        .iter()
        .filter_map(|spec| spec.strip_prefix(b"^"))
        .filter(|name| !name.contains(&b'*') && !matches!(*name, b"HEAD" | b"@"))
}

pub(crate) fn missing_child_exclusion<'a, H: HashKind>(
    layout: &fori_repo::Layout,
    specs: &'a [Vec<u8>],
) -> Result<Option<&'a [u8]>> {
    let mut names = child_exclusions(specs).peekable();
    if names.peek().is_some() {
        let refs = revision::refs::<H>(layout)?;
        for name in names {
            if !child_source(&*refs, name)? {
                return Ok(Some(name));
            }
        }
    }
    Ok(None)
}

pub(crate) fn check_child_exclusions<H: HashKind>(layout: &fori_repo::Layout, specs: &[Vec<u8>]) -> Result<()> {
    if let Some(name) = missing_child_exclusion::<H>(layout, specs)? {
        return Err(child_source_error(name));
    }
    Ok(())
}

struct Absence {
    dest: Range<usize>,
    source: Vec<u8>,
    // The first inverse alone decides ordinary prune, even if it maps elsewhere.
    required: bool,
}

#[derive(Default)]
pub(crate) struct Plan<H: HashKind> {
    names: Vec<u8>,
    claimed: HashSet<Vec<u8>>,
    pending: Vec<(Candidate<H>, bool)>,
    tags: Vec<Candidate<H>>,
    // Only inferred deletions depend on continued absence of a local name.
    absent: Vec<Absence>,
    // Hooks and status show the submitted name. Branch setup follows its target.
    pub symbolic: HashMap<Vec<u8>, Vec<u8>>,
    pub rows: Vec<Candidate<H>>,
    pub errors: Vec<String>,
}

// A custom receiver cannot advertise in preflight. Keep the resolved operands
// in argument order and the local candidates for advertisement-dependent rows.
pub(crate) struct LocalSelection<H: HashKind> {
    pub(crate) tracking: HashMap<Vec<u8>, Id<H>>,
    pub(crate) integrated: HashSet<Vec<u8>>,
    singles: Vec<(Vec<u8>, Id<H>)>,
    implicit: HashMap<Vec<u8>, Id<H>>,
}

impl<H: HashKind> LocalSelection<H> {
    // Called before exclusions: explicit expansions still occupy the first
    // slots. A failed expansion already prevents publication of the plan.
    pub(crate) fn changed(&self, plan: &Plan<H>, patterns: &Patterns<'_>) -> Result<HashSet<Vec<u8>>> {
        let mut changed = HashSet::new();
        for (index, row) in plan.rows.iter().enumerate() {
            let source = plan.name(&row.source)?;
            let dest = plan.name(&row.dest)?;
            let same = if let Some((name, id)) = self.singles.get(index) {
                name == source && *id == row.id
            } else {
                row.id.is_null() || self.implicit.get(source) == Some(&row.id)
            };
            if !same {
                changed.insert(dest.to_vec());
            }
        }
        // A removed wildcard source must not become a prune command.
        let mut mapped = Vec::new();
        for guard in &plan.absent {
            let dest = plan.name(&guard.dest)?;
            if self.implicit.contains_key(&guard.source) && guard.blocks(patterns, dest, &mut mapped)? {
                changed.insert(dest.to_vec());
            }
        }
        Ok(changed)
    }
}

impl Absence {
    fn blocks(&self, patterns: &Patterns<'_>, dest: &[u8], mapped: &mut Vec<u8>) -> Result<bool> {
        Ok(self.required || !patterns.routed_elsewhere(&self.source, dest, mapped)?)
    }
}

fn presence<'a, H: HashKind>(refs: &dyn RefStore<H>, sources: impl Iterator<Item = &'a [u8]>) -> Result<Vec<bool>> {
    let names = sources.map(RefName::qualified).collect::<Result<Vec<_>>>()?;
    let present = refs.present(&names)?;
    if present.len() != names.len() {
        return Err(Error::invalid("incomplete local ref presence check"));
    }
    Ok(present)
}

impl<H: HashKind> Plan<H> {
    pub(crate) fn name(&self, range: &Range<usize>) -> Result<&[u8]> {
        self.names.get(range.clone()).ok_or_else(|| Error::invalid("invalid push name"))
    }

    fn candidate(&mut self, src: &[u8], dst: &[u8], id: Id<H>, force: bool) -> Result<Candidate<H>> {
        RefName::qualified(dst)?;
        let start = self.names.len();
        self.names.extend_from_slice(src);
        let source = start..self.names.len();
        let dest = if src == dst {
            source.clone()
        } else {
            self.names.extend_from_slice(dst);
            source.end..self.names.len()
        };
        Ok(Candidate { source, dest, id, force, peerless: false })
    }

    fn add(&mut self, src: &[u8], dst: &[u8], id: Id<H>, force: bool) -> Result<()> {
        let row = self.candidate(src, dst, id, force)?;
        self.rows.push(row);
        Ok(())
    }
}

// Source-only operands query configured mappings in declaration order. A
// source without a destination participates in exclusion, not forwarding.
#[derive(Default)]
pub(crate) struct Operands<'a> {
    wildcards: Vec<Spec<'a>>,
    exact: HashMap<&'a [u8], (usize, Spec<'a>)>,
    rules: Patterns<'a>,
    direct: HashSet<&'a [u8]>,
}

impl<'a> Operands<'a> {
    pub(crate) fn parse<H: HashKind>(configured: &[&'a [u8]]) -> Result<Self> {
        let mut result = Self::default();
        let negatives = configured.iter().any(|raw| raw.starts_with(b"^"));
        for &raw in configured {
            let value = raw.strip_prefix(b"+").unwrap_or(raw);
            if value == b":" {
                result.rules.parse::<H>(raw)?;
                continue;
            }
            let Some(at) = value.iter().rposition(|&b| b == b':') else {
                if negatives && !result.rules.parse::<H>(raw)? {
                    result.direct.insert(value);
                }
                continue;
            };
            let source = &value[..at];
            if source.contains(&b'*') {
                let spec = Spec::fetch(raw)?;
                result.wildcards.push(spec);
                if negatives {
                    result.rules.maps.push(spec);
                }
            } else if source.starts_with(b"refs/") {
                // Exact names need only compete with wildcards declared before them.
                let spec = Spec {
                    source,
                    destination: Some(&value[at + 1..]),
                    mode: if raw == value { Mode::Normal } else { Mode::Force },
                };
                result.exact.entry(source).or_insert((result.wildcards.len(), spec));
            }
        }
        Ok(result)
    }

    // refspec_find_negative_match checks the inverses of *all* positive rules,
    // not just the first forward mapping or its final destination.
    fn excluded(&self, name: &[u8]) -> Result<bool> {
        if (self.direct.contains(name) || self.exact.contains_key(name) || self.rules.matching.is_some())
            && self.rules.excluded(name)
        {
            return Ok(true);
        }
        let mut source = Vec::new();
        for &spec in &self.rules.maps {
            let reverse = inverse(spec)?;
            if reverse.matches(name) {
                source.clear();
                reverse.expand_pattern(name, &mut source)?;
                if self.rules.excluded(&source) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn lookup(&self, name: &[u8]) -> Result<Option<Spec<'a>>> {
        if self.excluded(name)? {
            return Ok(None);
        }
        let exact = self.exact.get(name);
        let limit = exact.map_or(self.wildcards.len(), |&(index, _)| index);
        Ok(self.wildcards[..limit]
            .iter()
            .copied()
            .find(|spec| spec.matches(name))
            .or_else(|| exact.map(|&(_, spec)| spec)))
    }

    pub(crate) fn remap<H: HashKind>(
        &self,
        input: &Source<'_, H>,
        ctx: &Context<'_>,
        child: Option<&mut Vec<u8>>,
    ) -> Result<Option<(Vec<u8>, bool)>> {
        let name = input.full.as_deref().unwrap_or(input.src);
        if !input.named || !name.starts_with(b"refs/") {
            return Ok(None);
        }
        if let Some(spec) = self.lookup(name)? {
            let mut destination = Vec::new();
            spec.expand_pattern(name, &mut destination)?;
            RefName::new(&destination)?;
            let force = spec.mode == Mode::Force;
            if let Some(child) = child {
                // Propagate the literal mapping before each peer resolves its destination.
                let prefix = if force { b"+".as_slice() } else { b"" };
                *child = [prefix, name, b":", &destination].concat();
            }
            return Ok(Some((destination, force)));
        }
        if matches!(ctx.repo.config.get("push.default"), Some(b"upstream" | b"tracking"))
            && let Some(branch) = name.strip_prefix(b"refs/heads/")
            // Git remote.c:set_merge discards merge entries without a remote.
            && ctx.repo.config.branch_values(branch, b".remote").next().is_some()
        {
            let mut targets = ctx.repo.config.branch_values(branch, b".merge").flatten();
            if let Some(target) = targets.next()
                && targets.next().is_none()
            {
                RefName::qualified(target)?;
                if let Some(child) = child {
                    // Unlike a configured mapping, upstream keeps the operand's spelling.
                    child.push(b':');
                    child.extend_from_slice(target);
                }
                return Ok(Some((target.to_vec(), false)));
            }
        }
        Ok(None)
    }
}

impl<H: HashKind> Plan<H> {
    pub(crate) fn mirror(
        &mut self,
        refs: &dyn RefStore<H>,
        remote: &HashMap<&[u8], Id<H>>,
        configured: Option<&Patterns<'_>>,
        prune: bool,
    ) -> Result<()> {
        let mut stale: std::collections::BTreeSet<_> = remote
            .keys()
            .copied()
            .filter(|name| name.starts_with(b"refs/") && !configured.is_some_and(|p| p.excluded(name)))
            .collect();
        for row in &self.rows {
            stale.remove(self.name(&row.dest)?);
        }
        self.deletions(refs, stale, configured, true, prune)
    }

    fn deletions<'a>(
        &mut self,
        refs: &dyn RefStore<H>,
        remaining: impl IntoIterator<Item = &'a [u8]>,
        patterns: Option<&Patterns<'_>>,
        mirror: bool,
        prune: bool,
    ) -> Result<()> {
        let mut sources = Vec::new();
        let mut groups = Vec::new();
        for dest in remaining {
            let start = sources.len();
            let first_outside = if let Some(patterns) = patterns {
                patterns.reverse_sources(dest, &mut sources)?
            } else if local_head(dest) {
                sources.push(dest.to_vec());
                false
            } else {
                true
            };
            if mirror || first_outside || sources.len() > start {
                groups.push((dest, start..sources.len(), first_outside));
            }
        }
        let present = presence(refs, sources.iter().map(Vec::as_slice))?;
        let mut mapped = Vec::new();
        'destination: for (dest, range, first_outside) in groups {
            // Only the first reverse match supplies a prune peer. Any effective source
            // could have supplied an update instead, including a later matching ':'.
            let peer = prune && (first_outside || present[range.clone()].first() == Some(&false));
            if !mirror && !peer {
                continue;
            }
            for i in range.clone().filter(|&i| present[i]) {
                if let Some(patterns) = patterns
                    && patterns.routed_elsewhere(&sources[i], dest, &mut mapped)?
                {
                    continue;
                }
                if mirror {
                    return Err(Error::invalid("local ref changed during mirror push"));
                }
                continue 'destination;
            }
            let mut row = self.candidate(b"", dest, Id::null(), false)?;
            row.peerless = !peer;
            for (offset, i) in range.enumerate() {
                if !present[i] {
                    self.absent.push(Absence {
                        dest: row.dest.clone(),
                        source: std::mem::take(&mut sources[i]),
                        required: patterns.is_none() || !mirror && !first_outside && offset == 0,
                    });
                }
            }
            self.rows.push(row);
        }
        Ok(())
    }

    pub(crate) fn verify_deletions(
        &self,
        refs: &dyn RefStore<H>,
        changes: &[fori_net::session::push::Update<'_, H>],
        patterns: &Patterns<'_>,
    ) -> Result<()> {
        if self.absent.is_empty() {
            return Ok(());
        }
        // Exclusions and local rejections must not veto unrelated updates.
        let deleting: HashSet<_> = changes.iter().filter(|c| c.new.is_null()).map(|c| c.name).collect();
        let checks = self.absent.iter().filter(|guard| deleting.contains(&self.names[guard.dest.clone()]));
        let present = presence(refs, checks.clone().map(|guard| guard.source.as_slice()))?;
        let mut mapped = Vec::new();
        for (guard, exists) in checks.zip(present) {
            if exists && guard.blocks(patterns, self.name(&guard.dest)?, &mut mapped)? {
                return Err(Error::invalid("local ref appeared before implicit push deletion"));
            }
        }
        Ok(())
    }

    pub(crate) fn follow_tags(
        &mut self,
        store: &ObjectStore<H>,
        history: &mut History<'_, H>,
        remote: &HashMap<&[u8], Id<H>>,
    ) -> Result<()> {
        if self.tags.is_empty() {
            return Ok(());
        }
        // remote.c:add_missing_tags keeps the advertised tip for a deletion,
        // but even a deletion of an absent tag reserves its destination.
        let candidates = std::mem::take(&mut self.tags);
        let mut tips = remote.clone();
        for row in &self.rows {
            let name = self.name(&row.dest)?;
            if row.id.is_null() {
                tips.entry(name).or_insert(row.id);
            } else {
                tips.insert(name, row.id);
            }
        }
        let mut buf = Vec::new();
        let mut peeled = HashMap::new();
        let mut tags = Vec::new();
        for row in candidates {
            if tips.contains_key(self.name(&row.dest)?) {
                continue;
            }
            let commit = match peeled.entry(row.id) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    *entry.insert(optional_commit(store, row.id, &mut buf, false)?)
                }
            };
            // A lightweight tag already names the commit itself.
            if let Some(target) = commit
                && target != row.id
            {
                tags.push((row, target));
            }
        }
        if tags.is_empty() {
            return Ok(());
        }
        let mut roots = Vec::new();
        let mut unique = HashSet::new();
        for id in tips.into_values() {
            if !id.is_null()
                && unique.insert(id)
                && let Some(commit) = optional_commit(store, id, &mut buf, false)?
            {
                roots.push(commit);
            }
        }
        let stop = match tags.as_slice() {
            [(_, target)] => Some(history.position(*target)?),
            _ => None,
        };
        let seen = history.ancestors(&roots, stop)?;
        for (row, commit) in tags {
            if seen.contains(&history.position(commit)?) {
                self.rows.push(row);
            }
        }
        Ok(())
    }

    pub(crate) fn source<'a>(
        &mut self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        raw: &'a [u8],
    ) -> Result<Option<Source<'a, H>>> {
        let value = raw.strip_prefix(b"+").unwrap_or(raw);
        // The source revision may itself contain a colon (HEAD:path).
        let (src, dst) = match value.iter().rposition(|&c| c == b':') {
            Some(at) => (&value[..at], Some(&value[at + 1..])),
            None => (value, None),
        };
        let src = if src == b"@" { b"HEAD" } else { src };
        let mut source = Source { named: src == b"HEAD", src, dst, full: None, id: Id::null(), force: value != raw };
        if src.is_empty() {
            return Ok(Some(source));
        }
        match local_match(refs, src)? {
            Match::One(name, (id, terminal)) => {
                if name != terminal {
                    self.symbolic.insert(name.clone(), terminal);
                }
                source.named = true;
                source.full = Some(name);
                source.id = id;
            }
            Match::Ambiguous => {
                self.errors.push(format!("src refspec {} matches more than one", String::from_utf8_lossy(src)));
                return Ok(None);
            }
            Match::None => match revision::resolve::<H>(ctx, src) {
                Ok(revision) => {
                    source.id = revision.id;
                    source.full = revision.name.map(|terminal| {
                        if src == b"HEAD" && terminal != src {
                            self.symbolic.insert(src.to_vec(), terminal);
                            src.to_vec()
                        } else {
                            terminal
                        }
                    });
                }
                Err(err) if matches!(err.reason(), fori_core::Reason::Invalid(_)) => {
                    self.errors.push(format!("src refspec {} does not match any", String::from_utf8_lossy(src)));
                    return Ok(None);
                }
                Err(err) => return Err(err),
            },
        }
        Ok(Some(source))
    }

    // Save only selected local rows. Matching ':' and explicit destination
    // precedence need the advertisement, not another scan of the local refs.
    pub(crate) fn select(
        &mut self,
        refs: &dyn RefStore<H>,
        patterns: &Patterns<'_>,
        mirror: bool,
        follow_tags: bool,
    ) -> Result<()> {
        let mapped_refs = mirror || !patterns.maps.is_empty() || patterns.matching.is_some();
        if !mapped_refs && !follow_tags {
            return Ok(());
        }
        let prefix = if mapped_refs { b"refs/".as_slice() } else { b"refs/tags/" };
        let mut mapped = Vec::new();
        crate::ranges::ref_pages(refs, prefix, |page| {
            for row in page.rows() {
                if !local_head(row.name) {
                    continue;
                }
                // Keep the original tag object, not a peeled ID or a name to
                // look up after a receiver or another writer has moved it.
                if follow_tags && row.name.starts_with(b"refs/tags/") {
                    let tag = self.candidate(row.name, row.name, row.id, false)?;
                    self.tags.push(tag);
                }
                if mirror {
                    self.add(row.name, row.name, row.id, false)?;
                } else if let Some((mode, matching)) = patterns.mapping(row.name, &mut mapped)? {
                    let candidate = self.candidate(row.name, &mapped, row.id, mode == Mode::Force)?;
                    self.pending.push((candidate, matching));
                }
            }
            Ok(())
        })
    }

    pub(crate) fn local_selection(
        &self,
        sources: &[(Source<'_, H>, Option<usize>)],
        tracking: HashMap<Vec<u8>, Id<H>>,
        integrated: HashSet<Vec<u8>>,
    ) -> Result<LocalSelection<H>> {
        let singles = sources.iter().map(|(s, _)| (s.full.as_deref().unwrap_or(s.src).to_vec(), s.id)).collect();
        let mut implicit = HashMap::new();
        for row in self.pending.iter().map(|(row, _)| row).chain(&self.tags).chain(&self.rows) {
            implicit.insert(self.name(&row.source)?.to_vec(), row.id);
        }
        Ok(LocalSelection { tracking, integrated, singles, implicit })
    }

    pub(crate) fn patterns(
        &mut self,
        refs: &dyn RefStore<H>,
        remote: &HashMap<&[u8], Id<H>>,
        patterns: &Patterns<'_>,
        prune: bool,
    ) -> Result<()> {
        let mut claimed = std::mem::take(&mut self.claimed);
        for (row, matching) in std::mem::take(&mut self.pending) {
            let dst = self.name(&row.dest)?;
            if (!matching || remote.contains_key(dst)) && claimed.insert(dst.to_vec()) {
                self.rows.push(row);
            }
        }
        if prune && (!patterns.maps.is_empty() || patterns.matching.is_some()) {
            let mut remaining: Vec<_> = remote
                .keys()
                .copied()
                .filter(|&name| name.starts_with(b"refs/") && !claimed.contains(name) && !patterns.excluded(name))
                .collect();
            remaining.sort_unstable();
            self.deletions(refs, remaining, Some(patterns), false, true)?;
        }
        Ok(())
    }

    pub(crate) fn exclude(&mut self, patterns: &Patterns<'_>) {
        self.rows.retain(|row| !patterns.excluded(&self.names[row.dest.clone()]));
    }

    pub(crate) fn expand(
        &mut self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        remote: &HashMap<&[u8], Id<H>>,
        input: Source<'_, H>,
        mapped: Option<(Vec<u8>, bool)>,
    ) -> Result<()> {
        let Source { src, dst, full, id, force, .. } = input;
        let source = full.as_deref().unwrap_or(src);
        let terminal = self.symbolic.get(source);
        let base = terminal.map_or(source, Vec::as_slice);
        // Guessing a destination still needs a live branch or tag. Never
        // substitute its current object or follow a changed symbolic target.
        let live = || -> Result<bool> {
            if full.is_none() {
                return Ok(false);
            }
            let resolved = refs.resolve(RefName::new(source)?)?;
            Ok(resolved.id.is_some() && resolved.name == base)
        };
        if dst.is_none() && (!live()? || terminal.is_some() && !base.starts_with(b"refs/heads/")) {
            return Err(Error::invalid(format!("{} cannot be resolved to branch", String::from_utf8_lossy(source))));
        }
        // A configured mapping for a single operand becomes an explicit
        // refspec: resolve its destination against the peer, not as a fetch.
        let dst = mapped.as_ref().map_or(dst.unwrap_or(base), |(name, _)| name.as_slice());
        let target = match ref_match(dst, |name| {
            Ok((remote.contains_key(name) || self.claimed.contains(name)).then_some(()))
        })? {
            Match::One(name, ()) => name,
            Match::Ambiguous => {
                self.errors.push(format!("dst refspec {} matches more than one", String::from_utf8_lossy(dst)));
                return Ok(());
            }
            Match::None if dst.starts_with(b"refs/") => dst.to_vec(),
            Match::None if src.is_empty() => {
                self.errors
                    .push(format!("unable to delete '{}': remote ref does not exist", String::from_utf8_lossy(dst)));
                return Ok(());
            }
            _ if base.starts_with(b"refs/tags/") && live()? => [b"refs/tags/", dst].concat(),
            _ if base.starts_with(b"refs/heads/") && live()? => [b"refs/heads/", dst].concat(),
            _ => {
                self.errors.push(unqualified(ctx, id, source, dst)?);
                return Ok(());
            }
        };
        let index = self.rows.len();
        self.add(source, &target, id, force || mapped.is_some_and(|(_, forced)| forced))?;
        // A later shorthand can name a destination introduced by this command.
        let name = &self.names[self.rows[index].dest.clone()];
        if !self.claimed.insert(name.to_vec()) {
            self.errors.push(format!("dst ref {} receives from more than one src", String::from_utf8_lossy(name)));
        }
        Ok(())
    }
}

pub(crate) fn advice(ctx: &Context<'_>, key: &str) -> Result<bool> {
    Ok(ctx.repo.config.boolean(key, true)?
        && std::env::var_os("GIT_ADVICE")
            .map(|s| fori_repo::config_boolean(Some(s.as_encoded_bytes())))
            .transpose()?
            .unwrap_or(true))
}

pub(crate) enum ColourError<'a> {
    Invalid(&'a [u8]),
    Missing(&'static str),
    Fatal(Error),
}

impl ColourError<'_> {
    pub(crate) fn fatal(self, ctx: &Context<'_>) -> Error {
        match self {
            Self::Fatal(error) => error,
            Self::Invalid(_) => Error::invalid("invalid color value"),
            Self::Missing(key) => {
                let config = &ctx.repo.config;
                let base = ctx.repo.layout.config_base(&ctx.cwd);
                if let Some((i, entry)) = config.entries().enumerate().filter(|(_, e)| e.1 == key.as_bytes()).last()
                    && let Err(error) = crate::validate_colour_slot(config, base, i, entry)
                {
                    return error;
                }
                Error::invalid(format!("missing value for '{key}'"))
            }
        }
    }
}

pub(crate) fn transport_colour<'a>(
    ctx: &'a Context<'_>,
) -> std::result::Result<crate::colour::Palette, ColourError<'a>> {
    // Unlike color.push, transport reads the final string, not every declaration.
    let config = &ctx.repo.config;
    let setting = config.raw("color.transport");
    if let Some(value) = setting {
        if value.is_none() {
            return Err(ColourError::Missing("color.transport"));
        }
        crate::validate_colour_bool(b"color.transport", value).map_err(ColourError::Fatal)?;
    }
    let keys = [("reset", "color.transport.reset"), ("rejected", "color.transport.rejected")];
    crate::colour::Palette::stderr(config, setting, keys, true).map_err(|error| {
        // Recover the offending bytes only on a failed lookup, in transport order.
        for (_, key) in keys {
            match config.raw(key) {
                Some(None) => return ColourError::Missing(key),
                Some(Some(raw)) if crate::colour::parse(raw).is_err() => return ColourError::Invalid(raw),
                _ => (),
            }
        }
        ColourError::Fatal(error)
    })
}

pub(crate) fn hints(palette: &crate::colour::Palette, message: &str) -> String {
    let colour = String::from_utf8_lossy(palette.slot("hint", b"\x1b[33m"));
    let reset = String::from_utf8_lossy(palette.slot("reset", palette.reset()));
    message.lines().map(|line| format!("{colour}{line}{reset}")).collect::<Vec<_>>().join("\n")
}

// Keep this in the ordinary rejection list so a bad destination cancels the entire send.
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
    if advice(ctx, "advice.pushunqualifiedrefname")? {
        let (kind, action, prefix) = match ctx.objects::<H>()?.reader().header(&id)?.0 {
            ObjectKind::Commit => ("commit", "create a new branch", "heads"),
            ObjectKind::Tag => ("tag", "create a new tag", "tags"),
            ObjectKind::Tree => ("tree", "tag a new tree", "tags"),
            ObjectKind::Blob => ("blob", "tag a new blob", "tags"),
        };
        text.push('\n');
        text.push_str(&hints(
            &crate::colour::Palette::advice(&ctx.repo.config, false)?,
            &format!(
                "hint: The <src> part of the refspec is a {kind} object.\n\
             hint: Did you mean to {action} by pushing to\n\
             hint: '{src}:refs/{prefix}/{dst}'?"
            ),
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

#[derive(Clone)]
enum Lease<H: HashKind> {
    Tracking,
    Exact(Id<H>),
}

#[derive(Clone, Default)]
pub(crate) struct Leases<'a, H: HashKind> {
    all: bool,
    named: HashMap<&'a [u8], (usize, Lease<H>)>,
}

impl<'a, H: HashKind> Leases<'a, H> {
    // Resolve explicit expectations once, before any receiver or hook can move a local ref.
    pub(crate) fn add(&mut self, ctx: &Context<'_>, arg: Option<&'a [u8]>) -> Result<bool> {
        let Some(raw) = arg else {
            self.all = true;
            return Ok(true);
        };
        let mut fields = raw.splitn(2, |b| *b == b':');
        let name = fields.next().unwrap_or_default();
        if RefName::new(name).is_err() {
            eprintln!("error: '{}' is not a valid refname", String::from_utf8_lossy(name));
            return Ok(false);
        }
        let expected = match fields.next() {
            None => Lease::Tracking,
            Some(b"") => Lease::Exact(Id::null()),
            Some(value) => Lease::Exact(match Id::from_hex(value) {
                Some(id) => id,
                None => match revision::resolve(ctx, value) {
                    Ok(rev) => rev.id,
                    Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_) | fori_core::Reason::Missing(_)) => {
                        eprintln!("error: cannot parse expected object name '{}'", String::from_utf8_lossy(value));
                        return Ok(false);
                    }
                    Err(e) => return Err(e),
                },
            }),
        };
        let order = self.named.len();
        self.named.entry(name).or_insert((order, expected));
        Ok(true)
    }

    pub(crate) fn uses_tracking(&self) -> bool {
        self.all || self.named.values().any(|(_, lease)| matches!(lease, Lease::Tracking))
    }

    fn selected(&self, name: &[u8]) -> Option<&Lease<H>> {
        // Invert the ref expansion rules: the first CLI match wins, not the most specific.
        revision::REF_RULES
            .iter()
            .filter_map(|&(prefix, suffix)| self.named.get(name.strip_prefix(prefix)?.strip_suffix(suffix)?))
            .min_by_key(|(order, _)| *order)
            .map(|(_, lease)| lease)
            .or(self.all.then_some(&Lease::Tracking))
    }

    pub(crate) fn tracks(&self, name: &[u8]) -> bool {
        matches!(self.selected(name), Some(Lease::Tracking))
    }

    // Until the advertisement arrives, a named lease can cover any of its
    // ref expansions. A blanket lease can only have evidence in existing logs.
    pub(crate) fn integration_candidates(&self, refs: &dyn RefStore<H>) -> Result<Vec<Vec<u8>>> {
        let mut names = if self.all {
            refs.reflog_names()?
        } else {
            let mut names = Vec::new();
            #[expect(clippy::iter_over_hash_type)] // Expanded names are sorted before use.
            for (&name, (_, lease)) in &self.named {
                if matches!(lease, Lease::Tracking) {
                    names.extend(revision::REF_RULES.iter().map(|&(prefix, suffix)| [prefix, name, suffix].concat()));
                }
            }
            names.sort_unstable();
            names.dedup();
            names
        };
        names.retain(|name| name.starts_with(b"refs/") && self.tracks(name));
        Ok(names)
    }

    pub(crate) fn expected<'r>(
        &self,
        observed: &HashMap<Vec<u8>, Id<H>>,
        name: &[u8],
        tracking: Option<RefName<'r>>,
    ) -> (Option<Id<H>>, Option<RefName<'r>>) {
        match self.selected(name) {
            Some(Lease::Exact(id)) => (Some(*id), None),
            None => (None, None),
            Some(Lease::Tracking) => {
                // A fetch during discovery must not grant permission to overwrite its new tip.
                let initial = tracking.and_then(|local| observed.get(local.as_bytes()).copied());
                (Some(initial.unwrap_or_else(Id::null)), tracking)
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/transfer/deletions.rs"]
mod deletions;

#[test]
fn tracking_lease_pins_tip_or_absence_but_not_explicit_expectations() -> Result<()> {
    let tip = Id::<fori_core::Sha1>::parse(b"1111111111111111111111111111111111111111")?;
    let local = RefName::qualified(b"refs/remotes/origin/main")?;
    let name = b"refs/heads/main";
    let snapshot = HashMap::from([(local.as_bytes().to_vec(), tip)]);
    for leases in [
        Leases { all: true, ..Default::default() },
        Leases { all: false, named: HashMap::from([(b"main".as_slice(), (0, Lease::Tracking))]) },
    ] {
        assert!(leases.uses_tracking());
        assert_eq!(leases.expected(&snapshot, name, Some(local)), (Some(tip), Some(local)));
        assert_eq!(leases.expected(&HashMap::new(), name, Some(local)), (Some(Id::null()), Some(local)));
    }
    let exact = Leases { all: false, named: HashMap::from([(b"main".as_slice(), (0, Lease::Exact(Id::null())))]) };
    assert!(!exact.uses_tracking());
    assert_eq!(exact.expected(&snapshot, name, Some(local)), (Some(Id::null()), None));
    let mut mixed = Leases { all: true, ..exact };
    mixed.named.insert(name, (1, Lease::Tracking));
    assert!(!mixed.tracks(name));
    assert_eq!(mixed.expected(&snapshot, name, Some(local)), (Some(Id::null()), None));
    assert!(mixed.tracks(b"refs/heads/other"));
    Ok(())
}

// Missing optional evidence cannot justify a lease or an implicit tag.
// Required updates still go through the normal object and pack checks.
fn optional_commit<H: HashKind>(
    store: &ObjectStore<H>,
    id: Id<H>,
    buf: &mut Vec<u8>,
    diagnose: bool,
) -> Result<Option<Id<H>>> {
    match fori_history::peel(store, id, fori_history::Peel::Tags, buf) {
        Ok((tip, ObjectKind::Commit)) => Ok(Some(tip)),
        Ok((_, kind)) => {
            // lookup_commit_reference reports the original ID but the peeled type.
            if diagnose {
                eprintln!("error: object {id} is a {}, not a commit", kind.name());
            }
            Ok(None)
        }
        Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// remote.c:is_reachable_in_reflog. Check a tracking lease against local
/// history through the first entry predating the remote-tracking update.
pub(crate) fn includes<H: HashKind>(
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    history: Option<&mut History<'_, H>>,
    name: &[u8],
    tracking: RefName<'_>,
    old: Id<H>,
    diagnose: bool,
) -> Result<bool> {
    let mut scratch = Vec::new();
    let Some(remote) = optional_commit(store, old, &mut scratch, diagnose)? else { return Ok(false) };
    let local = RefName::qualified(name)?;
    if !refs.reflog_exists(local)? {
        return Ok(false);
    }
    let since = if refs.reflog_exists(tracking)? {
        refs.reflog(tracking)?.entries().next_back().map_or(0, |e| e.timestamp)
    } else {
        0
    };
    let mut tips = Vec::new();
    for entry in refs.reflog(local)?.entries().rev() {
        // Only a direct OID match ends the scan. A tag pointing at the
        // commit contributes ancestry but does not hide earlier diagnostics.
        if entry.new == remote {
            return Ok(true);
        }
        if !entry.new.is_null()
            && let Some(tip) = optional_commit(store, entry.new, &mut scratch, diagnose)?
            && history.is_some()
        {
            tips.push(tip);
        }
        if entry.timestamp < since {
            break;
        }
    }
    // Unselected refs need the diagnostics, not a reachability walk.
    let Some(history) = history else { return Ok(false) };
    let target = history.position(remote)?;
    Ok(history.ancestors(&tips, Some(target))?.contains(&target))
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
    } else {
        let mut scratch = Vec::new();
        if let Some(base) = crate::ranges::peel(store, old, &mut scratch)?
            && let Some(tip) = crate::ranges::peel(store, new, &mut scratch)?
        {
            if history.is_ancestor(base, tip)? {
                return Ok(Decision::Advance);
            }
            b"non-fast-forward"
        } else {
            b"needs force"
        }
    };
    Ok(if force || expected.is_some() { Decision::Force } else { Decision::Reject(reason) })
}
