//! Protocol v2 is stateless between rounds: repeat common IDs, not every
//! unsuccessful offer. The history queue is local to this transfer.
use super::transport_error;
use fori_core::{Error, HashKind, Id, Result};
use fori_history::{History, Overrides, Position};
use fori_net::protocol::{BlobFilter, Depth};
use fori_net::session::{Pack, Progress, Session};
use fori_odb::ObjectStore;
use std::{
    cmp::Reverse,
    collections::{BTreeSet, BinaryHeap, HashMap, HashSet, hash_map::Entry},
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Algorithm {
    Consecutive,
    Skipping,
    Noop,
}

impl Algorithm {
    pub(crate) fn parse(ctx: &crate::Context<'_>) -> Result<Self> {
        let config = &ctx.repo.config;
        if let Some(value) = config.raw("fetch.negotiationalgorithm") {
            let value = value.ok_or_else(|| {
                let key = "fetch.negotiationalgorithm";
                let message = format!("missing value for '{key}'");
                if let Some(line) = config.line(key.as_bytes())
                    && let Some((source, _, _)) = config.entries().rfind(|(_, k, _)| *k == key.as_bytes())
                    && let Some(path) = &source.file
                {
                    let file = path.strip_prefix(&ctx.cwd).unwrap_or(path);
                    eprintln!("error: {message}");
                    return Error::invalid(format!(
                        "bad config variable '{key}' in file '{}' at line {line}",
                        file.display()
                    ));
                }
                Error::invalid(message)
            })?;
            if value.eq_ignore_ascii_case(b"consecutive") {
                return Ok(Self::Consecutive);
            }
            if value.eq_ignore_ascii_case(b"skipping") {
                return Ok(Self::Skipping);
            }
            if value.eq_ignore_ascii_case(b"noop") {
                return Ok(Self::Noop);
            }
            if !value.eq_ignore_ascii_case(b"default") {
                return Err(Error::invalid("unknown fetch negotiation algorithm"));
            }
        }
        Ok(if config.boolean("feature.experimental", false)? { Self::Skipping } else { Self::Consecutive })
    }
}

#[derive(Default, Clone, Copy)]
struct State {
    interval: u32,
    remaining: u32,
    sent: bool,
    common: bool,
    advertised: bool,
    ancestors_marked: bool,
    parsed: bool,
}

impl State {
    fn parent(self, consecutive: bool) -> Self {
        // Git negotiator/skipping.c increases the interval by half plus one.
        let (interval, remaining) = if consecutive {
            (0, 0)
        } else if self.remaining != 0 {
            (self.interval, self.remaining - 1)
        } else {
            let next = self.interval.saturating_add(self.interval / 2).saturating_add(1);
            (next, next)
        };
        Self { interval, remaining, ..Self::default() }
    }
}

#[derive(Default)]
struct Queue<H: HashKind> {
    parsed: HashSet<Id<H>>,
    order: BinaryHeap<(u64, Reverse<usize>, Position)>,
    seen: HashMap<Position, State>,
    pending: usize,
    consecutive: bool,
    marking: Vec<Position>,
    parents: Vec<Position>,
}

impl<H: HashKind> Queue<H> {
    fn enqueue(&mut self, history: &mut History<'_, H>, pos: Position, mut state: State, tip: bool) -> Result<bool> {
        // Ties follow insertion order, not discovery by a separate history walk.
        let order = self.seen.len();
        match self.seen.entry(pos) {
            Entry::Vacant(slot) => {
                // skipping.c queues newly discovered parents before parsing
                // their dates. Still check readability before offering them.
                let parsed = history.get(pos)?;
                state.parsed = tip || self.consecutive || self.parsed.contains(&parsed.id);
                let time = if state.parsed { parsed.time } else { 0 };
                self.pending += usize::from(!state.common);
                self.order.push((time, Reverse(order), pos));
                slot.insert(state);
            }
            Entry::Occupied(mut slot) => {
                if slot.get().sent {
                    return Ok(false);
                }
                if state.interval > slot.get().interval {
                    slot.get_mut().interval = state.interval;
                    slot.get_mut().remaining = state.remaining;
                }
            }
        }
        Ok(true)
    }
    fn parent(&mut self, history: &mut History<'_, H>, pos: Position, state: State) -> Result<bool> {
        match self.enqueue(history, pos, state, false) {
            // A missing hint is neither a have nor evidence of connectivity.
            Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                eprintln!("error: Could not read {}", history.id(pos)?);
                Ok(false)
            }
            result => result,
        }
    }

    fn next(&mut self, history: &mut History<'_, H>, known: Option<&Session<H>>) -> Result<Option<Id<H>>> {
        // Common entries advance the frontier only while offers remain.
        while self.pending != 0 {
            let Some((_, _, pos)) = self.order.pop() else { break };
            let state = self.seen.get_mut(&pos).ok_or_else(|| Error::invalid("unknown negotiation position"))?;
            state.sent = true;
            state.parsed = true;
            let state = *state;
            self.pending -= usize::from(!state.common);
            let next = state.parent(self.consecutive);
            let commit = history.get(pos)?;
            let id = commit.id;
            let stop = state.common || state.advertised || known.is_some_and(|session| session.advertised(&id));
            self.parents.extend(commit.parents.iter().rev());
            let mut queued = false;
            while let Some(parent) = self.parents.pop() {
                if !stop {
                    queued |= self.parent(history, parent, next)?;
                } else if self.consecutive {
                    // default.c:get_rev keeps an already queued parent
                    // eligible, marking only its ancestors in that case.
                    self.mark(history, parent, self.seen.contains_key(&parent))?;
                } else if self.parent(history, parent, State::default())? {
                    self.mark(history, parent, false)?;
                    queued = true;
                }
            }
            if !state.common && (state.remaining == 0 || !queued) {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }
    fn include(&mut self, history: &mut History<'_, H>, extra: &Offers<H>) -> Result<()> {
        // An unseen include must not suppress an independently restricted parent.
        for id in extra.iter() {
            let pos = history.position(id)?;
            if let Entry::Vacant(slot) = self.seen.entry(pos) {
                slot.insert(State { common: true, ..State::default() });
            } else {
                self.acknowledge(history, id)?;
            }
        }
        Ok(())
    }

    fn acknowledge(&mut self, history: &mut History<'_, H>, id: Id<H>) -> Result<()> {
        let pos = history.position(id)?;
        self.mark(history, pos, false)
    }

    fn mark(&mut self, history: &mut History<'_, H>, root: Position, ancestors_only: bool) -> Result<()> {
        self.marking.push(root);
        while let Some(pos) = self.marking.pop() {
            let Some(state) = self.seen.get_mut(&pos) else {
                // default.c queues the first unseen generation. Skipping
                // follows only seen edges until the common entry is popped.
                if self.consecutive {
                    self.parent(history, pos, State { common: true, ..State::default() })?;
                }
                continue;
            };
            if state.common {
                continue;
            }
            if !ancestors_only || pos != root {
                state.common = true;
                self.pending -= usize::from(!state.sent);
            }
            if state.parsed && !state.ancestors_marked {
                state.ancestors_marked = true;
                self.marking.extend_from_slice(history.get(pos)?.parents);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Offers<H: HashKind> {
    rows: HashMap<Id<H>, usize>,
    ids: Vec<Id<H>>,
    order: fori_odb::OidSetOrder,
}

impl<H: HashKind> Offers<H> {
    pub(super) fn insert(&mut self, id: Id<H>) -> Result<bool> {
        let next = self.ids.len();
        let row = *self.rows.entry(id).or_insert(next);
        // Even a duplicate ACK can resize Git's oidset before lookup.
        self.order = std::mem::take(&mut self.order)
            .insert(row, id.as_bytes())
            .ok_or_else(|| Error::invalid("negotiation object set exceeded placement limit"))?;
        if row == next {
            self.ids.push(id);
        }
        Ok(row == next)
    }

    pub(super) fn includes(ids: Vec<Id<H>>) -> Result<Self> {
        let mut set = Self::default();
        for id in ids {
            set.insert(id)?;
        }
        Ok(set)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = Id<H>> {
        self.order.rows().map(|row| self.ids[row])
    }

    pub(super) fn contains(&self, id: &Id<H>) -> bool {
        self.rows.contains_key(id)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub(super) fn fits_legacy_batch(&self) -> bool {
        // Git checks the first flush only after one walked commit.
        self.ids.len() < PIPE_SAFE
    }
}

#[test]
fn repeated_ack_at_capacity_reorders_unique_rows() -> Result<()> {
    use fori_core::Sha1;
    let id = |prefix: u32, suffix| {
        let mut bytes = [suffix; 20];
        bytes[..4].copy_from_slice(&prefix.to_ne_bytes());
        Id::<Sha1>::from_bytes(&bytes).expect("full ID")
    };
    let (a, b, c) = (id(2, 0), id(2, 1), id(3, 2));
    let mut common = Offers::includes(vec![a, b, c])?;
    assert_eq!(common.iter().collect::<Vec<_>>(), [c, a, b]);
    assert!(!common.insert(a)?);
    assert_eq!(common.iter().collect::<Vec<_>>(), [b, c, a]);
    let mut crowded = Offers::default();
    for i in 0..64 {
        assert!(crowded.insert(id(0, i))?);
    }
    assert!(crowded.insert(id(0, 64)).is_err());
    Ok(())
}

enum Probe<H: HashKind> {
    Unavailable(&'static str),
    Common(Offers<H>),
}

// A probe can stop when every restricted tip reaches an actual ACK. The
// negotiator's common marks also include unconfirmed offers and their parents.
#[derive(Default)]
struct Coverage {
    tips: Vec<Position>,
    reached: HashSet<Position>,
    children: HashMap<Position, Vec<Position>>,
}

impl Coverage {
    fn mark(&mut self, pos: Position) {
        if !self.reached.insert(pos) {
            return;
        }
        let Some(mut stack) = self.children.remove(&pos) else { return };
        while let Some(next) = stack.pop() {
            if self.reached.insert(next)
                && let Some(children) = self.children.remove(&next)
            {
                stack.extend(children);
            }
        }
    }

    fn complete<H: HashKind>(&mut self, history: &mut History<'_, H>) -> Result<bool> {
        // Explore each edge once. Retain the reverse links of unsuccessful
        // searches so a later ACK can cover those tips without another walk.
        let mut stack = Vec::new();
        while let Some(&tip) = self.tips.last() {
            if !self.reached.contains(&tip) {
                let Entry::Vacant(root) = self.children.entry(tip) else { return Ok(false) };
                root.insert(Vec::new());
                stack.extend(history.get(tip)?.parents.iter().rev().map(|&p| (p, tip)));
                while let Some((parent, child)) = stack.pop() {
                    if self.reached.contains(&child) {
                        continue;
                    }
                    if self.reached.contains(&parent) {
                        self.mark(child);
                        continue;
                    }
                    match self.children.entry(parent) {
                        Entry::Occupied(mut slot) => slot.get_mut().push(child),
                        Entry::Vacant(slot) => {
                            slot.insert(vec![child]);
                            stack.extend(history.get(parent)?.parents.iter().rev().map(|&p| (p, parent)));
                        }
                    }
                }
                if !self.reached.contains(&tip) {
                    return Ok(false);
                }
            }
            self.tips.pop();
        }
        Ok(true)
    }
}

#[test]
fn later_ack_covers_shared_history_but_not_a_shallow_tip() -> Result<()> {
    use fori_core::{ObjectKind, Sha1};
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let store = ObjectStore::<Sha1>::open(root.path(), &Default::default())?;
    let tree = store.write(ObjectKind::Tree, b"")?;
    let commit = |parent: Option<Id<Sha1>>, name: &str| {
        let edge = parent.map(|id| format!("parent {id}\n")).unwrap_or_default();
        let who = "A <a@example.invalid> 1700000000 +0000";
        let data = format!("tree {tree}\n{edge}author {who}\ncommitter {who}\n\n{name}\n");
        store.write(ObjectKind::Commit, data.as_bytes())
    };
    let base = commit(None, "base")?;
    let middle = commit(Some(base), "shared")?;
    let left = commit(Some(middle), "left")?;
    let right = commit(Some(middle), "right")?;
    let cut = commit(Some(middle), "cut")?;
    let mut overrides = fori_history::Overrides::default();
    overrides.shallow(cut);
    let mut history = History::new(&store, overrides);
    let mut coverage = Coverage::default();
    for id in [cut, left, right] {
        coverage.tips.push(history.position(id)?);
    }
    assert!(!coverage.complete(&mut history)?);
    coverage.mark(history.position(base)?);
    assert!(!coverage.complete(&mut history)?);
    assert_eq!(coverage.tips, [history.position(cut)?]);
    coverage.mark(history.position(cut)?);
    assert!(coverage.complete(&mut history)?);
    Ok(())
}

/// The probe has no wants, FETCH_HEAD, reference transaction or maintenance.
pub(crate) fn only<H: HashKind>(
    ctx: &crate::Context<'_>,
    tips: &[&[u8]],
    include: &[&[u8]],
    open: impl FnOnce() -> Result<super::source::Peer>,
) -> Result<Option<Vec<u8>>> {
    let _probe = fori_core::trace::region("fetch", "negotiate-only");
    let common = match probe_with::<H>(ctx, tips, include, &[], open)? {
        Probe::Common(ids) => ids,
        Probe::Unavailable(reason) => {
            eprintln!("warning: {reason}");
            return Ok(None);
        }
    };
    let mut output = Vec::new();
    for id in common.iter() {
        output.extend_from_slice(id.hex().as_bytes());
        output.push(b'\n');
    }
    Ok(Some(output))
}

pub(crate) fn resolve<'a, H: HashKind>(
    ctx: &crate::Context<'_>,
    store: &ObjectStore<H>,
    tips: impl Iterator<Item = &'a [u8]>,
    unconditional: bool,
) -> Result<Vec<Id<H>>> {
    let mut buf = Vec::new();
    let mut commits = Vec::new();
    for tip in tips {
        let mut add = |id| -> Result<()> {
            if unconditional {
                if store.header(&id)?.0 == fori_core::ObjectKind::Commit {
                    commits.push(id);
                } else {
                    eprintln!("error: Object {id} not a commit");
                }
            } else if let Some(commit) = crate::ranges::peel(store, id, &mut buf)? {
                commits.push(commit);
            }
            Ok(())
        };
        if !tip.iter().any(|c| matches!(c, b'*' | b'?' | b'[')) {
            // Missing names are ignored, but a resolved ID must exist locally.
            let id = match crate::revision::resolve::<H>(ctx, tip) {
                Ok(revision) => revision.id,
                Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => continue,
                Err(e) => return Err(e),
            };
            if !store.stored(&id)? {
                return Err(Error::invalid(format!("the object {} does not exist", String::from_utf8_lossy(tip))));
            }
            add(id)?;
            continue;
        }
        let refs = crate::effects::refs::store::<H>(ctx)?;
        let pattern = crate::ranges::groups::pattern(b"refs/", tip);
        let mut matched = false;
        refs.display_pages(b"refs/", &mut |page| {
            for row in page.rows().filter(|row| pattern.matches(row.name)) {
                matched = true;
                add(row.id)?;
            }
            Ok(())
        })?;
        if !matched {
            let option = if unconditional { "include" } else { "restrict" };
            eprintln!(
                "warning: ignoring --negotiation-{option}={} because it does not match any refs",
                String::from_utf8_lossy(tip)
            );
        }
    }
    Ok(commits)
}

pub(crate) fn probe<H: HashKind>(
    ctx: &crate::Context<'_>,
    cwd: &std::path::Path,
    remote: &super::config::Remote<'_>,
    tips: &[&[u8]],
    include: &[&[u8]],
    outgoing: &[Id<H>],
) -> Result<BTreeSet<Id<H>>> {
    match probe_with(ctx, tips, include, outgoing, || {
        let config = &ctx.repo.config;
        let options = super::server::Options::select(config, remote.name, &[])?;
        options.apply(super::open_remote(config, cwd, remote)?)
    })? {
        Probe::Common(ids) => Ok(ids.ids.into_iter().collect()),
        Probe::Unavailable(reason) => Err(Error::invalid(reason)),
    }
}

fn probe_with<H: HashKind>(
    ctx: &crate::Context<'_>,
    tips: &[&[u8]],
    include: &[&[u8]],
    outgoing: &[Id<H>],
    open: impl FnOnce() -> Result<super::source::Peer>,
) -> Result<Probe<H>> {
    let layout = &ctx.repo.layout;
    let algorithm = Algorithm::parse(ctx)?;
    if algorithm == Algorithm::Noop {
        return Err(Error::unsupported("negotiation-only with noop"));
    }
    let mut overrides = crate::ranges::replacements(ctx)?;
    crate::ranges::read_grafts(ctx, &mut overrides)?;
    for id in super::shallow::read::<H>(&layout.common_dir.join("shallow"))? {
        overrides.shallow(id);
    }
    let store = ctx.objects::<H>()?;
    let mut history = History::new(&store, overrides);
    let mut queue = Queue { consecutive: algorithm == Algorithm::Consecutive, ..Queue::default() };
    let mut coverage = Coverage::default();
    let restricted = resolve(ctx, &store, tips.iter().copied(), false)?;
    for &id in outgoing.iter().chain(&restricted) {
        let pos = history.position(id)?;
        queue.enqueue(&mut history, pos, State::default(), true)?;
        coverage.tips.push(pos);
    }
    let extra = Offers::includes(resolve(ctx, &store, include.iter().copied(), true)?)?;
    queue.include(&mut history, &extra)?;
    let peer = open()?;
    let super::source::Peer::Wire(peer) = peer else { return Err(Error::unsupported("negotiation with bundle")) };
    if !peer.is_v2() {
        return Ok(Probe::Unavailable("--negotiate-only requires protocol v2"));
    }
    let mut session = peer.by_id::<H>().map_err(transport_error)?;
    if !session.supports_probe() {
        return Ok(Probe::Unavailable("server does not support wait-for-done"));
    }
    let mut common = Offers::default();
    let mut haves = Vec::new();
    let mut reply = Vec::new();
    let mut batch = 16usize;
    let mut unanswered = 0usize;
    let mut rounds = 0usize;
    // With one walk and no separate offers, every possible ACK covers that walk.
    let single_walk = extra.is_empty() && coverage.tips.len() == 1;
    let negotiation = fori_core::trace::region("fetch-pack", "negotiate_using_fetch");
    loop {
        rounds = rounds.saturating_add(1);
        let _round = fori_core::trace::region_detail(
            "negotiate_using_fetch",
            "round",
            Some(fori_core::trace::Detail::Number(rounds)),
        );
        haves.clear();
        // Includes are unconditional offers, not roots for a walk through their parents.
        haves.extend(extra.iter());
        for _ in 0..batch {
            let Some(id) = queue.next(&mut history, None)? else { break };
            if store.stored(&id)? {
                haves.push(id);
            }
        }
        // Even the last (possibly empty) request needs a valid response.
        let added = haves.len() - extra.ids.len();
        unanswered = unanswered.saturating_add(added);
        let last = added == 0 || !common.is_empty() && unanswered >= 256;
        fori_core::trace::number("negotiate_using_fetch", "haves_added", added);
        fori_core::trace::number("negotiate_using_fetch", "in_vain", unanswered);
        session.probe(&haves, &mut reply).map_err(transport_error)?;
        for &id in &reply {
            unanswered = 0;
            if common.insert(id)? {
                queue.acknowledge(&mut history, id)?;
                if !single_walk {
                    coverage.mark(history.position(id)?);
                }
            }
        }
        if last || !common.is_empty() && (single_walk || coverage.complete(&mut history)?) {
            break;
        }
        batch = next_batch(batch);
    }
    drop(negotiation);
    session.finish().map_err(transport_error)?;
    fori_core::trace::number("negotiate_using_fetch", "total_rounds", rounds);
    Ok(Probe::Common(common))
}

fn next_batch(batch: usize) -> usize {
    if batch < 16384 { batch * 2 } else { batch.saturating_add(batch / 10) }
}

// fetch-pack.c:mark_tips visits refs, not detached HEAD. Restrictions replace
// local refs only; alternate refs are independent negotiation hints.
fn tips<H: HashKind>(
    ctx: &crate::Context<'_>,
    store: &ObjectStore<H>,
    refs: &dyn fori_refs::RefStore<H>,
    restricted: Option<&[Id<H>]>,
    seeds: &[Id<H>],
    scanned: Option<&[Id<H>]>,
) -> Result<Vec<Id<H>>> {
    let mut tips = if let Some(tips) = restricted {
        tips.to_vec()
    } else {
        let mut tips = seeds.to_vec();
        if let Some(scanned) = scanned {
            tips.extend_from_slice(scanned);
        } else {
            refs.display_pages(b"refs/", &mut |page| {
                tips.extend(page.rows().map(|row| row.id));
                Ok(())
            })?;
        }
        tips
    };
    let config = &ctx.repo.config;
    if store.dirs().nth(1).is_some()
        && config.raw("core.alternaterefscommand").is_none()
        && !config.get("core.alternaterefsprefixes").is_some_and(|s| s.iter().any(|b| b"*?[".contains(b)))
    {
        crate::rev_list::alternate_refs(ctx, store, &mut tips)?;
    }
    Ok(tips)
}

// One logical view for the cutoff, common marks, offers and ACKs. Never
// use these substituted edges to prove physical pack connectivity.
pub(super) struct Walk<'a, 'out, H: HashKind> {
    ctx: &'a crate::Context<'out>,
    store: &'a ObjectStore<H>,
    refs: &'a dyn fori_refs::RefStore<H>,
    shallow: &'a [Id<H>],
    local: bool,
    history: Option<History<'a, H>>,
}

impl<'a, 'out, H: HashKind> Walk<'a, 'out, H> {
    pub(super) fn new(
        ctx: &'a crate::Context<'out>,
        store: &'a ObjectStore<H>,
        refs: &'a dyn fori_refs::RefStore<H>,
        shallow: &'a [Id<H>],
        local: bool,
    ) -> Self {
        Self { ctx, store, refs, shallow, local, history: None }
    }

    fn overrides(&self) -> Result<Overrides<H>> {
        // Clone/reference walks must not inherit the caller's local history.
        let mut overrides = if self.local {
            let mut overrides = crate::ranges::display_replacements(self.ctx, self.refs)?;
            crate::ranges::read_grafts(self.ctx, &mut overrides)?;
            overrides
        } else {
            Overrides::default()
        };
        // Staged fetches can already have a private cut different from disk.
        for &id in self.shallow {
            overrides.shallow(id);
        }
        Ok(overrides)
    }

    fn history(&mut self) -> Result<&mut History<'a, H>> {
        if let Some(ref mut history) = self.history {
            return Ok(history);
        }
        let history = History::new(self.store, self.overrides()?);
        Ok(self.history.insert(history))
    }
}

#[derive(Default)]
pub(super) struct Known<H: HashKind> {
    pub tips: Vec<Id<H>>,
    // Skipping prioritizes parents whose dates were parsed while marking COMPLETE.
    parsed: HashSet<Id<H>>,
}

impl<H: HashKind> Known<H> {
    fn select(mut remote: Vec<Id<H>>, mut complete: HashSet<Id<H>>, skipping: bool) -> Self {
        // Even an incomplete advertised commit was parsed for the cutoff.
        // Keep its date for skipping, but never make it a common seed.
        remote.retain(|id| {
            let known = complete.contains(id);
            if skipping && !known {
                complete.insert(*id);
            }
            known
        });
        Self { tips: remote, parsed: if skipping { complete } else { HashSet::new() } }
    }
}

// Git fetch-pack.c:mark_complete_and_common_ref. Only local refs and their
// recent ancestry mark commits complete. Presence alone is not a wire stop.
pub(super) fn complete<H: HashKind>(
    walk: &mut Walk<'_, '_, H>,
    listing: &super::map::Listing<H>,
    (wants, present): (&[Id<H>], &mut [bool]),
    seeds: &[Id<H>],
    verbose: bool,
    algorithm: Algorithm,
) -> Result<Known<H>> {
    use fori_core::{ObjectKind, Reason};
    let store = walk.store;
    let remote = advertised_commits(store, listing)?;
    if remote.is_empty() && wants.is_empty() {
        return Ok(Known::default());
    }
    let mut complete = HashSet::new();
    let mut roots = Vec::new();
    let mut buf = Vec::new();
    let mut chain = Vec::new();
    for id in tips(walk.ctx, store, walk.refs, None, seeds, None)? {
        if complete.contains(&id) {
            continue;
        }
        chain.clear();
        let peeled = fori_history::peel_with(store, id, fori_history::Peel::Tags, &mut buf, |id| chain.push(id));
        let (target, kind) = match peeled {
            Ok(pair) => pair,
            Err(e) if matches!(e.reason(), Reason::Missing(_)) => continue,
            Err(e) => return Err(e),
        };
        // Every intermediate tag is complete, but not a pointed-to tree or blob.
        chain.pop();
        complete.extend(chain.iter().copied());
        if kind == ObjectKind::Commit && complete.insert(target) {
            roots.push(target);
        }
    }
    let skipping = algorithm == Algorithm::Skipping;
    if !roots.is_empty()
        && !remote.is_empty()
        && (skipping || verbose || wants.iter().chain(&remote).any(|id| !complete.contains(id)))
    {
        mark_recent(walk, &roots, &remote, &mut complete, verbose)?;
    }
    for (id, found) in wants.iter().zip(present) {
        *found &= complete.contains(id);
    }
    Ok(Known::select(remote, complete, skipping))
}

fn advertised_commits<H: HashKind>(store: &ObjectStore<H>, listing: &super::map::Listing<H>) -> Result<Vec<Id<H>>> {
    let remote = listing.negotiation_ids();
    let mut present = Vec::new();
    store.probe(&remote, &mut present)?;
    let mut commits = Vec::new();
    let mut reader = store.reader();
    for (id, found) in remote.into_iter().zip(present) {
        if found && reader.stored_header(&id)?.0 == fori_core::ObjectKind::Commit {
            commits.push(id);
        }
    }
    Ok(commits)
}

fn mark_recent<H: HashKind>(
    walk: &mut Walk<'_, '_, H>,
    roots: &[Id<H>],
    remote: &[Id<H>],
    complete: &mut HashSet<Id<H>>,
    verbose: bool,
) -> Result<()> {
    use fori_core::Reason;
    // The cutoff uses the full advertisement, including names not requested.
    let history = crate::ranges::history_with_overrides(walk.ctx, walk.store, walk.overrides()?)?;
    let history = walk.history.insert(history);
    let mut cutoff = 0;
    for &id in remote {
        let pos = history.position(id)?;
        cutoff = cutoff.max(history.get(pos)?.time);
    }
    if cutoff == 0 {
        return Ok(());
    }
    // Equal dates retain ref and parent insertion order, independent of history positions.
    let mut queue = BinaryHeap::new();
    for (order, &id) in roots.iter().enumerate() {
        let pos = history.position(id)?;
        let time = history.get(pos)?.time;
        if time >= cutoff {
            queue.push((time, Reverse(order), pos));
        }
    }
    let mut parents = Vec::new();
    while let Some((_, _, pos)) = queue.pop() {
        let commit = history.get(pos)?;
        if verbose {
            eprintln!("Marking {} as complete", commit.id);
        }
        parents.extend_from_slice(commit.parents);
        for parent in parents.drain(..) {
            let id = history.id(parent)?;
            if complete.contains(&id) {
                continue;
            }
            let time = match history.get(parent) {
                Ok(commit) => commit.time,
                Err(e) if matches!(e.reason(), Reason::Missing(_)) => {
                    eprintln!("error: Could not read {id}");
                    continue;
                }
                Err(e) => return Err(e),
            };
            // Mark even the first parent below the cutoff, but don't expand it.
            complete.insert(id);
            if time >= cutoff {
                queue.push((time, Reverse(complete.len()), parent));
            }
        }
    }
    Ok(())
}

// An unrestricted walk already has all local commit roots. Avoid a second
// ref scan and tag peel when only the common offers are needed.
pub(super) fn common_tips<H: HashKind>(
    walk: &mut Walk<'_, '_, H>,
    listing: &super::map::Listing<H>,
    roots: &[Id<H>],
    algorithm: Algorithm,
) -> Result<Known<H>> {
    if roots.is_empty() {
        return Ok(Known::default());
    }
    let remote = advertised_commits(walk.store, listing)?;
    if remote.is_empty() {
        return Ok(Known::default());
    }
    let skipping = algorithm == Algorithm::Skipping;
    let mut complete = roots.iter().copied().collect::<HashSet<_>>();
    if skipping || remote.iter().any(|id| !complete.contains(id)) {
        mark_recent(walk, roots, &remote, &mut complete, false)?;
    }
    Ok(Known::select(remote, complete, skipping))
}

// default.c:known_common marks parents before add_tip, even if a parent
// sorts ahead of its child. Skipping waits for the queue instead.
pub(super) fn prepend_common<H: HashKind>(
    walk: &mut Walk<'_, '_, H>,
    mut common: Vec<Id<H>>,
    offers: &mut Vec<Id<H>>,
    algorithm: Algorithm,
) -> Result<()> {
    if common.is_empty() {
        return Ok(());
    }
    let mut seen = HashSet::new();
    if algorithm == Algorithm::Consecutive {
        let history = walk.history()?;
        let mut parents = Vec::new();
        for &id in &common {
            let pos = history.position(id)?;
            parents.extend_from_slice(history.get(pos)?.parents);
            for parent in parents.drain(..) {
                seen.insert(history.id(parent)?);
            }
        }
        common.retain(|id| !seen.contains(id));
    }
    seen.extend(common.iter().copied());
    offers.retain(|id| !seen.contains(id));
    offers.splice(..0, common);
    Ok(())
}

pub(super) fn offers<H: HashKind>(
    ctx: &crate::Context<'_>,
    store: &ObjectStore<H>,
    refs: &dyn fori_refs::RefStore<H>,
    restricted: Option<&[Id<H>]>,
    seeds: &[Id<H>],
    scanned: Option<&[Id<H>]>,
) -> Result<Vec<Id<H>>> {
    // Equal-date queue entries follow ref or argument order, including
    // the first spelling of a commit reached through an annotated tag.
    let mut tips = tips(ctx, store, refs, restricted, seeds, scanned)?;
    let mut seen = HashSet::new();
    tips.retain(|id| seen.insert(*id));
    let mut reader = store.reader();
    let mut buf = Vec::new();
    let mut peeled = false;
    let mut commits = Vec::with_capacity(tips.len());
    for id in tips {
        // Like deref_without_lazy_fetch, ignore missing hints and never hydrate them.
        match reader.stored_header(&id) {
            Ok((fori_core::ObjectKind::Commit, _)) => commits.push(id),
            Ok((fori_core::ObjectKind::Tag, _)) => match crate::ranges::peel(store, id, &mut buf) {
                Ok(Some(commit)) if store.stored(&commit)? => {
                    peeled = true;
                    commits.push(commit);
                }
                Ok(_) => (),
                Err(error) if matches!(error.reason(), fori_core::Reason::Missing(_)) => (),
                Err(error) => return Err(error),
            },
            Ok(_) => (),
            Err(error) if matches!(error.reason(), fori_core::Reason::Missing(_)) => (),
            Err(error) => return Err(error),
        }
    }
    if peeled {
        seen.clear();
        commits.retain(|id| seen.insert(*id));
    }
    Ok(commits)
}

// Direct legacy requests bypass the queue. Git inserts known common refs
// before local tips, then prioritizes newer commits with stable date ties.
pub(super) fn order_legacy<H: HashKind>(
    session: &Session<H>,
    walk: &mut Walk<'_, '_, H>,
    offers: &mut Vec<Id<H>>,
    deepening: bool,
) -> Result<()> {
    let history = walk.history()?;
    let mut dated = Vec::with_capacity(offers.len());
    for id in offers.drain(..) {
        let pos = history.position(id)?;
        // mark_complete_and_common_ref skips completeness when deepening.
        let common = !deepening && session.advertised(&id);
        dated.push((Reverse(history.get(pos)?.time), !common, id));
    }
    dated.sort_by_key(|&(date, local, _)| (date, local));
    offers.extend(dated.into_iter().map(|(_, _, id)| id));
    Ok(())
}

fn from_tips<H: HashKind>(
    history: &mut History<'_, H>,
    tips: &[Id<H>],
    known: Known<H>,
    algorithm: Algorithm,
    include: &Offers<H>,
) -> Result<Queue<H>> {
    let mut queue =
        Queue { parsed: known.parsed, consecutive: algorithm == Algorithm::Consecutive, ..Queue::default() };
    for id in known.tips {
        let pos = history.position(id)?;
        if !queue.seen.contains_key(&pos) {
            queue.enqueue(history, pos, State { advertised: true, ..State::default() }, true)?;
            if queue.consecutive {
                queue.mark(history, pos, true)?;
            }
        }
    }
    for &tip in tips {
        let pos = history.position(tip)?;
        queue.enqueue(history, pos, State::default(), true)?;
    }
    if algorithm == Algorithm::Consecutive {
        queue.include(history, include)?;
    }
    Ok(queue)
}

pub(super) const INITIAL_FLUSH: usize = 16;
const PIPE_SAFE: usize = 32;

// Direct requests have a single have window. Let a diverged reference
// expose a common parent without sending the whole local history.
pub(super) fn initial_window<H: HashKind>(
    known: Option<&Session<H>>,
    walk: &mut Walk<'_, '_, H>,
    algorithm: Algorithm,
    tips: &mut Vec<Id<H>>,
    include: &Offers<H>,
) -> Result<()> {
    let store = walk.store;
    let history = walk.history()?;
    let mut queue = from_tips(history, tips, Known::default(), algorithm, include)?;
    tips.clear();
    while tips.len() < INITIAL_FLUSH.saturating_sub(include.ids.len()) {
        let Some(id) = queue.next(history, known)? else { break };
        if !include.contains(&id) && store.stored(&id)? {
            tips.push(id);
        }
    }
    Ok(())
}

fn stateful<H: HashKind>(
    mut session: Session<H>,
    mut walk: Walk<'_, '_, H>,
    algorithm: Algorithm,
    Request { wants, shallow, depth, filter, known }: Request<'_, H>,
    tips: &[Id<H>],
    include: &Offers<H>,
    mut change: impl FnMut(Id<H>, bool) -> std::io::Result<()>,
) -> Result<Pack> {
    let store = walk.store;
    if let Some(depth) = depth {
        let mut cut = walk.overrides()?;
        // Legacy upload-pack replies before the first have. Newly shallow
        // commits stop the walk; unshallowed parents are not received yet.
        session
            .stateful_begin(wants, shallow, depth.clone(), filter, |id, add| {
                change(id, add)?;
                if add {
                    cut.shallow(id);
                }
                Ok(())
            })
            .map_err(transport_error)?;
        walk.history = Some(History::new(store, cut));
    }
    let history = walk.history()?;
    let mut queue = from_tips(history, tips, known, algorithm, include)?;
    let negotiation = fori_core::trace::region("fetch-pack", "negotiation_v0_v1");
    let mut haves: Vec<_> = include.iter().collect();
    let mut reply = Vec::new();
    let mut rounds = 0usize;
    let mut unanswered = 0usize;
    let mut previous = 0;
    let mut ready = false;
    let first = INITIAL_FLUSH.max(haves.len() + 1);
    let pipelined = first == INITIAL_FLUSH;
    loop {
        // Only a first flush of exactly 16 leaves one window in flight.
        // Drain promptly, but apply ACKs at the same point as fetch-pack.
        let limit = if rounds < 2 { first } else { PIPE_SAFE };
        let before = haves.len();
        while haves.len() < limit {
            let Some(id) = queue.next(history, None)? else { break };
            if !include.contains(&id) && store.stored(&id)? {
                haves.push(id);
            }
        }
        if haves.len() < limit {
            break;
        }
        let added = haves.len() - before;
        unanswered = unanswered.saturating_add(added);
        rounds += 1;
        let _round = fori_core::trace::region_detail(
            "negotiation_v0_v1",
            "round",
            Some(fori_core::trace::Detail::Number(rounds)),
        );
        fori_core::trace::number("negotiation_v0_v1", "haves_added", added);
        fori_core::trace::number("negotiation_v0_v1", "in_vain", unanswered);
        let pending = reply.len();
        let next_ready = if rounds == 1 && depth.is_none() {
            session.stateful_batch_with(wants, &haves, &mut reply, (shallow, None), filter, &mut change)
        } else {
            session.stateful_batch(&[], &haves, &mut reply)
        }
        .map_err(transport_error)?;
        haves.clear();
        let end = if pipelined { pending } else { reply.len() };
        if ready || !pipelined && next_ready {
            break;
        }
        if end > previous {
            unanswered = 0;
            for &id in &reply[previous..end] {
                queue.acknowledge(history, id)?;
            }
        } else if end != 0 && unanswered > 256 {
            break;
        }
        previous = end;
        ready = next_ready;
    }
    drop(negotiation);
    fori_core::trace::number("negotiation_v0_v1", "total_rounds", rounds);
    if rounds == 0 && depth.is_none() {
        return session.fetch_with(wants, &haves, shallow, None, filter, change).map_err(transport_error);
    }
    session.stateful_finish(&haves, &reply).map_err(transport_error)
}

// Repeat the client's original request, not the server's proposed roots.
pub(super) struct Request<'a, H: HashKind> {
    pub wants: &'a [Id<H>],
    pub known: Known<H>,
    pub shallow: &'a [Id<H>],
    pub depth: Option<&'a Depth>,
    pub filter: Option<BlobFilter>,
}

pub(super) fn start_with<H: HashKind>(
    mut session: Session<H>,
    mut walk: Walk<'_, '_, H>,
    algorithm: Algorithm,
    request: Request<'_, H>,
    tips: &[Id<H>],
    include: &Offers<H>,
    mut change: impl FnMut(Id<H>, bool) -> std::io::Result<()>,
) -> Result<Pack> {
    let tips = if algorithm == Algorithm::Noop { &[][..] } else { tips };
    if session.stateful_rounds() && include.fits_legacy_batch() {
        return stateful(session, walk, algorithm, request, tips, include, change);
    }
    let Request { wants, shallow, depth, filter, known } = request;
    let finish = |session: Session<H>, haves: &[Id<H>], change| {
        session.fetch_with(wants, haves, shallow, depth.cloned(), filter, change).map_err(transport_error)
    };
    if !session.supports_rounds() {
        if include.is_empty() {
            return finish(session, tips, change);
        }
        let offers: Vec<_> = include.iter().chain(tips.iter().filter(|id| !include.contains(id)).copied()).collect();
        return finish(session, &offers, change);
    }
    let store = walk.store;
    let history = walk.history()?;
    let mut queue = from_tips(history, tips, known, algorithm, include)?;
    let mut haves = Vec::new();
    let mut reply = Vec::new();
    let mut common = Offers::default();
    let mut batch = 16usize;
    let mut unanswered = 0usize;
    let mut rounds = 0usize;
    let negotiation = fori_core::trace::region("fetch-pack", "negotiation_v2");
    let pack = loop {
        rounds = rounds.saturating_add(1);
        let _round =
            fori_core::trace::region_detail("negotiation_v2", "round", Some(fori_core::trace::Detail::Number(rounds)));
        haves.clear();
        // Git sends both sets independently, even when an include was ACKed.
        haves.extend(common.iter());
        haves.extend(include.iter());
        let before = haves.len();
        for _ in 0..batch {
            let Some(id) = queue.next(history, None)? else { break };
            // Parents may have been read from a still-private repack.
            if !include.contains(&id) && store.stored(&id)? {
                haves.push(id);
            }
        }
        // Even a short last batch needs acknowledgments. Sending done with
        // it would skip the server's ready/delimiter transition entirely.
        let added = haves.len() - before;
        unanswered = unanswered.saturating_add(added);
        fori_core::trace::number("negotiation_v2", "haves_added", added);
        fori_core::trace::number("negotiation_v2", "in_vain", unanswered);
        if added == 0 || !common.is_empty() && unanswered >= 256 {
            break finish(session, &haves, change)?;
        }
        session = match session
            .negotiate_depth_with(wants, &haves, &mut reply, (shallow, depth.cloned()), filter, &mut change)
            .map_err(transport_error)?
        {
            Progress::Ready(pack) => break pack,
            Progress::Continue(next) => next,
        };
        for &id in &reply {
            unanswered = 0;
            if common.insert(id)? {
                queue.acknowledge(history, id)?;
            }
        }
        batch = next_batch(batch);
    };
    drop(negotiation);
    fori_core::trace::number("negotiation_v2", "total_rounds", rounds);
    Ok(pack)
}
