//! Protocol v2 is stateless between rounds: repeat common IDs, not every
//! unsuccessful offer. The history queue is local to this transfer.
use super::transport_error;
use fori_core::{Error, HashKind, Id, Result};
use fori_history::{History, Position};
use fori_net::protocol::{BlobFilter, Depth};
use fori_net::session::{Pack, Progress, Session};
use fori_odb::ObjectStore;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet, hash_map::Entry},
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
}

impl State {
    fn parent(self, algorithm: Algorithm) -> Self {
        // Git negotiator/skipping.c increases the interval by half plus one.
        let (interval, remaining) = if algorithm != Algorithm::Skipping {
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
struct Queue {
    order: BinaryHeap<(u64, Reverse<Position>)>,
    seen: HashMap<Position, State>,
    parents: Vec<Position>,
}

impl Queue {
    fn enqueue<H: HashKind>(&mut self, history: &mut History<'_, H>, pos: Position, state: State) -> Result<bool> {
        match self.seen.entry(pos) {
            Entry::Vacant(slot) => {
                let time = history.get(pos)?.time;
                self.order.push((time, Reverse(pos)));
                slot.insert(state);
            }
            Entry::Occupied(mut slot) => {
                if slot.get().sent || slot.get().common {
                    return Ok(false);
                }
                if state.interval > slot.get().interval {
                    slot.insert(state);
                }
            }
        }
        Ok(true)
    }
    fn next<H: HashKind>(
        &mut self,
        history: &mut History<'_, H>,
        algorithm: Algorithm,
        session: &Session<H>,
    ) -> Result<Option<Id<H>>> {
        while let Some((_, Reverse(pos))) = self.order.pop() {
            let state = self.seen.get_mut(&pos).ok_or_else(|| Error::invalid("unknown negotiation position"))?;
            if state.common {
                continue;
            }
            state.sent = true;
            let send = state.remaining == 0;
            let next = state.parent(algorithm);
            let commit = history.get(pos)?;
            let id = commit.id;
            if session.advertised(&id) {
                self.acknowledge(history, id)?;
                return Ok(Some(id));
            }
            self.parents.extend_from_slice(commit.parents);
            let mut queued = false;
            while let Some(parent) = self.parents.pop() {
                queued |= self.enqueue(history, parent, next)?;
            }
            if send || !queued {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }
    fn acknowledge<H: HashKind>(&mut self, history: &mut History<'_, H>, id: Id<H>) -> Result<()> {
        self.parents.push(history.position(id)?);
        while let Some(pos) = self.parents.pop() {
            let Some(state) = self.seen.get_mut(&pos) else { continue };
            if state.common {
                continue;
            }
            state.common = true;
            // enqueue already parsed every seen commit. Like skipping.c:mark_common,
            // follow those edges even through a tagged parent still in the queue.
            self.parents.extend_from_slice(history.get(pos)?.parents);
        }
        Ok(())
    }
}

/// The probe has no wants, FETCH_HEAD, reference transaction or maintenance.
pub(crate) fn only<H: HashKind>(
    ctx: &crate::Context<'_>,
    tips: &[&[u8]],
    include: &[&[u8]],
    open: impl FnOnce() -> Result<super::source::Peer>,
) -> Result<Option<Vec<u8>>> {
    let Some(common) = probe_with::<H>(ctx, tips, include, &[], open)? else {
        eprintln!("warning: --negotiate-only requires protocol v2");
        return Ok(None);
    };
    let mut output = Vec::new();
    for id in common {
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
        crate::ranges::ref_pages(refs.as_ref(), b"refs/", |page| {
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
) -> Result<std::collections::BTreeSet<Id<H>>> {
    probe_with(ctx, tips, include, outgoing, || {
        let config = &ctx.repo.config;
        let options = super::server::Options::select(config, remote.name, &[])?;
        options.apply(super::open_remote(config, cwd, remote)?)
    })?
    .ok_or_else(|| Error::invalid("--negotiate-only requires protocol v2"))
}

fn probe_with<H: HashKind>(
    ctx: &crate::Context<'_>,
    tips: &[&[u8]],
    include: &[&[u8]],
    outgoing: &[Id<H>],
    open: impl FnOnce() -> Result<super::source::Peer>,
) -> Result<Option<std::collections::BTreeSet<Id<H>>>> {
    let layout = &ctx.repo.layout;
    let algorithm = Algorithm::parse(ctx)?;
    if algorithm == Algorithm::Noop {
        return Err(Error::unsupported("negotiation-only with noop"));
    }
    let mut overrides = fori_history::Overrides::default();
    for id in super::shallow::read::<H>(&layout.common_dir.join("shallow"))? {
        overrides.shallow(id);
    }
    let store = ctx.objects::<H>()?;
    let mut history = History::new(&store, overrides);
    let mut queue = Queue::default();
    for &id in outgoing {
        let pos = history.position(id)?;
        queue.enqueue(&mut history, pos, State::default())?;
    }
    for commit in resolve(ctx, &store, tips.iter().copied(), false)? {
        let pos = history.position(commit)?;
        queue.enqueue(&mut history, pos, State::default())?;
    }
    let extra: std::collections::BTreeSet<_> =
        resolve(ctx, &store, include.iter().copied(), true)?.into_iter().collect();
    // have_sent marks an unseen include without walking its parents. An
    // independent restriction may still need to offer one of those parents.
    for &id in &extra {
        let pos = history.position(id)?;
        if let Entry::Vacant(slot) = queue.seen.entry(pos) {
            slot.insert(State { common: true, ..State::default() });
        } else {
            queue.acknowledge(&mut history, id)?;
        }
    }
    let peer = open()?;
    let super::source::Peer::Wire(peer) = peer else { return Err(Error::unsupported("negotiation with bundle")) };
    if !peer.is_v2() {
        return Ok(None);
    }
    let mut session = peer.by_id::<H>().map_err(transport_error)?;
    let mut common = std::collections::BTreeSet::new();
    let mut haves = Vec::new();
    let mut reply = Vec::new();
    let mut batch = 16usize;
    let mut unanswered = 0usize;
    let mut rounds = 0usize;
    loop {
        haves.clear();
        // Includes are unconditional offers, not roots for a walk through their parents.
        haves.extend(extra.iter().copied());
        for _ in 0..batch {
            let Some(id) = queue.next(&mut history, algorithm, &session)? else { break };
            if store.stored(&id)? {
                haves.push(id);
            }
        }
        // negotiate_using_fetch sends a final request even with no walkable tips.
        // Without it an empty restriction can falsely succeed without any reply.
        let exhausted = haves.len() == extra.len();
        if exhausted && !common.is_empty() {
            break;
        }
        session.probe(&haves, &mut reply).map_err(transport_error)?;
        rounds = rounds.saturating_add(1);
        unanswered = if reply.is_empty() { unanswered.saturating_add(haves.len() - extra.len()) } else { 0 };
        for &id in &reply {
            queue.acknowledge(&mut history, id)?;
            common.insert(id);
        }
        if exhausted || !common.is_empty() && unanswered >= 256 {
            break;
        }
        batch = (batch * 2).min(1024);
    }
    session.finish().map_err(transport_error)?;
    fori_core::trace::number("negotiation_v2", "total_rounds", rounds);
    Ok(Some(common))
}

// fetch-pack.c:mark_tips visits refs, not detached HEAD. Restrictions replace
// local refs only; alternate refs are independent negotiation hints.
fn tips<H: HashKind>(
    ctx: &crate::Context<'_>,
    store: &ObjectStore<H>,
    refs: &dyn fori_refs::RefStore<H>,
    restricted: Option<&[Id<H>]>,
    seeds: &[Id<H>],
) -> Result<Vec<Id<H>>> {
    let mut tips = if let Some(tips) = restricted {
        tips.to_vec()
    } else {
        let mut tips = seeds.to_vec();
        crate::ranges::ref_pages(refs, b"refs/", |page| {
            tips.extend(page.rows().map(|row| row.id));
            Ok(())
        })?;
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

// Git fetch-pack.c:mark_complete_and_common_ref. Only local refs and their
// recent ancestry mark commits complete. Presence alone is not a wire stop.
pub(super) fn complete<H: HashKind>(
    ctx: &crate::Context<'_>,
    store: &ObjectStore<H>,
    refs: &dyn fori_refs::RefStore<H>,
    listing: &super::map::Listing<H>,
    wants: &[Id<H>],
    verbose: bool,
) -> Result<HashSet<Id<H>>> {
    use fori_core::{ObjectKind, Reason};
    let mut complete = HashSet::new();
    let mut roots = Vec::new();
    let mut buf = Vec::new();
    let mut chain = Vec::new();
    for id in tips(ctx, store, refs, None, &[])? {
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
    if roots.is_empty() || !verbose && wants.iter().all(|id| complete.contains(id)) {
        return Ok(complete);
    }
    // The cutoff uses the full advertisement, including names not requested.
    let mut remote: Vec<_> = listing.advertised().map(|(_, id)| id).collect();
    remote.sort_unstable();
    remote.dedup();
    let mut present = Vec::new();
    store.probe(&remote, &mut present)?;
    let mut history = crate::ranges::history_with(ctx, store, Default::default())?;
    let mut cutoff = 0;
    for (id, found) in remote.into_iter().zip(present) {
        if found && store.header(&id)?.0 == ObjectKind::Commit {
            let pos = history.position(id)?;
            cutoff = cutoff.max(history.get(pos)?.time);
        }
    }
    if cutoff == 0 {
        return Ok(complete);
    }
    // Equal dates retain ref and parent insertion order, independent of history positions.
    let mut queue = BinaryHeap::new();
    for (order, id) in roots.into_iter().enumerate() {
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
                Err(e) if matches!(e.reason(), Reason::Missing(_)) => continue,
                Err(e) => return Err(e),
            };
            // Mark even the first parent below the cutoff, but don't expand it.
            complete.insert(id);
            if time >= cutoff {
                queue.push((time, Reverse(complete.len()), parent));
            }
        }
    }
    Ok(complete)
}

pub(super) fn offers<H: HashKind>(
    ctx: &crate::Context<'_>,
    store: &ObjectStore<H>,
    refs: &dyn fori_refs::RefStore<H>,
    restricted: Option<&[Id<H>]>,
    seeds: &[Id<H>],
) -> Result<Vec<Id<H>>> {
    let mut tips = tips(ctx, store, refs, restricted, seeds)?;
    tips.sort_unstable();
    tips.dedup();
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
        commits.sort_unstable();
        commits.dedup();
    }
    Ok(commits)
}

fn from_tips<'a, H: HashKind>(
    store: &'a ObjectStore<H>,
    tips: &[Id<H>],
    shallow: &[Id<H>],
) -> Result<(History<'a, H>, Queue)> {
    // Stop both offers and ACK propagation at the same cut, even if an
    // alternate or an earlier transfer still holds the hidden parents.
    let mut overrides = fori_history::Overrides::default();
    for &id in shallow {
        overrides.shallow(id);
    }
    let mut history = History::new(store, overrides);
    let mut queue = Queue::default();
    for &tip in tips {
        let pos = history.position(tip)?;
        queue.enqueue(&mut history, pos, State::default())?;
    }
    Ok((history, queue))
}

// Direct requests have a single have window. Let a diverged reference
// expose a common parent without sending the whole local history.
pub(super) fn initial_window<H: HashKind>(
    session: &Session<H>,
    store: &ObjectStore<H>,
    algorithm: Algorithm,
    tips: &mut Vec<Id<H>>,
    shallow: &[Id<H>],
) -> Result<()> {
    const INITIAL_FLUSH: usize = 16;
    if tips.is_empty() || tips.len() >= INITIAL_FLUSH {
        return Ok(());
    }
    let (mut history, mut queue) = from_tips(store, tips, shallow)?;
    tips.clear();
    while tips.len() < INITIAL_FLUSH {
        let Some(id) = queue.next(&mut history, algorithm, session)? else { break };
        tips.push(id);
    }
    Ok(())
}

// Repeat the client's original request, not the server's proposed roots.
pub(super) struct Request<'a, H: HashKind> {
    pub wants: &'a [Id<H>],
    pub shallow: &'a [Id<H>],
    pub depth: Option<&'a Depth>,
    pub filter: Option<BlobFilter>,
}

pub(super) fn start_with<H: HashKind>(
    mut session: Session<H>,
    store: &ObjectStore<H>,
    algorithm: Algorithm,
    Request { wants, shallow, depth, filter }: Request<'_, H>,
    tips: &[Id<H>],
    include: &std::collections::BTreeSet<Id<H>>,
    mut change: impl FnMut(Id<H>, bool) -> std::io::Result<()>,
) -> Result<Pack> {
    let finish = |session: Session<H>, haves: &[Id<H>], change| {
        session.fetch_with(wants, haves, shallow, depth.cloned(), filter, change).map_err(transport_error)
    };
    let tips = if algorithm == Algorithm::Noop { &[][..] } else { tips };
    let stateful = algorithm == Algorithm::Skipping && session.stateful_rounds() && !tips.is_empty();
    if !stateful && !session.supports_rounds() {
        if include.is_empty() {
            return finish(session, tips, change);
        }
        let offers: Vec<_> = include.iter().chain(tips.iter().filter(|id| !include.contains(id))).copied().collect();
        return finish(session, &offers, change);
    }
    let (mut history, mut queue) = from_tips(store, tips, shallow)?;
    let mut haves = Vec::new();
    let mut common = Vec::new();
    if stateful {
        // Git pipelines two 16-have requests before consuming the first stateful ACKs.
        let mut request = wants;
        loop {
            haves.clear();
            if !request.is_empty() {
                haves.extend(include);
            }
            for _ in 0..32 {
                let Some(id) = queue.next(&mut history, algorithm, &session)? else { break };
                if !include.contains(&id) && store.stored(&id)? {
                    haves.push(id);
                }
            }
            if haves.is_empty() && !request.is_empty() {
                return finish(session, &[], change);
            }
            let previous = common.len();
            if haves.is_empty() || session.stateful_batch(request, &haves, &mut common).map_err(transport_error)? {
                return session.stateful_done(&common).map_err(transport_error);
            }
            for &id in common.iter().skip(previous) {
                queue.acknowledge(&mut history, id)?;
            }
            request = &[];
        }
    }
    let mut batch = 16usize;
    let mut unanswered = 0usize;
    let mut rounds = 0usize;
    let negotiation = fori_core::trace::region("fetch-pack", "negotiation_v2");
    let pack = loop {
        rounds = rounds.saturating_add(1);
        let _round =
            fori_core::trace::region_detail("negotiation_v2", "round", Some(fori_core::trace::Detail::Number(rounds)));
        haves.clear();
        haves.extend_from_slice(&common);
        // Includes are offers in each request, not roots for the history walk.
        haves.extend(include.iter().filter(|id| !common.contains(id)));
        let before = haves.len();
        for _ in 0..batch {
            let Some(id) = queue.next(&mut history, algorithm, &session)? else { break };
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
        let previous = common.len();
        session = match session
            .negotiate_depth_with(wants, &haves, &mut common, (shallow, depth.cloned()), filter, &mut change)
            .map_err(transport_error)?
        {
            Progress::Ready(pack) => break pack,
            Progress::Continue(next) => next,
        };
        for &id in &common {
            queue.acknowledge(&mut history, id)?;
        }
        if common.len() > previous {
            unanswered = 0;
        }
        batch = if batch < 16384 { batch * 2 } else { batch.saturating_add(batch / 10) };
    };
    drop(negotiation);
    fori_core::trace::number("negotiation_v2", "total_rounds", rounds);
    Ok(pack)
}
