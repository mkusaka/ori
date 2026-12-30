use super::Reader;
use crate::{
    output_error,
    transfer::refspec::{Mode, Spec},
};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{Query, RefName, RefPage, RefRow, RefStore};
use fori_repo::Config;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
};

#[derive(Clone)]
pub(crate) struct Tracking<'a> {
    pub branch: &'a [u8],
    pub owner: &'a [u8],
    pub(crate) remote: &'a [u8],
    pub(crate) merge: &'a [u8],
    pub(crate) target: Vec<u8>,
    local_fallback: bool,
    additional: Vec<&'a [u8]>,
    pub(crate) dangling: Vec<Vec<u8>>,
}

// Unlike a fetch, tracking lookup preserves shorthand destinations verbatim.
fn expand(spec: Spec<'_>, name: &[u8]) -> Option<Vec<u8>> {
    let dst = spec.destination?;
    if !spec.wildcard() {
        return (spec.source == name).then(|| dst.to_vec());
    }
    let mut source = spec.source.split(|&b| b == b'*');
    let middle = name.strip_prefix(source.next()?)?.strip_suffix(source.next()?)?;
    let mut parts = dst.split(|&b| b == b'*');
    Some([parts.next()?, middle, parts.next()?].concat())
}

#[derive(Default)]
pub(crate) struct FetchMap<'a> {
    reverse: bool,
    pub(super) matching: bool,
    exact: BTreeMap<&'a [u8], (usize, &'a [u8])>,
    sources: BTreeSet<&'a [u8]>,
    patterns: Vec<Spec<'a>>,
    excluded: BTreeSet<&'a [u8]>,
    negatives: Vec<Spec<'a>>,
}

impl<'a> FetchMap<'a> {
    pub(crate) fn new(reverse: bool) -> Self {
        Self { reverse, ..Self::default() }
    }

    pub(crate) fn add(&mut self, raw: Option<&'a [u8]>) -> Result<()> {
        let spec = Spec::fetch(raw.ok_or_else(|| Error::invalid("empty remote fetch refspec"))?)?;
        self.insert(spec);
        Ok(())
    }

    pub(super) fn insert(&mut self, spec: Spec<'a>) {
        match (spec.mode, spec.wildcard()) {
            (Mode::Exclude, true) => self.negatives.push(spec),
            (Mode::Exclude, false) => {
                self.excluded.insert(spec.source);
            }
            (_, true) => self.patterns.push(spec),
            (_, false) => {
                self.sources.insert(spec.source);
                if let Some(dst) = spec.destination {
                    let (from, to) = if self.reverse { (dst, spec.source) } else { (spec.source, dst) };
                    // Only patterns preceding this first exact mapping can outrank it.
                    self.exact.entry(from).or_insert((self.patterns.len(), to));
                }
            }
        }
    }

    pub(crate) fn lookup(&self, name: &[u8]) -> Option<Vec<u8>> {
        let reversed = |spec: Spec<'a>| Spec {
            source: spec.destination.unwrap_or(spec.source),
            destination: Some(spec.source),
            mode: spec.mode,
        };
        // refspec_find_negative_match checks exact sources and reverses wildcard
        // destinations before testing exclusions, regardless of config order.
        if !self.excluded.is_empty() || !self.negatives.is_empty() {
            let excluded = |src: &[u8]| self.excluded.contains(src) || self.negatives.iter().any(|s| s.matches(src));
            if (self.matching || self.sources.contains(name)) && excluded(name)
                || self.patterns.iter().any(|&s| expand(reversed(s), name).is_some_and(|src| excluded(&src)))
            {
                return None;
            }
        }
        let exact = self.exact.get(name);
        let limit = exact.map_or(self.patterns.len(), |&(n, _)| n);
        self.patterns
            .iter()
            .take(limit)
            .find_map(|&s| expand(if self.reverse { reversed(s) } else { s }, name))
            .or_else(|| exact.map(|&(_, dst)| dst.to_vec()))
    }
}

pub(crate) fn find<'a, 'cfg>(records: &'a [Tracking<'cfg>], branch: &[u8]) -> Option<&'a Tracking<'cfg>> {
    records.binary_search_by(|record| record.branch.cmp(branch)).ok().and_then(|i| records.get(i))
}

pub(crate) fn read(config: &Config) -> Result<Vec<Tracking<'_>>> {
    read_matching(config, None)
}

fn read_matching<'a>(config: &'a Config, only: Option<&[u8]>) -> Result<Vec<Tracking<'a>>> {
    let mut branches = BTreeMap::new();
    let mut additional = BTreeMap::<_, Vec<_>>::new();
    for (source, full, value) in config.entries() {
        let Some(key) = full.strip_prefix(b"branch.") else { continue };
        if let Some(name) = only
            && !key.strip_prefix(name).is_some_and(|suffix| matches!(suffix, b".remote" | b".merge"))
        {
            continue;
        }
        let required = || {
            value.ok_or_else(|| {
                let key = String::from_utf8_lossy(full);
                if source.scope == fori_repo::Scope::Command {
                    eprintln!("error: missing value for '{key}'");
                    return Error::invalid(format!("unable to parse '{key}' from command-line config"));
                }
                Error::invalid(format!("missing value for '{key}'"))
            })
        };
        if let Some(branch) = key.strip_suffix(b".remote") {
            branches.entry(branch).or_insert((None, None)).0 = Some(required()?);
        } else if let Some(branch) = key.strip_suffix(b".merge") {
            let merge = required()?;
            let first = &mut branches.entry(branch).or_insert((None, None)).1;
            if first.is_some() {
                additional.entry(branch).or_default().push(merge);
            } else {
                *first = Some(merge);
            }
        }
    }
    let mut fetch = BTreeMap::new();
    for &(remote, merge) in branches.values() {
        if let (Some(remote), Some(_)) = (remote, merge) {
            fetch.entry(remote).or_insert_with(FetchMap::default);
        }
    }
    for (remote, value) in config.remote_fields(b".fetch") {
        if let Some(specs) = fetch.get_mut(remote) {
            specs.add(value)?;
        }
    }
    let mut records = Vec::new();
    for (branch, pair) in branches {
        let (Some(remote), Some(merge)) = pair else { continue };
        // The local remote falls back to DWIM only when no fetch mapping applies.
        let mapping = |name: &[u8]| fetch.get(remote).and_then(|specs| specs.lookup(name));
        let mapped = mapping(merge);
        // set_merge consults every entry in order, but only the first supplies the upstream.
        let mut extra = additional.remove(branch).unwrap_or_default();
        extra.retain(|name| remote == b"." && !name.is_empty() && mapping(name).is_none());
        let local = remote == b"." && mapped.is_none();
        let shorthand = local && !merge.starts_with(b"refs/") && !merge.is_empty();
        let target = if shorthand && merge != b"HEAD" {
            [b"refs/heads/".as_slice(), merge].concat()
        } else if local {
            merge.to_vec()
        } else {
            mapped.unwrap_or_default()
        };
        records.push(Tracking {
            branch,
            owner: branch,
            remote,
            merge,
            target,
            local_fallback: local,
            additional: extra,
            dangling: Vec::new(),
        });
    }
    Ok(records)
}

// Git's set_merge disambiguates a local shorthand against all ref namespaces.
// Missing and ambiguous names retain the original spelling, not an assumed head.
pub(crate) fn local_target<H: HashKind>(config: &Config, store: &dyn RefStore<H>, merge: &[u8]) -> Result<Vec<u8>> {
    Ok(dwim_target(config, store, merge)?.unwrap_or_else(|| merge.to_vec()))
}

// Apply the writer's ASCII metadata exclusions to a read-only literal, never
// to the bytes used to look it up. Only the whole ref forbids @ or a trailing dot.
fn literal_component(first: &[u8]) -> bool {
    use unicode_normalization::UnicodeNormalization;
    let shape;
    let key = if first.is_ascii() {
        first
    } else {
        let Ok(text) = std::str::from_utf8(first) else { return false };
        // Ignore HFS-ignorable characters in reserved spellings. Mark other
        // non-ASCII characters so a symbol-only name is still a candidate.
        shape = text
            .nfkc()
            .filter_map(|c| {
                if c.is_ascii() {
                    Some(c as u8)
                } else {
                    (!fori_core::hfs_alias(c.encode_utf8(&mut [0; 4]).as_bytes(), b"")).then_some(b'+')
                }
            })
            .collect::<Vec<_>>();
        &shape
    };
    let stem = key.strip_suffix(b".").unwrap_or(key);
    stem == b"@"
        || !stem.eq_ignore_ascii_case(b"main-worktree") && RefName::new(stem).is_ok_and(RefName::is_branch_slot)
}

pub(crate) fn candidate(bytes: &[u8]) -> Option<RefName<'_>> {
    crate::revision::ref_candidate(bytes).or_else(|| {
        let name = RefName::new(bytes).ok()?;
        let first = bytes.split(|&b| b == b'/').next()?;
        literal_component(first).then_some(name)
    })
}

#[test]
fn literal_candidates_preserve_spelling_and_exclude_metadata() {
    for label in
        ["résumé", "re\u{301}sume\u{301}", "\u{1f332}", "area./base", "@/base", "\u{5730}\u{57df}/base", "A\u{200c}B"]
    {
        assert_eq!(candidate(label.as_bytes()).map(RefName::as_bytes), Some(label.as_bytes()));
    }
    for label in [
        "config",
        "config.é",
        "con\u{200c}fig",
        "conf\u{ff49}g",
        "pac\u{212a}ed-refs",
        "OBJECTS./base",
        "@",
        "area.",
        "work\u{feff}trees/id/base",
        "main-\u{200d}worktree/base",
        "ar\u{200e}ea.LOCK/base",
        "é/../base",
    ] {
        assert!(candidate(label.as_bytes()).is_none(), "{label}");
    }
    assert!(candidate(b"\xff/base").is_none());
}

pub(crate) fn dwim_target<H: HashKind>(
    config: &Config,
    store: &dyn RefStore<H>,
    merge: &[u8],
) -> Result<Option<Vec<u8>>> {
    expand_target(config, store, merge, Expansion::Strict)
}

#[derive(PartialEq)]
pub(crate) struct LocalTarget {
    pub name: Vec<u8>,
    pub dangling: Vec<Vec<u8>>,
}

impl LocalTarget {
    pub(crate) fn read<H: HashKind>(config: &Config, store: &dyn RefStore<H>, merge: &[u8]) -> Result<Self> {
        let mut dangling = Vec::new();
        let name =
            expand_target(config, store, merge, Expansion::Collect(&mut dangling))?.unwrap_or_else(|| merge.to_vec());
        Ok(Self { name, dangling })
    }
}

enum Expansion<'a> {
    Strict,
    Mark,
    Replay,
    Collect(&'a mut Vec<Vec<u8>>),
}

pub(crate) fn warn_dangling(key: &[u8]) {
    eprintln!("warning: ignoring dangling symref {}", String::from_utf8_lossy(key));
}

// Mark expansion diagnoses dangling links only on the initial pass.
fn expand_target<H: HashKind>(
    config: &Config,
    store: &dyn RefStore<H>,
    merge: &[u8],
    mut mode: Expansion<'_>,
) -> Result<Option<Vec<u8>>> {
    let warn = config.boolean("core.warnambiguousrefs", true)?;
    let mut found = None;
    let mut ambiguous = false;
    for &(prefix, suffix) in crate::revision::REF_RULES {
        let key = [prefix, merge, suffix].concat();
        let Some(name) = candidate(&key) else {
            // A lower-priority branch cannot prove a merge if the literal
            // could not be inspected. Keep the unsupported spelling instead.
            if prefix.is_empty() && !merge.is_ascii() {
                return Ok(None);
            }
            continue;
        };
        let strict = matches!(mode, Expansion::Strict);
        let mut dangling = || {
            if key != b"HEAD" {
                match &mut mode {
                    Expansion::Mark => warn_dangling(&key),
                    Expansion::Collect(names) => names.push(key.clone()),
                    _ => (),
                }
            }
        };
        let resolved = match store.resolve(name) {
            Ok(resolved) => resolved,
            Err(e)
                if !strict
                    && matches!(e.reason(), fori_core::Reason::Corrupt(msg) if msg == "too many symbolic reference levels") =>
            {
                dangling();
                continue;
            }
            Err(e) => return Err(e),
        };
        if resolved.id.is_some() {
            if found.replace(resolved.name).is_some() {
                if matches!(mode, Expansion::Strict | Expansion::Replay) {
                    return Ok(None);
                }
                ambiguous = true;
            }
            if !warn {
                break;
            }
        } else if resolved.name != key {
            dangling();
        }
    }
    Ok(if ambiguous { None } else { found })
}

// A missing or ambiguous shorthand is a display label, not a path to read inside the repository.
pub(crate) fn target_id<H: HashKind>(store: &dyn RefStore<H>, target: &[u8]) -> Result<Option<Id<H>>> {
    let Some(name) = candidate(target) else { return Ok(None) };
    Ok(store.resolve(name)?.id)
}

pub(crate) fn short_name<'a, H: HashKind>(refs: &dyn RefStore<H>, target: &'a [u8]) -> Result<&'a [u8]> {
    // Git tests ambiguity with refs_ref_exists, which requires a resolved ID.
    shorten(target, false, &mut Vec::new(), |name| match target_id(refs, name) {
        Ok(id) => Ok(id.is_some()),
        Err(error) if crate::refs::unresolved(&error) => Ok(false),
        Err(error) => Err(error),
    })
}

// Strict shortening also rejects lower-priority spellings of the candidate.
pub(super) fn shorten<'a>(
    target: &'a [u8],
    strict: bool,
    scratch: &mut Vec<u8>,
    mut exists: impl FnMut(&[u8]) -> Result<bool>,
) -> Result<&'a [u8]> {
    use crate::revision::REF_RULES;
    'rules: for (i, &(prefix, suffix)) in REF_RULES.iter().enumerate().skip(1).rev() {
        let Some(short) = target.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix)) else { continue };
        let rules = if strict { REF_RULES } else { &REF_RULES[..i] };
        for (j, &(before, after)) in rules.iter().enumerate() {
            if i == j {
                continue;
            }
            scratch.clear();
            scratch.extend_from_slice(before);
            scratch.extend_from_slice(short);
            scratch.extend_from_slice(after);
            if exists(scratch)? {
                continue 'rules;
            }
        }
        return Ok(short);
    }
    Ok(target)
}

pub(crate) fn branch_target<H: HashKind>(
    config: &Config,
    store: &dyn RefStore<H>,
    branch: &[u8],
) -> Result<Option<Vec<u8>>> {
    let Some(record) = read(config)?.into_iter().find(|t| t.branch == branch && !t.target.is_empty()) else {
        return Ok(None);
    };
    Ok(Some(if record.shorthand() { local_target(config, store, record.merge)? } else { record.target }))
}

impl Tracking<'_> {
    pub(crate) fn needs_lookup(&self) -> bool {
        self.local_fallback && !self.merge.is_empty()
    }

    pub(crate) fn shorthand(&self) -> bool {
        self.needs_lookup() && !self.merge.starts_with(b"refs/")
    }

    pub(crate) fn warn_once(&self, seen: &mut BTreeSet<Vec<u8>>) {
        if !self.dangling.is_empty() && seen.insert(self.owner.to_vec()) {
            for key in &self.dangling {
                warn_dangling(key);
            }
        }
    }

    pub(crate) fn warn_additional<H: HashKind>(&self, config: &Config, store: &dyn RefStore<H>) -> Result<()> {
        for merge in &self.additional {
            expand_target(config, store, merge, Expansion::Mark)?;
        }
        Ok(())
    }

    pub(crate) fn resolve_mark<H: HashKind>(
        &mut self,
        config: &Config,
        store: &dyn RefStore<H>,
        warn: bool,
    ) -> Result<()> {
        if self.needs_lookup() {
            let mode = if warn { Expansion::Mark } else { Expansion::Replay };
            self.target = expand_target(config, store, self.merge, mode)?.unwrap_or_else(|| self.merge.to_vec());
        }
        if warn {
            self.warn_additional(config, store)?;
        }
        Ok(())
    }
}

pub(crate) fn read_with<'a, H: HashKind>(config: &'a Config, store: &dyn RefStore<H>) -> Result<Vec<Tracking<'a>>> {
    resolve_local(config, store, None)
}

// A single branch query must not follow unrelated local shorthand chains.
pub(crate) fn read_for<'a, H: HashKind>(
    config: &'a Config,
    store: &dyn RefStore<H>,
    branch: &[u8],
    warn: bool,
) -> Result<Vec<Tracking<'a>>> {
    let mut records = read_matching(config, Some(branch))?;
    for record in &mut records {
        record.resolve_mark(config, store, warn)?;
    }
    Ok(records)
}

type Listed<'a, H> = (&'a [RefRow<'a, H>], &'a BTreeSet<&'a [u8]>);

// set_merge applies all DWIM rules even to refs/... unless a fetch mapping won.
// Reuse the listing's terminal names, or read the distinct candidates in one batch
// so a fork filter does not reopen packed-refs for every configured upstream.
pub(super) fn resolve_local<'a, H: HashKind>(
    config: &'a Config,
    store: &dyn RefStore<H>,
    listed: Option<Listed<'_, H>>,
) -> Result<Vec<Tracking<'a>>> {
    use crate::revision::REF_RULES;
    let mut records = read(config)?;
    let mut targets = BTreeMap::new();
    for record in &records {
        if record.needs_lookup() {
            targets.entry(record.merge).or_insert((None, Vec::new()));
        }
        for &merge in &record.additional {
            targets.entry(merge).or_default();
        }
    }
    if targets.is_empty() {
        return Ok(records);
    }
    let mut page = RefPage::default();
    let rows;
    let unresolved;
    let (names, dangling) = if let Some(listed) = listed {
        listed
    } else {
        let mut keys = BTreeSet::new();
        for &merge in targets.keys().filter(|merge| merge.starts_with(b"refs/")) {
            for &(prefix, suffix) in REF_RULES {
                keys.insert([prefix, merge, suffix].concat());
            }
        }
        let keys: Vec<_> = keys.iter().filter_map(|key| candidate(key)).collect();
        if !keys.is_empty() {
            store.read_batch(Query::Candidates(&keys), &mut page)?;
        }
        rows = page.display_rows().collect::<Vec<_>>();
        unresolved = page.dangling().collect();
        (rows.as_slice(), &unresolved)
    };
    let strict = config.boolean("core.warnambiguousrefs", true)?;
    let mut key = Vec::new();
    for (&merge, (target, warnings)) in &mut targets {
        if !merge.starts_with(b"refs/") {
            // A shorthand can also name a root ref outside the enumerated namespaces.
            *target = expand_target(config, store, merge, Expansion::Collect(warnings))?;
            continue;
        }
        let mut ambiguous = false;
        for &(prefix, suffix) in REF_RULES {
            key.clear();
            key.extend_from_slice(prefix);
            key.extend_from_slice(merge);
            key.extend_from_slice(suffix);
            let Ok(index) = names.binary_search_by(|r| r.name.cmp(&key)) else {
                if dangling.contains(key.as_slice()) {
                    warnings.push(key.clone());
                }
                continue;
            };
            if target.is_some() {
                ambiguous = true;
                continue;
            }
            let row = &names[index];
            *target = Some(row.symbolic.unwrap_or(row.name).to_vec());
            if !strict {
                break;
            }
        }
        if ambiguous {
            *target = None;
        }
    }
    for record in &mut records {
        if record.needs_lookup()
            && let Some((target, warnings)) = targets.get(record.merge)
        {
            record.dangling.clone_from(warnings);
            let target = target.as_deref().unwrap_or(record.merge);
            if record.target != target {
                record.target.clear();
                record.target.extend_from_slice(target);
            }
        }
        for &merge in &record.additional {
            if let Some((_, warnings)) = targets.get(merge) {
                record.dangling.extend_from_slice(warnings);
            }
        }
    }
    Ok(records)
}

// Git's branch_get("HEAD") uses the checkout's configuration even when
// the ref being listed or deleted is literally refs/heads/HEAD.
pub(crate) fn branches<'a, H: HashKind>(config: &'a Config, store: &dyn RefStore<H>) -> Result<Vec<Tracking<'a>>> {
    let mut rows = read_with(config, store)?;
    if !rows.is_empty() && store.read(RefName::new(b"refs/heads/HEAD")?)?.is_some() {
        let head = store.resolve(RefName::new(b"HEAD")?)?;
        let owner = head.name.strip_prefix(b"refs/heads/").and_then(|b| find(&rows, b)).cloned();
        rows.retain(|row| row.branch != b"HEAD");
        if let Some(mut row) = owner {
            row.branch = b"HEAD";
            rows.insert(rows.partition_point(|r| r.branch < row.branch), row);
        }
    }
    Ok(rows)
}

pub(crate) fn write_counts(
    out: &mut Vec<u8>,
    counts: Option<fori_history::Counts>,
    short: bool,
    bracket: bool,
) -> Result<()> {
    let Some(fori_history::Counts { ahead: a, behind: b }) = counts else {
        if !short {
            out.extend_from_slice(if bracket { b"[gone]" } else { b"gone" });
        }
        return Ok(());
    };
    if short {
        out.extend_from_slice(match (a, b) {
            (0, 0) => b"=",
            (0, _) => b"<",
            (_, 0) => b">",
            _ => b"<>",
        });
    } else if a != 0 || b != 0 {
        if bracket {
            out.push(b'[');
        }
        if a != 0 {
            write!(out, "ahead {a}").map_err(output_error)?;
        }
        if a != 0 && b != 0 {
            out.extend_from_slice(b", ");
        }
        if b != 0 {
            write!(out, "behind {b}").map_err(output_error)?;
        }
        if bracket {
            out.push(b']');
        }
    }
    Ok(())
}

impl<H: HashKind> Reader<'_, H> {
    pub(super) fn tracking_field(
        &mut self,
        name: &[u8],
        tip: Id<H>,
        atom: super::Atom<'_>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let head;
        let (name, tip) = if name == b"refs/heads/HEAD" {
            head = self.store.resolve(RefName::new(b"HEAD")?)?;
            (head.name.as_slice(), head.id)
        } else {
            (name, Some(tip))
        };
        let Some(branch) = name.strip_prefix(b"refs/heads/") else { return Ok(()) };
        let arg = atom.arg;
        let upstream = find(self.tracking, branch);
        if let Some(t) = upstream {
            t.warn_once(&mut self.warned);
        }
        let upstream = upstream.filter(|t| !t.target.is_empty());
        let pushed;
        let target = if atom.key == b"push" {
            let push = match &mut self.push {
                Some(push) => push,
                None => self.push.insert(super::push::Push::read(&self.repo.config, &self.repo.layout)?),
            };
            let Some(value) = push.field(branch, name, upstream, arg)? else {
                // A remote selector still requests details when a later count wins.
                if atom.push_remote && matches!(arg, b"track" | b"track,nobracket") {
                    write_counts(out, None, false, arg == b"track")?;
                }
                return Ok(());
            };
            if matches!(arg, b"remotename" | b"remoteref") {
                out.extend_from_slice(&value);
                return Ok(());
            }
            pushed = value;
            &pushed
        } else {
            let Some(t) = upstream else { return Ok(()) };
            match arg {
                b"remotename" => return self.name(t.remote, b"", out),
                b"remoteref" => return self.name(t.merge, b"", out),
                _ => &t.target,
            }
        };
        match arg {
            _ if target.is_empty() => {}
            b"track" | b"track,nobracket" | b"trackshort" => {
                let short = arg == b"trackshort";
                let bracket = arg == b"track";
                let id = if target.starts_with(b"refs/") {
                    self.refs.binary_search_by(|r| r.name.cmp(target)).ok().map(|i| self.refs[i].id)
                } else {
                    target_id(self.store, target)?
                };
                let upstream =
                    id.map(|id| crate::ranges::peel(self.objects.store, id, &mut self.scratch)).transpose()?.flatten();
                let counts = if let Some((tip, upstream)) = tip.zip(upstream) {
                    let history = self.history.as_mut().ok_or_else(|| Error::invalid("missing tracking walk"))?;
                    Some(history.ahead_behind(tip, upstream)?)
                } else {
                    None
                };
                write_counts(out, counts, short, bracket)?;
            }
            _ => self.name(target, arg, out)?,
        }
        Ok(())
    }
}
