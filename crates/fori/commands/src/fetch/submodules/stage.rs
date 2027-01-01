use super::{
    Child, Context, Error, ExitStatus, HashKind, Id, ObjectStore, Options, Request, Result, children, config, effects,
    fetch_head, receive, report, revision, transfer, updates,
};
use crate::transfer::{
    map::{Entry, Listing, Tags},
    updates::{Action, Decided, Publication, RemoteHead},
};
use effects::claim::Claimed;
use fori_odb::ReceivedPack;
use fori_refs::RefName;
use std::{collections::HashSet, os::unix::fs::MetadataExt, sync::Arc};

pub(super) mod update;

// Keep planned ref changes independent of the session advertisement.
struct Row<H: HashKind> {
    source: Vec<u8>,
    dest: Option<Vec<u8>>,
    old: Option<Id<H>>,
    new: Id<H>,
    action: Action,
    entry: Entry,
}
impl<H: HashKind> Row<H> {
    fn own(r: &Decided<'_, H>) -> Self {
        Self {
            source: r.source.to_vec(),
            dest: r.dest.map(|n| n.as_bytes().to_vec()),
            old: r.old,
            new: r.new,
            action: r.action,
            entry: r.entry,
        }
    }
    fn borrow(&self) -> Result<Decided<'_, H>> {
        Ok(Decided {
            source: &self.source,
            dest: self.dest.as_deref().map(RefName::qualified).transpose()?,
            old: self.old,
            new: self.new,
            entry: self.entry,
            action: self.action,
        })
    }
}

struct Retry<H: HashKind> {
    url: Vec<u8>,
    rows: Vec<Row<H>>,
    widths: super::super::DisplayWidths,
}

pub(crate) struct Pending<H: HashKind> {
    pub(crate) replay: Option<Id<H>>,
    pub(super) opts: Options,
    scratch: Arc<Claimed>,
    reused: bool,
    can_offer: bool,
    serial: bool,
    shallow: Option<transfer::shallow::Boundary<H>>,
    packs: Vec<ReceivedPack<H>>,
    rows: Vec<Row<H>>,
    retry: Option<Retry<H>>,
    stale: Vec<(Vec<u8>, Id<H>)>,
    prune_widths: super::super::PruneWidths,
    action: Vec<u8>,
    name: Vec<u8>,
    url: Vec<u8>,
    head: Option<(RemoteHead<H>, Vec<u8>)>,
    widths: super::super::DisplayWidths,
    children: Vec<Child<H>>,
}

// Ref edits accumulate even when no download was needed. Keep at most
// two stores for local reads, never a chain of dependent alternates.
#[derive(Default)]
pub(super) struct Serial<H: HashKind> {
    planned: transfer::map::PlannedRefs<H>,
    producer: Option<Producer<H>>,
}

struct Producer<H: HashKind> {
    scratch: Arc<Claimed>,
    companion: Option<Arc<Claimed>>,
    cut: Vec<Id<H>>,
    offers: Option<(Vec<u8>, HashSet<Id<H>>)>,
}

impl<H: HashKind> Producer<H> {
    fn view(&self, ctx: &Context<'_>, scratch: &Claimed) -> Result<ObjectStore<H>> {
        staged_store(ctx, scratch, &[Some(&self.scratch), self.companion.as_deref()])
    }
}

// Only direct local peers with ordinary negotiation on both sides can use
// a staged branch as a negotiation hint. Object-only reuse is separate.
fn can_offer(ctx: &Context<'_>, opts: &Options, remote: &config::Remote<'_>) -> Result<bool> {
    use fori_net::endpoint::Endpoint;
    let config = &ctx.repo.config;
    Ok(!opts.dry_run
        && opts.restrict.is_empty()
        && opts.include.is_empty()
        && config.raw("fetch.hiderefs").is_none()
        && config.raw("transfer.hiderefs").is_none()
        && matches!(Endpoint::parse(&remote.url), Ok(Endpoint::Local(_) | Endpoint::File(_)))
        && opts.service(config, remote)?.is_none())
}

// A private alternate may supply blob promises, but never missing history
// or trees. Keep new registrations and policy changes independent.
fn can_share(opts: &Options) -> bool {
    opts.depth.is_none()
        && !opts.update_shallow
        && !opts.refetch
        && !opts.register
        && opts.filter.is_none_or(|filter| receive::Omissions::parse(filter).is_ok_and(|policy| policy.blobs_only()))
}

#[test]
fn sharing_requires_stable_history_and_trees() -> Result<()> {
    let mut opts = Options { filter: Some(receive::blob_filter(b"blob:none")?), ..Default::default() };
    assert!(can_share(&opts));
    opts.register = true;
    assert!(!can_share(&opts));
    opts.register = false;
    opts.refetch = true;
    assert!(!can_share(&opts));
    opts.refetch = false;
    for filter in [b"tree:1".as_slice(), b"object:type=tree", b"combine:blob:none+tree:0"] {
        opts.filter = Some(receive::blob_filter(filter)?);
        assert!(!can_share(&opts));
    }
    Ok(())
}

impl<H: HashKind> Serial<H> {
    pub(super) fn remember(&mut self, plan: &Pending<H>) {
        if !plan.opts.dry_run {
            for (name, _) in &plan.stale {
                self.planned.record(name, None);
            }
            for row in &plan.rows {
                if let Some(name) = &row.dest
                    && row.action != Action::Same
                {
                    self.planned.record(name, Some(row.new));
                }
            }
        }
        if !plan.packs.is_empty() && can_share(&plan.opts) && plan.shallow.as_ref().is_none_or(|b| !b.changed()) {
            let cut = plan.shallow.as_ref().map(|b| b.original.clone()).unwrap_or_default();
            // A mixed download used only the primary. Retain that dependency
            // and replace the previous companion, never promote the consumer.
            if plan.reused {
                if let Some(prior) = &mut self.producer
                    && prior.cut == cut
                {
                    prior.companion = Some(plan.scratch.clone());
                }
                return;
            }
            let companion = self.producer.take().filter(|prior| prior.cut == cut).map(|prior| prior.scratch);
            // updates::decide verified that branch sources name commits.
            let offers = plan.can_offer.then(|| {
                let tracked = plan.rows.iter().filter(|row| {
                    row.source.starts_with(b"refs/heads/")
                        && row.dest.as_ref().is_some_and(|name| name.starts_with(b"refs/remotes/"))
                });
                (plan.url.clone(), tracked.map(|row| row.new).collect())
            });
            self.producer = Some(Producer { scratch: plan.scratch.clone(), companion, cut, offers });
        }
    }
}

fn check_writes<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options,
    rows: &[Decided<'_, H>],
    stale: &[(Vec<u8>, Id<H>)],
) -> Result<()> {
    if opts.dry_run {
        return Ok(());
    }
    let layout = &ctx.repo.layout;
    if !opts.no_head {
        let head = layout.git_dir.join("FETCH_HEAD");
        match head.symlink_metadata() {
            Ok(m) if !m.is_file() || m.nlink() != 1 || m.permissions().readonly() => {
                return Err(Error::invalid("cannot write FETCH_HEAD"));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::io("inspect", head, e)),
            _ => (),
        }
    }
    // A dangling lock symlink is still an occupied lock name. Check the
    // active backend's locks before installing any repository's packs.
    let unlocked = |path: &std::path::Path| -> Result<()> {
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io("inspect fetch lock", path, e)),
            Ok(_) => Err(Error::invalid("locked submodule fetch reference")),
        }
    };
    let updates =
        rows.iter().filter(|row| row.action != Action::Same).filter_map(|row| row.dest.map(RefName::as_bytes));
    let mut writes = updates.chain(stale.iter().map(|(name, _)| name.as_slice()));
    if layout.ref_storage == fori_repo::RefStorage::Reftable {
        if writes.next().is_some() {
            unlocked(&layout.common_dir.join("reftable/tables.list.lock"))?;
        }
        return Ok(());
    }
    for name in writes {
        use std::os::unix::ffi::OsStrExt;
        let lock = [RefName::qualified(name)?.as_bytes(), b".lock"].concat();
        let path = layout.common_dir.join(std::ffi::OsStr::from_bytes(&lock));
        unlocked(&path)?;
    }
    Ok(())
}

// Legacy peers need their advertisement for unadvertised-want checks, even on a gitlink retry.
fn listing<H: HashKind>(
    peer: transfer::source::Peer,
    ids_only: bool,
) -> Result<(Option<Listing<H>>, transfer::source::Download<H>)> {
    if ids_only && matches!(&peer, transfer::source::Peer::Wire(wire) if wire.is_v2()) {
        return Ok((None, peer.download_ids().map_err(transfer::transport_error)?));
    }
    Listing::read(peer).map(|(list, session)| (Some(list), session))
}

pub(super) fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    request: Request<'_, H>,
    mut peer: transfer::source::Peer,
    mut required: Vec<Id<H>>,
    fallback: Option<&[u8]>,
    depth: usize,
    serial: Option<&Serial<H>>,
) -> Result<Option<Pending<H>>> {
    use crate::fetch::Integration;
    let Request { action, opts, remote, specs, configured, observed, mut follow } = request;
    let layout = &ctx.repo.layout;
    let sparse_rebase =
        opts.integrate == Integration::Rebase && ctx.repo.config.boolean("core.sparsecheckout", false)?;
    let deepen = opts.depth.is_some();
    let path = layout.common_dir.join("shallow");
    let local_shallow = path.try_exists().map_err(|e| Error::io("inspect", &path, e))?;
    let stage_boundary = local_shallow || deepen || opts.update_shallow;
    if opts.integrate != Integration::None
        && (opts.filter.is_some() || opts.existing_promises || opts.prune == Some(true))
        || opts.auto_filter && opts.filter.is_none()
        || stage_boundary
            && (sparse_rebase
                || !matches!(opts.integrate, Integration::None | Integration::Merge | Integration::Rebase))
        || opts.register && opts.dry_run
    {
        return Err(Error::unsupported("recursive fetch policy"));
    }
    // Recursive planning and depth validation both require complete trees.
    if opts.register || (deepen || local_shallow) && opts.filter.is_some() {
        let filter = opts.filter.ok_or_else(|| Error::invalid("missing fetch filter"))?;
        if !receive::Omissions::parse(filter)?.blobs_only() {
            return Err(Error::unsupported("recursive registration or depth with omitted history or trees"));
        }
    }
    let mut shallow =
        stage_boundary.then(|| transfer::shallow::Boundary::<H>::from_file(path, opts.depth.clone())).transpose()?;
    let refs = effects::refs::store::<H>(ctx)?;
    let scratch = Claimed::scratch(ctx.repo.layout.worktree.as_deref())?;
    scratch.packs()?;
    let mut store = staged_store::<H>(ctx, &scratch, &[])?;
    let mut haves = receive::Haves::resolve(ctx, &store, &opts.restrict, &opts.include)?;
    // A wider v2 listing would seed unrelated common tips. Keep the
    // complete listing where pruning needs to check remote membership.
    if opts.prune != Some(true) || specs.is_empty() && !remote.merge.is_empty() {
        transfer::server::fetch_prefixes::<H>(
            &mut peer,
            &specs,
            &configured,
            &remote.merge,
            opts.tags != Tags::None,
            follow.is_some(),
        )
        .map_err(transfer::transport_error)?;
    }
    let (advertised, mut session) = listing::<H>(peer, opts.by_id::<H>(&specs))?;
    let by_id = advertised.is_none();
    let list = advertised.unwrap_or_default();
    if (local_shallow || deepen)
        && (!matches!(&session, transfer::source::Download::Wire(_))
            || !session.supports_depth()
            || opts.depth.as_ref().is_some_and(|d| !session.supports_depth_request(d))
            || session.shallow())
    {
        return Err(Error::unsupported("recursive fetch depth for this source"));
    }
    if session.shallow() && !opts.update_shallow {
        return Err(Error::unsupported("shallow source"));
    }
    // Compare the original order, not the canonical private shallow file.
    let cut = shallow.as_ref().map_or(&[][..], |b| b.original.as_slice());
    let share = serial.is_some() && can_share(&opts) && matches!(session, transfer::source::Download::Wire(_));
    let negotiate = share && can_offer(ctx, &opts, remote)?;
    let candidate = serial
        .and_then(|s| s.producer.as_ref())
        .filter(|prior| share && prior.cut == cut)
        .map(|prior| prior.view(ctx, &scratch).map(|store| (prior, store)))
        .transpose()?;
    // Select tags against both stores even if the transfer needs a new pack.
    let view = candidate.as_ref().map_or(&store, |(_, store)| store);
    let plan = opts.plan(&list, remote, &specs, &configured, view, &mut session)?;
    let planned = serial.map(|s| &s.planned);
    let mut rows = updates::prepare(ctx, &*refs, &plan, &observed, planned, opts.force, opts.update_head)?;
    updates::check_tracking(&rows)?;
    let stale = super::super::stale_refs(ctx, &*refs, &list, &opts, &specs, &configured, planned)?;
    if let Some(policy) = &mut follow {
        policy.plan_prune(remote.name, &stale)?;
    }
    if stale.iter().any(|(name, id)| {
        let original = observed.get(name).copied();
        planned.map_or(original, |p| p.expected(name, original)) != Some(*id)
    }) {
        return Err(Error::invalid("tracking reference changed during transfer"));
    }
    let prune_widths = super::super::prune_widths(ctx, &store, &opts, &stale, &rows)?;
    let mut options = receive::options::<H>(ctx, true)?;
    // Pinning the private pack is not a user request for --keep.
    options.warn_no_common = !opts.keep;
    options.refetch = opts.refetch;
    options.existing_promises = opts.existing_promises;
    if let Some(filter) = opts.filter {
        options.filter = filter;
        if !session.supports_filter() {
            eprintln!("warning: filtering not recognized by server, ignoring");
        }
        options.promisor(Vec::new());
    }
    if let Some(boundary) = &shallow {
        boundary.seed_stage(scratch.path(), &store)?;
        options.stage_shallow(scratch.path());
        if deepen || opts.update_shallow {
            options.update_shallow();
        }
    }
    let mut packs = Vec::new();
    let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
    if matches!(&session, transfer::source::Download::Wire(s) if !s.allows_unadvertised()) {
        let raw =
            rows.iter().filter(|r| Id::<H>::from_hex(r.source) == Some(r.new) && !r.virtual_tree(empty)).map(|r| r.new);
        if crate::fetch::refused_ids(&list, &store, raw, deepen)? {
            session.finish().map_err(transfer::transport_error)?;
            return Ok(None);
        }
    }
    // Even an entirely new branch may build on staged history. Verify
    // the covered map and all negotiation roots together.
    let mut local = false;
    let mut mixed = None;
    if let Some((prior, mut candidate)) = candidate
        && !rows.is_empty()
        && !rows.iter().any(|row| row.virtual_tree(empty))
    {
        let mut ids: Vec<_> = rows.iter().map(|row| row.new).collect();
        let mut present = Vec::new();
        candidate.probe(&ids, &mut present)?;
        let complete = !present.contains(&false);
        let mut seeds = Vec::new();
        if !complete
            && negotiate
            && let Some((url, branches)) = &prior.offers
            && *url == remote.url
        {
            // Intersect in advertisement order, never in hash order. A
            // matching HEAD does not authorize offering sibling branches.
            let mut seen = HashSet::new();
            seeds.extend(
                list.advertised().filter_map(|(_, id)| (branches.contains(&id) && seen.insert(id)).then_some(id)),
            );
        }
        // The companion may be from another peer. Recompute coverage
        // without it before any wire negotiation or backfill.
        if !seeds.is_empty() && prior.companion.is_some() {
            candidate = staged_store(ctx, &scratch, &[Some(&prior.scratch)])?;
            present.clear();
            candidate.probe(&ids, &mut present)?;
        }
        let eligible = !seeds.is_empty()
            && rows.iter().zip(&present).all(|(row, found)| {
                *found || row.source.starts_with(b"refs/heads/") || row.source.starts_with(b"refs/tags/")
            });
        if eligible {
            let mut found = present.into_iter();
            ids.retain(|_| found.next() == Some(true));
            ids.extend_from_slice(&seeds);
        }
        if complete || eligible {
            match receive::verify_reused(&options, &*refs, &candidate, &ids, cut) {
                Ok(true) => {
                    mixed = (!complete).then(|| receive::Haves::seeded(seeds));
                    store = candidate;
                    local = complete;
                }
                Ok(false) => {}
                Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }
    let received = if local {
        session.finish().map_err(transfer::transport_error).map(|()| None)
    } else {
        let listing = (!by_id).then_some(&list);
        receive::try_fetch(
            &options,
            (session, listing),
            opts.depth.clone(),
            &*refs,
            &store,
            (&mut rows, empty),
            mixed.as_ref().unwrap_or(&haves),
        )
        .and_then(receive::Receipt::into_pack)
    };
    if depth == 0 && received.as_ref().is_err_and(super::super::wire_failure) {
        invalidate_head::<H>(ctx, &opts)?;
    }
    packs.extend(received?);
    // The server may have resolved a named want to a newer tip.
    let mut tips = rows.iter().filter(|r| !r.virtual_tree(empty)).map(|r| r.new).collect::<Vec<_>>();
    let backfill;
    if plan.follow_tags && !local {
        backfill = plan.backfill(&list, if specs.is_empty() { &configured } else { &specs }, &store)?;
        let extra = updates::prepare(ctx, &*refs, &backfill, &observed, planned, false, opts.update_head)?;
        updates::check_tracking(&extra)?;
        if !extra.is_empty() {
            let ids: Vec<_> = extra.iter().map(|r| r.new).collect();
            if let Some(session) = opts.tag_session(ctx, remote, &store, &ids)? {
                options.deepen_backfill = deepen;
                haves.backfill(&store, &rows, empty)?;
                packs.extend(receive::fetch_with_haves(
                    &options,
                    session,
                    None,
                    &*refs,
                    &store,
                    ids.iter().copied(),
                    &haves,
                )?);
            }
            tips.extend(ids);
            rows.extend(extra);
        }
    }
    // A named want can change. Verify the combined map before any peer publishes.
    if mixed.is_some() && !receive::verify_reused(&options, &*refs, &store, &tips, cut)? {
        return Err(Error::invalid("shallow boundary changed during grouped fetch"));
    }
    if !required.is_empty() {
        let mut found = Vec::new();
        store.probe(&required, &mut found)?;
        let mut found = found.into_iter();
        required.retain(|_| !found.next().unwrap_or(false));
    }
    let mut retry = None;
    if !required.is_empty() {
        let remote = config::fetch_remote(&ctx.repo.config, Some(layout), fallback)?;
        if !config::names(&ctx.repo.config).contains(remote.name) {
            return Err(Error::invalid("missing submodule fetch remote"));
        }
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let mut args = super::task_args(&opts, super::Mode::Demand);
        args.push(OsString::from_vec(remote.name.to_vec()));
        args.extend(required.iter().map(|id| OsString::from(id.to_string())));
        fori_core::trace::builtin("fetch", &args);
        let peer = opts.open_fetch(ctx, &remote)?;
        let (extra, session) = listing::<H>(peer, opts.tags == Tags::None)?;
        if let Some(extra) = extra
            && matches!(&session, transfer::source::Download::Wire(s) if !s.allows_unadvertised())
            && crate::fetch::refused_ids(&extra, &store, required.iter().copied(), false)?
        {
            session.finish().map_err(transfer::transport_error)?;
            return Ok(None);
        }
        // This by-ID retry may use a different remote. Do not disclose the first peer's tips.
        let mut policy = Options::default();
        policy.negotiation_defaults(&ctx.repo.config, &remote)?;
        let retry_haves = receive::Haves::resolve(ctx, &store, &policy.restrict, &policy.include)?;
        packs.extend(receive::fetch_with_haves(
            &options,
            session,
            None,
            &*refs,
            &store,
            required.iter().copied(),
            &retry_haves,
        )?);
        let by_id: Vec<_> = required
            .iter()
            .map(|&new| Row {
                source: new.hex().as_bytes().to_vec(),
                dest: None,
                old: None,
                new,
                entry: Entry::Merge,
                action: Action::New,
            })
            .collect();
        let borrowed = by_id.iter().map(Row::borrow).collect::<Result<Vec<_>>>()?;
        let widths = super::super::display_widths(ctx, &store, &opts, &borrowed)?;
        retry = Some(Retry { url: remote.url, rows: by_id, widths });
        tips.extend(required);
    }
    if let Some(boundary) = &mut shallow {
        boundary.finish_stage(scratch.path(), opts.update_shallow)?;
        if deepen && (opts.filter.is_some() || opts.existing_promises) {
            // Filtered receipt validation alone does not prove exposed ancestry.
            options.verify_staged_depth(&store, boundary, tips.clone())?;
        }
    }
    // The old tracking tip may exist only in an earlier private pack.
    // This view is for ancestry classification, never for negotiation.
    let comparison = if !local
        && let Some(serial) = serial
        && let Some(prior) = &serial.producer
        && rows.iter().any(|row| {
            row.old.is_some()
                && row.old != Some(row.new)
                && row.dest.is_some_and(|name| {
                    !name.as_bytes().starts_with(b"refs/tags/") && serial.planned.contains(name.as_bytes())
                })
        }) {
        Some(prior.view(ctx, &scratch)?)
    } else {
        None
    };
    let rows = updates::decide(
        ctx,
        comparison.as_ref().unwrap_or(&store),
        rows,
        empty,
        opts.skip_forced_check,
        shallow.as_ref(),
    )?;
    if rows.iter().any(|r| r.action == Action::Reject) {
        return Err(Error::invalid("recursive fetch update rejected"));
    }
    check_writes(ctx, &opts, &rows, &stale)?;
    let widths = super::super::display_widths(ctx, &store, &opts, &rows)?;
    let head = follow.and_then(|policy| Some((policy, list.unique_head()?.to_vec())));
    let mut children = children(ctx, &store, tips, shallow.as_ref(), &opts, depth)?;
    // Pull exports its reflog action to fetch and every recursively fetched
    // descendant. A standalone fetch instead uses each child's own argv.
    if opts.integrate != Integration::None {
        inherit_action(&mut children, action);
    }
    let mut replay = None;
    if opts.integrate == Integration::Apply {
        let mut candidates = rows.iter().filter(|r| r.entry == Entry::Merge);
        let before = revision::head::<H>(layout)?.id.ok_or_else(|| Error::invalid("pull HEAD changed"))?;
        let next = candidates.next().ok_or_else(|| Error::unsupported("apply pull without a merge candidate"))?.new;
        if candidates.next().is_some() {
            return Err(Error::unsupported("apply pull with multiple candidates"));
        }
        let (next, _) =
            fori_history::peel(&store, next, fori_history::Peel::To(fori_core::ObjectKind::Commit), &mut Vec::new())?;
        let mut graph = crate::ranges::history(ctx, &store)?;
        if graph.is_ancestor(before, next)? {
            let mut buf = Vec::new();
            let from = revision::tree(&store, before, &mut buf)?;
            let to = revision::tree(&store, next, &mut buf)?;
            crate::merge::preflight::incoming(ctx, &store, from, to, None)?;
        } else {
            replay = Some(next);
        }
    } else if sparse_rebase || matches!(opts.integrate, Integration::ProtectGitlinks | Integration::MergeGitlinks) {
        // Ordinary pull does not update children. Only let a known
        // obstruction through when merge will diagnose it after fetch.
        if let Some(before) = revision::head::<H>(layout)?.id {
            let mut scratch = Vec::new();
            let from = revision::tree(&store, before, &mut scratch)?;
            let candidates = rows.iter().filter(|r| r.entry == Entry::Merge);
            let single =
                (sparse_rebase || opts.integrate == Integration::MergeGitlinks) && candidates.clone().count() == 1;
            if let Some(rules) = crate::sparse_checkout::Rules::open(ctx)? {
                let row = candidates
                    .clone()
                    .next()
                    .filter(|_| single)
                    .ok_or_else(|| Error::unsupported("sparse pull needs one head"))?;
                let mut graph = crate::ranges::history(ctx, &store)?;
                if graph.is_ancestor(before, row.new)? || sparse_rebase {
                    if sparse_rebase && !graph.is_ancestor(before, row.new)? {
                        crate::merge::preflight::sparse_rebase(ctx, &store, before, row.new, &rules)?;
                    }
                    let to = revision::tree(&store, row.new, &mut scratch)?;
                    crate::merge::preflight::sparse_pull(ctx, &store, from, to, &rules)?;
                } else if !graph.is_ancestor(row.new, before)? {
                    crate::merge::preflight::sparse_pull_refusal(ctx, &store, before, row.new)?;
                }
            }
            for row in candidates {
                let to = revision::tree(&store, row.new, &mut scratch)?;
                if single && crate::ranges::history(ctx, &store)?.is_ancestor(before, row.new)? {
                    crate::merge::preflight::incoming(ctx, &store, from, to, None)?;
                } else {
                    crate::merge::preflight::target(ctx, &store, from, to, None)?;
                }
            }
        }
    } else if opts.integrate != Integration::None && !opts.dry_run {
        let mut candidates = rows.iter().filter(|r| r.entry == Entry::Merge);
        let next = candidates.next().ok_or_else(|| Error::unsupported("recursive pull without a merge candidate"))?.new;
        if candidates.next().is_some() {
            return Err(Error::unsupported("recursive pull with several merge candidates"));
        }
        let before =
            revision::head::<H>(layout)?.id.ok_or_else(|| Error::unsupported("recursive pull into unborn branch"))?;
        let (next, _) =
            fori_history::peel(&store, next, fori_history::Peel::To(fori_core::ObjectKind::Commit), &mut Vec::new())?;
        let mut history = updates::history(ctx, &store, shallow.as_ref())?;
        let target = if opts.integrate == Integration::Rebase {
            if shallow.is_some() && !history.is_ancestor(before, next)? {
                return Err(Error::unsupported("recursive shallow pull requiring replay"));
            }
            check_rebase(ctx, &store, &mut history, before, next)?;
            next
        } else if history.is_ancestor(before, next)? {
            next
        } else if history.is_ancestor(next, before)? {
            before
        } else {
            return Err(Error::unsupported("recursive non-fast-forward pull"));
        };
        let mut downloads = crate::switch::nested::Downloads::new();
        collect(&children, &mut downloads);
        crate::switch::check_pull(
            ctx,
            &store,
            revision::tree(&store, before, &mut Vec::new())?,
            revision::tree(&store, target, &mut Vec::new())?,
            &downloads,
        )?;
    }
    Ok(Some(Pending {
        replay,
        can_offer: negotiate,
        serial: serial.is_some(),
        opts,
        scratch: Arc::new(scratch),
        reused: local || mixed.is_some(),
        shallow,
        packs,
        rows: rows.iter().map(Row::own).collect(),
        retry,
        stale,
        prune_widths,
        action: action.to_vec(),
        name: remote.name.to_vec(),
        url: remote.url.clone(),
        head,
        widths,
        children,
    }))
}

// Parent-only replay is safe only if no replayed commit records a child
// change. Inspect intermediate commits too; a later revert is not enough.
fn check_rebase<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    history: &mut fori_history::History<'_, H>,
    before: Id<H>,
    next: Id<H>,
) -> Result<()> {
    let mut buf = Vec::new();
    let mut scratch = Vec::new();
    for id in history.excluding(&[before], &[next], Default::default())? {
        store.read(&id?, &mut buf)?;
        let commit = fori_history::Commit::<H>::parse(&buf)?;
        for parent in commit.parents() {
            let old = revision::tree(store, parent, &mut scratch)?;
            fori_diff::tree_to_tree(&crate::stage::Store(store), Some(old), Some(commit.tree), |change| {
                if [change.before, change.after].into_iter().flatten().any(|i| i.mode == 0o160000) {
                    return Err(Error::invalid("cannot rebase with locally recorded submodule modifications"));
                }
                Ok(())
            })?;
        }
    }
    let from = revision::tree(store, before, &mut scratch)?;
    let to = revision::tree(store, next, &mut scratch)?;
    fori_diff::tree_to_tree(&crate::stage::Store(store), Some(from), Some(to), |change| {
        if [change.before, change.after].into_iter().flatten().any(|i| i.mode == 0o160000) {
            return Err(Error::unsupported("recursive pull requiring child rebase"));
        }
        Ok(())
    })?;
    let snapshot = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let active = crate::submodule::children::Children::active(ctx, &snapshot)?;
    for slot in snapshot.index.slots() {
        let entry = snapshot.index.entry(slot)?;
        if entry.mode != 0o160000 {
            continue;
        }
        let mut sink = std::io::sink();
        if let Some(child) = active.open(ctx, entry.path, &mut sink)?
            && revision::head::<H>(&child.repo.layout)?.id != Some(entry.id)
        {
            return Err(Error::unsupported("recursive pull with local child commits"));
        }
    }
    Ok(())
}

fn inherit_action<H: HashKind>(children: &mut [Child<H>], action: &[u8]) {
    for child in children {
        if let Ok(pending) = &mut child.pending {
            pending.action.clear();
            pending.action.extend_from_slice(action);
            inherit_action(&mut pending.children, action);
        }
    }
}

fn collect<H: HashKind>(children: &[Child<H>], downloads: &mut crate::switch::nested::Downloads) {
    for child in children {
        if let Ok(pending) = &child.pending {
            downloads.insert(child.repo.layout.git_dir.clone(), pending.scratch.path().to_owned());
            collect(&pending.children, downloads);
        }
    }
}

fn staged_store<H: HashKind>(
    ctx: &Context<'_>,
    scratch: &Claimed,
    sources: &[Option<&Claimed>],
) -> Result<ObjectStore<H>> {
    let layout = &ctx.repo.layout;
    let mut alternates = layout.alternates.clone();
    alternates.insert(0, layout.objects_dir.clone());
    for prior in sources.iter().flatten() {
        prior.directory_handle()?;
        alternates.push(prior.path().to_owned());
    }
    ObjectStore::open(scratch.path(), &fori_odb::StoreOptions { alternates, ..Default::default() })
}

// Only a failed transfer invalidates the receipt, never an unsupported preflight.
fn invalidate_head<H: HashKind>(ctx: &Context<'_>, opts: &Options) -> Result<()> {
    if !opts.append && !opts.no_head && !opts.dry_run && opts.integrate == crate::fetch::Integration::None {
        fetch_head::<H>(ctx, &[], b"", false)?;
    }
    Ok(())
}

impl<H: HashKind> Pending<H> {
    pub(crate) fn store(&self, ctx: &Context<'_>) -> Result<ObjectStore<H>> {
        staged_store(ctx, &self.scratch, &[])
    }

    pub(crate) fn publish_pull(self, ctx: &mut Context<'_>) -> Result<()> {
        let mut out = Vec::new();
        self.publish(ctx, &mut out)?;
        ctx.out.write_all(&out).map_err(crate::output_error)
    }

    pub(super) fn publish(self, ctx: &Context<'_>, out: &mut Vec<u8>) -> Result<ExitStatus> {
        self.publish_recorded(ctx, out, None)
    }

    pub(super) fn publish_recorded(
        self,
        ctx: &Context<'_>,
        out: &mut Vec<u8>,
        mut expected: Option<&mut Vec<u8>>,
    ) -> Result<ExitStatus> {
        let refs = effects::refs::store::<H>(ctx)?;
        let store = ctx.objects::<H>()?;
        let mut rows = self.rows.iter().map(Row::borrow).collect::<Result<Vec<_>>>()?;
        let retry = if let Some(retry) = &self.retry {
            Some((retry, retry.rows.iter().map(Row::borrow).collect::<Result<Vec<_>>>()?))
        } else {
            None
        };
        // Several superproject remotes may have selected the same child.
        // Preserve the original CAS for anything other than that exact update.
        for row in &mut rows {
            if let Some(name) = row.dest
                && row.action != Action::Same
                // Later prunes rely on this creation, not a peer's identical ref.
                && !(self.serial && transfer::map::PlannedRefs::<H>::manages(name.as_bytes()))
                && refs.resolve(name)?.id == Some(row.new)
            {
                row.action = Action::Same;
            }
        }
        let mut options = receive::options::<H>(ctx, self.opts.keep)?;
        options.explicit_keep(self.opts.keep);
        options.existing_promises = self.opts.existing_promises;
        let prepared = if let Some(boundary) = &self.shallow {
            options.stage_shallow(self.scratch.path());
            let write = self.opts.depth.is_some() || boundary.changed();
            Some((boundary, receive::ShallowLock::take(boundary, write)?))
        } else {
            None
        };
        // Reserve the original boundary before registering a new promisor.
        if let Some(filter) = self.opts.filter {
            if self.opts.register {
                receive::register(ctx, &self.name, filter, self.opts.auto_filter)?;
            }
            options.promisor(Vec::new());
        }
        let mut installed = Vec::new();
        for pack in &self.packs {
            let path = self.scratch.path().join("pack").join(format!("pack-{}.pack", pack.checksum));
            match receive::install_staged(&options, &store, pack, &path) {
                Err(error) if super::super::wire_failure(&error) => {
                    invalidate_head::<H>(ctx, &self.opts)?;
                    return Err(error);
                }
                result => installed.extend(result?),
            }
        }
        if self.reused {
            // Verify the destination while the original cut is still reserved.
            let tips: Vec<_> = rows.iter().map(|row| row.new).collect();
            let cut = self.shallow.as_ref().map_or(&[][..], |b| b.original.as_slice());
            if !receive::verify_reused(&options, &*refs, &store, &tips, cut)? {
                return Err(Error::invalid("shallow boundary changed during grouped fetch"));
            }
        }
        if let Some((boundary, prepared)) = prepared {
            if self.opts.depth.is_some() {
                let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
                let tips = rows.iter().filter(|r| !r.virtual_tree(empty)).map(|r| r.new).collect();
                options.verify_staged_depth(&store, boundary, tips)?;
            }
            // Even a dry run installs objects, so it needs their verified cut.
            prepared.finish(&store)?;
        }
        let mode = if self.opts.dry_run {
            Publication::DryRun
        } else {
            Publication::Atomic { update_head: self.opts.update_head }
        };
        let mut deletions = self
            .stale
            .iter()
            .map(|(name, id)| {
                Ok(fori_refs::Edit {
                    name: RefName::qualified(name)?,
                    change: fori_refs::Change::Delete,
                    expected: fori_refs::Expected::Id(*id),
                    follow: fori_refs::Follow::NoDeref,
                    message: b"fetch: prune",
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let write_head = !self.opts.dry_run && !self.opts.no_head;
        // The by-ID fetch replaces the child's receipt, not its tracking updates.
        let mut receipt = || match &retry {
            Some((retry, ids)) => super::super::fetch_head_with_tracking(ctx, ids, &retry.url, false, &rows, None),
            None => super::super::fetch_head_with_tracking(
                ctx,
                &rows,
                &self.url,
                self.opts.append,
                &[],
                expected.as_deref_mut(),
            ),
        };
        let defer = write_head && updates::prunes_branch(&deletions);
        if write_head && !defer {
            receipt()?;
        }
        let mut prune_receipt = || {
            if defer {
                receipt()?;
            }
            Ok(())
        };
        if !self.opts.atomic && !self.opts.dry_run && !deletions.is_empty() {
            updates::publish_tracking_with(ctx, &*refs, &deletions, &[], &mut prune_receipt)?;
            deletions.clear();
        }
        updates::publish(ctx, &*refs, &self.action, &rows, &deletions, mode, prune_receipt)?;
        let displayed =
            super::super::report_prune(out, &self.opts, &self.url, &*refs, &self.stale, &self.prune_widths)?;
        if super::super::set_upstream(ctx, &self.opts, &self.name, &rows)?
            && let Some((policy, head)) = self.head
        {
            policy.apply(ctx, &*refs, &self.name, &head, self.opts.dry_run, out)?;
        }
        report(out, &self.opts, &rows, &self.url, displayed, &self.widths, &Default::default());
        if let Some((retry, ids)) = &retry {
            report(out, &self.opts, ids, &retry.url, false, &retry.widths, &Default::default());
        }
        let mut failed = Vec::new();
        for child in self.children {
            child.publish(out, &self.opts, &mut failed)?;
        }
        if self.opts.write_graph {
            super::super::graph_for_updates(ctx, &store, &rows);
        }
        if failed.is_empty() {
            return Ok(ExitStatus::Success);
        }
        eprintln!("Errors during submodule fetch:");
        for label in failed {
            eprintln!("\t{}", String::from_utf8_lossy(&label));
        }
        Ok(ExitStatus::Failure)
    }
}
