use super::shallow::Boundary;
use super::source::Download;
use super::{
    negotiate::{self, Algorithm},
    transport_error,
};
use crate::{Context, ranges};
use fori_core::{Error, HashKind, Id, Result};
use fori_net::protocol::{BlobFilter, Depth};
use fori_odb::{Connectivity, FsckScope, ObjectStore, ReceiveOptions, ReceivedPack};
use fori_refs::RefStore;

pub(crate) struct Options<'a, 'out> {
    dir: &'a std::path::Path,
    ctx: &'a Context<'out>,
    config: &'a fori_repo::Config,
    pack_guards: std::cell::RefCell<Vec<fori_odb::KeepGuard>>,
    receive: ReceiveOptions,
    algorithm: Algorithm,
    pub(crate) filter: BlobFilter,
    pub(crate) filtered_plumbing: Option<Omissions>,
    pub(crate) from_promisor: bool,
    pub(crate) protect_local: bool,
    pub(crate) connectivity: Option<std::cell::Cell<bool>>,
    pub(crate) borrowed: bool,
    pub(crate) refetch: bool,
    pub(crate) warn_no_common: bool,
    pub(crate) deepen_backfill: bool,
    pub(crate) existing_promises: bool,
    pub(crate) checkout_commit: Option<&'a [u8]>,
    pub(crate) promisor_clone: bool,
    keep: Keep,
    unpack_limit: u32,
    source: Source,
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Fetch,
    UpdateShallow,
    Clone,
    RejectShallow,
}

#[derive(Clone, Copy)]
enum Keep {
    Always,
    Threshold(u32),
}

impl Keep {
    fn required(self, count: u32) -> bool {
        // Git fetch-pack.c:get_pack: zero bypasses threshold selection,
        // unlike --keep. Strict and promisor force index-pack, not a lock.
        match self {
            Self::Always => true,
            Self::Threshold(limit) => limit != 0 && count >= limit,
        }
    }
}

impl<'a> Options<'a, '_> {
    pub(crate) fn stage_shallow(&mut self, dir: &'a std::path::Path) {
        // A private boundary does not grant permission to add remote roots.
        self.dir = dir;
    }

    pub(crate) fn verify_staged_depth<H: HashKind>(
        &self,
        store: &ObjectStore<H>,
        boundary: &Boundary<H>,
        mut roots: Vec<Id<H>>,
    ) -> Result<()> {
        // Deepening exposes old roots even when no tracking tip moved. A
        // blob filter never authorizes skipping a commit or a tree.
        roots.extend(boundary.original.iter().copied().filter(|id| !boundary.current().contains(id)));
        self.verify_staged_roots(store, boundary, &roots, &[])
    }

    fn partial(&self) -> bool {
        self.receive.promisor.is_some() || self.existing_promises
    }

    fn verify_staged_roots<H: HashKind>(
        &self,
        store: &ObjectStore<H>,
        boundary: &Boundary<H>,
        roots: &[Id<H>],
        stops: &[Id<H>],
    ) -> Result<()> {
        let partial = self.partial();
        let mut promises = promises::Promises::new(store, ());
        boundary.verify_objects(store, roots, stops, |id, kind| {
            Ok(partial && kind == fori_core::ObjectKind::Blob && promises.promised(id, kind)?)
        })
    }

    // Only an explicit -k/--keep may create a marker on a reused pack.
    // Clones and the unpack threshold protect newly installed packs only.
    pub(crate) fn explicit_keep(&mut self, requested: bool) {
        self.receive.explicit_keep = requested;
    }

    pub(crate) fn plumbing_keep(&mut self, lock: bool) -> bool {
        // A zero unpack limit separates indexing (-k) from pinning (-k -k).
        if self.unpack_limit == 0 && !lock {
            self.receive.keep = None;
        }
        self.receive.keep.is_some()
    }

    pub(crate) fn strict(&self) -> bool {
        self.receive.strict
    }

    pub(crate) fn thin(&mut self, enabled: bool) {
        self.receive.fix_thin = enabled;
    }

    pub(crate) fn update_shallow(&mut self) {
        self.source = Source::UpdateShallow;
    }

    pub(crate) fn clone_source(&mut self, reject_shallow: bool) {
        self.source = if reject_shallow { Source::RejectShallow } else { Source::Clone };
    }

    /// A missing-blob request cannot use the commit tips as proof that
    /// their trees are complete. Fetch only the specified raw IDs.
    pub(crate) fn missing_blobs(&mut self) {
        self.algorithm = Algorithm::Noop;
        self.filter = BlobFilter::OMIT;
        self.keep = Keep::Always;
        self.promisor(Vec::new());
    }

    pub(crate) fn promisor(&mut self, marker: Vec<u8>) {
        self.receive.promisor = Some(marker);
    }
}

mod filter;
mod promises;
pub(crate) use filter::Omissions;

// Version zero ignores unknown extensions. Enabling version one would
// make that same repository unreadable on the very next invocation.
pub(crate) fn check_upgrade(config: &fori_repo::Config) -> Result<()> {
    if config.integer("core.repositoryformatversion", 0)? == 0 {
        for (src, key, _) in config.entries() {
            if src.scope == fori_repo::Scope::Local
                && let Some(name) = key.strip_prefix(b"extensions.")
                && !matches!(name, b"noop" | b"preciousobjects" | b"partialclone" | b"worktreeconfig")
            {
                eprintln!(
                    "error: cannot upgrade repository format: unknown extension {}",
                    String::from_utf8_lossy(name)
                );
                return Err(Error::invalid("unable to upgrade repository format to support partial clone"));
            }
        }
    }
    Ok(())
}

pub(crate) fn blob_filter(value: &[u8]) -> Result<BlobFilter> {
    BlobFilter::parse(value)
}

pub(crate) fn register(ctx: &Context<'_>, name: &[u8], filter: BlobFilter, auto: bool) -> Result<()> {
    use crate::config::LocalPair::{Check, ReplaceAll};
    let key = |suffix: &[u8]| [b"remote.".as_slice(), name, suffix].concat();
    let default = key(b".partialclonefilter");
    if ctx.repo.config.entries().any(|(_, k, _)| k == default) {
        return Ok(());
    }
    // A staged transfer can outlive a remote edit. Never bind its promises
    // to a replacement URL or publish only part of the format upgrade.
    let url = key(b".url");
    let promisor = key(b".promisor");
    let format = b"core.repositoryformatversion";
    let registered = super::promisor::registered(ctx, name)?;
    let upgrade = !registered && ctx.repo.config.integer("core.repositoryformatversion", 0)? == 0;
    let value = if auto { "auto".to_owned() } else { filter.to_string() };
    crate::config::set_local_checked(
        ctx,
        &[
            Check(&url),
            Check(b"extensions.partialclone"),
            if upgrade { ReplaceAll(format, Some(b"1")) } else { Check(format) },
            if registered { Check(&promisor) } else { ReplaceAll(&promisor, Some(b"true")) },
            ReplaceAll(&default, Some(value.as_bytes())),
        ],
    )
}

pub(crate) fn options<'a, 'out, H: HashKind>(ctx: &'a Context<'out>, keep: bool) -> Result<Options<'a, 'out>> {
    let storage = ctx.storage()?;
    let config = &ctx.repo.config;
    let mut options = ReceiveOptions {
        strict: config.boolean("fetch.fsckobjects", config.boolean("transfer.fsckobjects", false)?)?,
        fix_thin: true,
        // Git fetch-pack.c:add_index_pack_keep_option.
        keep: Some(
            format!(
                "fetch-pack {} on {}",
                std::process::id(),
                fori_repo::hostname().unwrap_or_else(|| "localhost".into()).to_string_lossy()
            )
            .into_bytes(),
        ),
        fsync_method: storage.fsync_method,
        fsync_pack: storage.fsync_pack,
        fsync_index: storage.fsync_pack_metadata,
        workers: storage.pack_threads,
        no_reverse_index: !storage.write_reverse_index,
        compression: Some(storage.loose_compression),
        index_v1: match config.integer("pack.indexversion", 2)? {
            0 | 1 => true,
            2 => false,
            _ => return Err(Error::invalid("invalid pack.indexVersion")),
        },
        ..Default::default()
    };
    options.fsck.modules = Some(crate::index_pack::modules);
    if options.strict {
        options.fsck.configure::<H>(FsckScope::Fetch, &ctx.cwd, config.entries().map(|(_, k, v)| (k, v)))?;
    }
    let limit = config.integer("fetch.unpacklimit", -1)?;
    let limit = if limit < 0 { config.integer("transfer.unpacklimit", 100)? } else { limit };
    let unpack_limit = u32::try_from(limit).unwrap_or(100);
    Ok(Options {
        dir: &ctx.repo.layout.common_dir,
        ctx,
        config,
        pack_guards: Default::default(),
        receive: options,
        algorithm: Algorithm::parse(ctx)?,
        filter: BlobFilter::OMIT,
        filtered_plumbing: None,
        from_promisor: false,
        protect_local: false,
        connectivity: None,
        borrowed: false,
        refetch: false,
        deepen_backfill: false,
        existing_promises: false,
        checkout_commit: None,
        promisor_clone: false,
        warn_no_common: !keep,
        keep: if keep { Keep::Always } else { Keep::Threshold(unpack_limit) },
        unpack_limit,
        source: Source::Fetch,
    })
}

// Keep the original cut reserved during installation without preparing a
// replacement file when the transfer only depends on the existing roots.
pub(crate) enum ShallowLock<'a, H: HashKind> {
    Guard(fori_core::ClosedLock),
    Write(crate::effects::shallow::Prepared<'a, H>),
}

impl<'a, H: HashKind> ShallowLock<'a, H> {
    pub(crate) fn take(boundary: &'a Boundary<H>, write: bool) -> Result<Self> {
        if write {
            crate::effects::shallow::prepare(boundary).map(Self::Write)
        } else {
            crate::effects::shallow::guard(boundary).map(Self::Guard)
        }
    }

    pub(crate) fn finish(self, store: &ObjectStore<H>) -> Result<()> {
        match self {
            Self::Guard(lock) => lock.unlock(),
            Self::Write(prepared) => prepared.commit(store),
        }
    }
}

/// Recheck the staged pack against the real destination, not the staging
/// store's alternates. Honor the destination's original unpack policy.
pub(crate) fn install_staged<H: HashKind>(
    opts: &Options<'_, '_>,
    store: &ObjectStore<H>,
    pack: &ReceivedPack<H>,
    path: &std::path::Path,
) -> Result<Option<ReceivedPack<H>>> {
    let boundary = Boundary::<H>::open(opts.dir, None)?;
    let file = std::fs::File::open(path).map_err(|e| Error::io("open staged pack", path, e))?;
    let mut options = opts.receive.clone();
    let keep = opts.keep.required(pack.count);
    if !keep {
        options.keep = None;
    }
    let loose = !keep && !options.strict && options.promisor.is_none();
    options.retain_loose = loose;
    let incoming = store.receive(file, &options)?;
    let mut links = boundary.links(store);
    let verified = if options.promisor.is_some() {
        // Only the destination, not the scratch store, owns local dependencies.
        let mut local = promises::LocalLinks::new(&mut links, promises::LocalMode::Plumbing(boundary.current()));
        let verified = incoming.verify(&mut local)?;
        local.repack(opts, store, &verified)?;
        verified
    } else if opts.existing_promises {
        incoming.verify(&mut promises::Promises::new(store, &mut links))?
    } else {
        incoming.verify(&mut links)?
    };
    if loose {
        verified.install_loose()?;
        Ok(None)
    } else {
        Ok(Some(verified.install()?))
    }
}

pub(crate) fn fetch<H: HashKind>(
    options: &Options<'_, '_>,
    session: Download<H>,
    depth: Option<Depth>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    tips: impl Iterator<Item = Id<H>>,
) -> Result<Option<ReceivedPack<H>>> {
    fetch_seeded(options, session, depth, refs, store, tips, Vec::new())
}

pub(crate) fn fetch_seeded<H: HashKind>(
    options: &Options<'_, '_>,
    session: Download<H>,
    depth: Option<Depth>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    tips: impl Iterator<Item = Id<H>>,
    seeds: Vec<Id<H>>,
) -> Result<Option<ReceivedPack<H>>> {
    let haves = Haves::seeded(seeds);
    fetch_with_haves(options, session, depth, refs, store, tips, &haves)
}

pub(crate) fn fetch_with_haves<H: HashKind>(
    options: &Options<'_, '_>,
    session: Download<H>,
    depth: Option<Depth>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    tips: impl Iterator<Item = Id<H>>,
    haves: &Haves<H>,
) -> Result<Option<ReceivedPack<H>>> {
    receive(options, session, depth, refs, store, (tips.collect(), Sources::Ids), haves)?.into_pack()
}

pub(crate) struct Plumbing<'a, H: HashKind> {
    pub(crate) selected: &'a [(&'a [u8], Id<H>)],
    pub(crate) listing: &'a super::map::Listing<H>,
    pub(crate) verbose: bool,
    pub(crate) shallow_tips: std::collections::HashSet<Id<H>>,
}

pub(crate) fn fetch_pack<H: HashKind>(
    options: &Options<'_, '_>,
    session: Download<H>,
    depth: Option<Depth>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    advertised: Plumbing<'_, H>,
) -> Result<(Option<ReceivedPack<H>>, bool)> {
    let haves = Haves::seeded(Vec::new());
    let tips = advertised.selected.iter().map(|(_, id)| *id).collect();
    match receive(options, session, depth, refs, store, (tips, Sources::Advertised(advertised)), &haves)? {
        Receipt::DepthRejected(installed, error) => {
            eprintln!("fatal: {error}\nerror: remote did not send all necessary objects");
            Ok((installed.into_pack(), false))
        }
        receipt => Ok((receipt.into_pack()?, true)),
    }
}

pub(crate) enum Installation<H: HashKind> {
    AlreadyHere,
    InstalledLoose,
    InstalledPack(ReceivedPack<H>),
}

impl<H: HashKind> Installation<H> {
    fn into_pack(self) -> Option<ReceivedPack<H>> {
        match self {
            Self::InstalledPack(pack) => Some(pack),
            Self::AlreadyHere | Self::InstalledLoose => None,
        }
    }
}

pub(crate) enum Receipt<H: HashKind> {
    Success(Installation<H>),
    Shallow(Installation<H>, Vec<Id<H>>),
    MissingPrerequisites,
    Incomplete(Error),
    DepthRejected(Installation<H>, Error),
}

impl<H: HashKind> Receipt<H> {
    // Staged and by-ID fetches need the pack keep, not the storage choice.
    pub(crate) fn into_pack(self) -> Result<Option<ReceivedPack<H>>> {
        match self {
            Self::Success(installed) => Ok(installed.into_pack()),
            Self::Shallow(_, _) => Err(Error::invalid("shallow roots are not allowed to be updated")),
            Self::MissingPrerequisites => Err(Error::invalid("bundle prerequisite check failed")),
            Self::Incomplete(error) | Self::DepthRejected(_, error) => Err(error),
        }
    }
}

pub(crate) fn report_want<H: HashKind>(store: &ObjectStore<H>, name: &[u8], id: &Id<H>) -> Result<()> {
    report_selection(name, id, store.stored(id)?);
    Ok(())
}

fn report_selection<H: HashKind>(name: &[u8], id: &Id<H>, local: bool) {
    let state = if local { "already have" } else { "want" };
    eprintln!("{state} {id} ({})", String::from_utf8_lossy(name));
}

pub(crate) fn unadvertised<H: HashKind>(id: Id<H>) -> Error {
    Error::invalid(format!("Server does not allow request for unadvertised object {id}"))
}

pub(crate) fn try_fetch<H: HashKind>(
    options: &Options<'_, '_>,
    (session, listing): (Download<H>, Option<&super::map::Listing<H>>),
    depth: Option<Depth>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    (rows, empty): (&mut [super::updates::Mapped<'_, H>], Id<H>),
    haves: &Haves<H>,
) -> Result<Receipt<H>> {
    // fetch-pack sorts by advertised name; keep the update and FETCH_HEAD order intact.
    let mut wanted: Vec<_> = rows.iter_mut().filter(|row| !row.virtual_tree(empty)).collect();
    // transport_fetch_refs skips unchanged destinations, but sends the whole
    // map if all destinations match (notably an explicit filter refresh).
    if options.refetch && wanted.iter().any(|row| row.old != Some(row.new)) {
        wanted.retain(|row| row.old != Some(row.new));
    }
    wanted.sort_unstable_by_key(|row| row.source);
    // Keep the selected names through want-ref negotiation: an unchanged alias
    // of a wanted object is not itself a request to follow that alias.
    let tips = wanted.chunk_by(|a, b| a.source == b.source).map(|group| group[0].new).collect();
    receive(options, session, depth, refs, store, (tips, Sources::Mapped(wanted, listing)), haves)
}

pub(crate) struct Haves<H: HashKind> {
    // Mapped negotiation seeds are not physical connectivity stops.
    seeds: Vec<Id<H>>,
    restricted: Option<Vec<Id<H>>>,
    include: negotiate::Offers<H>,
}

impl<H: HashKind> Haves<H> {
    pub(crate) fn resolve(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        restrict: &[Vec<u8>],
        include: &[Vec<u8>],
    ) -> Result<Self> {
        let restricted = (!restrict.is_empty())
            .then(|| negotiate::resolve(ctx, store, restrict.iter().map(Vec::as_slice), false))
            .transpose()?;
        let include = negotiate::resolve(ctx, store, include.iter().map(Vec::as_slice), true)?;
        Ok(Self { seeds: Vec::new(), restricted, include: negotiate::Offers::includes(include)? })
    }

    pub(crate) fn seeded(seeds: Vec<Id<H>>) -> Self {
        Self { seeds, restricted: None, include: Default::default() }
    }

    pub(crate) fn backfill(
        &mut self,
        store: &ObjectStore<H>,
        rows: &[super::updates::Mapped<'_, H>],
        empty: Id<H>,
    ) -> Result<()> {
        // Git builtin/fetch.c:backfill_tags includes unpublished tips even under a restriction.
        for row in rows {
            if !row.virtual_tree(empty) && store.header(&row.new)?.0 == fori_core::ObjectKind::Commit {
                self.seeds.push(row.new);
                self.include.insert(row.new)?;
            }
        }
        Ok(())
    }
}

enum Sources<'a, 'b, H: HashKind> {
    Ids,
    Advertised(Plumbing<'a, H>),
    Mapped(Vec<&'a mut super::updates::Mapped<'b, H>>, Option<&'a super::map::Listing<H>>),
}

// A changed cut disqualifies the private view during planning and invalidates
// a previously accepted dependency at publication. Other errors propagate.
pub(crate) fn verify_reused<H: HashKind>(
    options: &Options<'_, '_>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    tips: &[Id<H>],
    cut: &[Id<H>],
) -> Result<bool> {
    // options.dir may hold the private, sorted seed rather than the live cut.
    let boundary = Boundary::open(&options.ctx.repo.layout.common_dir, None)?;
    if boundary.original != cut {
        return Ok(false);
    }
    // A local tip in a partial repository is not a complete subtree. Check
    // each missing blob against actual marked packs in this store.
    let stops = if options.algorithm == Algorithm::Noop || options.partial() {
        Vec::new()
    } else {
        let mut excluded = ranges::groups::Exclusions::default();
        excluded.push(options.ctx, b"--exclude-hidden=fetch")?;
        local_haves(options, refs, store, &excluded, &[])?
    };
    options.verify_staged_roots(store, &boundary, tips, &stops)?;
    Ok(true)
}

fn local_haves<H: HashKind>(
    options: &Options<'_, '_>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    excluded: &ranges::groups::Exclusions,
    seeds: &[Id<H>],
) -> Result<Vec<Id<H>>> {
    // A single ordered scan avoids reopening all remaining loose refs for
    // each page. Multiple ref names can point at the same negotiation tip.
    let mut haves: std::collections::HashSet<_> = seeds.iter().copied().collect();
    // rev-list --exclude-hidden=fetch --all filters HEAD by its own name,
    // independently of the branch it may resolve to.
    if matches!(options.source, Source::Fetch | Source::UpdateShallow) && !excluded.excludes(b"HEAD") {
        haves.extend(refs.resolve(fori_refs::RefName::new(b"HEAD")?)?.id);
    }
    for prefix in [b"refs/heads/".as_slice(), b"refs/remotes/"] {
        refs.display_pages(prefix, &mut |page| {
            haves.extend(page.rows().filter(|r| r.symbolic.is_none() && !excluded.excludes(r.name)).map(|r| r.id));
            Ok(())
        })?;
    }
    let mut haves: Vec<_> = haves.into_iter().collect();
    haves.sort_unstable();
    // A concurrent repack can remove its temporary files even after
    // negotiation. Never offer such a tip or use it to stop connectivity.
    let mut stored = Vec::new();
    store.probe(&haves, &mut stored)?;
    let mut stored = stored.into_iter();
    haves.retain(|_| stored.next() == Some(true));
    Ok(haves)
}

fn receive<H: HashKind>(
    options: &Options<'_, '_>,
    session: Download<H>,
    depth: Option<Depth>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    (mut wants, sources): (Vec<Id<H>>, Sources<'_, '_, H>),
    Haves { seeds, restricted, include }: &Haves<H>,
) -> Result<Receipt<H>> {
    let (rows, plumbing, listing) = match sources {
        Sources::Ids => (Vec::new(), None, None),
        Sources::Mapped(rows, listing) => (rows, None, listing),
        Sources::Advertised(request) => {
            let listing = request.listing;
            (Vec::new(), Some(request), Some(listing))
        }
    };
    let advertised = plumbing.as_ref().map_or(&[][..], |p| p.selected);
    let source_count = wants.len();
    // Git fetch-pack.c sorts the advertised refs by name, not OID.
    // A clone already provides them in that order (HEAD first). Changing
    // the order by hash also changes the server's pack traversal.
    if !rows.is_empty() || !advertised.is_empty() || matches!(options.source, Source::Clone | Source::RejectShallow) {
        // fetch-pack sends one want per distinct source on a full wire refresh.
        if !options.refetch || !matches!(session, Download::Wire(_)) {
            let mut seen = std::collections::HashSet::with_capacity(wants.len());
            wants.retain(|id| seen.insert(*id));
        }
    } else {
        wants.sort_unstable();
        wants.dedup();
    }
    let aliases = !rows.is_empty() && wants.len() < source_count;
    let mut boundary = Boundary::<H>::open(options.dir, depth.clone())?;
    if options.from_promisor && !matches!(session, Download::Wire(_)) {
        return Err(Error::unsupported("promisor fetch-pack without a wire session"));
    }
    let partial_pack = options.filtered_plumbing.is_some() || options.from_promisor;
    if partial_pack && (session.shallow() || !boundary.original.is_empty() && options.source == Source::Clone) {
        return Err(Error::unsupported("filtered fetch-pack with shallow history"));
    }
    let partial_depth = partial_pack && depth.is_some();
    let registered = partial_depth && crate::fsck::has_promisor(options.ctx)?;
    // A filter that omits commits can omit the very cut we must validate.
    if partial_depth
        && (registered || options.source == Source::Clone)
        && options.filtered_plumbing.is_some_and(|policy| policy.parents)
    {
        return Err(Error::unsupported("promised shallow commits in fetch-pack"));
    }
    let ordinary = options.source == Source::Fetch && depth.is_none();
    let updating = options.source == Source::UpdateShallow && depth.is_none();
    let check_objects = options.receive.promisor.is_none();
    let mut promises = promises::Promises::new(store, ());
    let mut promised = |id: &Id<H>, kind| Ok(options.existing_promises && promises.promised(id, kind)?);
    let mut excluded = ranges::groups::Exclusions::default();
    let hide = options.config.raw("fetch.hiderefs").is_some() || options.config.raw("transfer.hiderefs").is_some();
    if hide {
        excluded.push(options.ctx, b"--exclude-hidden=fetch")?;
    }
    // Never use a wire offer (including a peeled tag or alternate) as proof of closure.
    let negotiate = !options.refetch && options.algorithm != Algorithm::Noop;
    // connected.c omits --all on depth requests. An existing ref can point
    // into the very history whose completeness we must establish.
    let physical = if rows.is_empty() { seeds.as_slice() } else { &[] };
    let haves =
        if negotiate && depth.is_none() { local_haves(options, refs, store, &excluded, physical)? } else { Vec::new() };
    // A partial repository's own refs are not proof of a complete subtree.
    let stops = if options.existing_promises { &[][..] } else { &haves[..] };
    // Use the captured cut for both the local walk and the request, without
    // disturbing the original file order used for the publication check.
    let shallow: Vec<_> = boundary.current().iter().copied().collect();
    let local = matches!(options.source, Source::Fetch | Source::UpdateShallow);
    let trust = if local
        && !rows.is_empty()
        && check_objects
        && !partial_pack
        && !options.existing_promises
        && !options.protect_local
        && !options.borrowed
        && matches!(session, Download::Wire(_))
        && options.config.get("transfer.connectivitycheck").is_none_or(|s| s.eq_ignore_ascii_case(b"full"))
        && !options.dir.join("info/grafts").try_exists().unwrap_or(true)
        && !ranges::replacements::<H>(options.ctx)?.has_replacements()
    {
        Some(super::connect::Snapshot::capture(options.ctx, store, refs, depth.is_none())?)
    } else {
        None
    };
    let mut walk = negotiate::Walk::new(options.ctx, store, refs, &shallow, local && negotiate);
    let mut common = None;
    // --refetch applies a new filter to existing history: neither a local
    // tip nor a negotiated common commit implies that its blobs are present.
    if depth.is_none() && !options.refetch && !options.deepen_backfill {
        let mut present = Vec::new();
        store.probe(&wants, &mut present)?;
        if ordinary || updating {
            // A visible tag or custom ref may already name the exact wanted object.
            let mut local = std::collections::HashSet::new();
            if check_objects
                && !options.existing_promises
                && wants.iter().zip(&present).any(|(id, found)| *found && haves.binary_search(id).is_err())
            {
                refs.display_pages(b"refs/", &mut |page| {
                    local.extend(page.rows().filter(|row| !excluded.excludes(row.name)).map(|row| row.id));
                    Ok(())
                })?;
            }
            for (&id, found) in wants.iter().zip(&mut present) {
                if !*found || !options.existing_promises && (haves.binary_search(&id).is_ok() || local.contains(&id)) {
                    continue;
                }
                *found = if check_objects {
                    let verified = if let Some(trust) = &trust {
                        trust.verify(options.ctx, store, boundary.current(), &[id], None)
                    } else {
                        boundary.verify_objects(store, &[id], stops, &mut promised)
                    };
                    match verified {
                        Ok(()) => true,
                        Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => false,
                        Err(e) => return Err(e),
                    }
                } else {
                    boundary.connected(store, id, &haves)?
                };
            }
        }
        // Porcelain can skip transport if the entire map connects. Once
        // it needs a pack, fetch-pack wants even stored tips outside COMPLETE.
        let verbose = plumbing.as_ref().is_some_and(|p| p.verbose);
        if let Some(listing) = listing
            && (plumbing.is_some() || matches!(session, Download::Wire(_)))
            && (verbose || present.contains(&true) && (plumbing.is_some() || present.contains(&false)))
        {
            common = Some(negotiate::complete(
                &mut walk,
                listing,
                (&wants, &mut present),
                seeds,
                verbose,
                options.algorithm,
            )?);
        }
        if options.borrowed && !check_objects {
            // No incoming pack can vouch for a tip satisfied entirely by the cache.
            let local = wants.iter().zip(&present).filter_map(|(&id, &found)| found.then_some(id)).collect::<Vec<_>>();
            boundary.verify_objects(store, &local, &[], |_, _| Ok(false))?;
        }
        let mut present = present.into_iter();
        wants.retain(|_| !present.next().unwrap_or(false));
    }
    if !options.refetch && plumbing.as_ref().is_some_and(|p| p.verbose) {
        let requested: std::collections::HashSet<_> = wants.iter().copied().collect();
        for (name, id) in advertised {
            report_selection(name, id, !requested.contains(id));
        }
    }
    if wants.is_empty() {
        session.finish().map_err(transport_error)?;
        return Ok(Receipt::Success(Installation::AlreadyHere));
    }
    let mut session = match session {
        Download::Wire(session) => session,
        Download::Helper(batch) => {
            if !boundary.original.is_empty() || !check_objects {
                return Err(Error::unsupported("helper fetch into shallow or filtered repository"));
            }
            let (pack, roots) = batch.fetch(&wants)?;
            if !roots.is_empty() && depth.is_none() {
                return Err(Error::invalid("unexpected helper shallow roots"));
            }
            for root in roots {
                boundary.change(root, true).map_err(transport_error)?;
            }
            let prepared = depth.is_some().then(|| crate::effects::shallow::prepare(&boundary)).transpose()?;
            let incoming = store.receive(pack, &options.receive)?;
            let verified = incoming.verify_tips(&mut boundary.links(store), &wants)?;
            let installed = verified.install()?;
            boundary.verify_objects(store, &wants, &[], &mut promised)?;
            if let Some(prepared) = prepared {
                prepared.commit(store)?;
            }
            return Ok(Receipt::Success(Installation::InstalledPack(installed)));
        }
        Download::Bundle(source) => {
            // transport.c:fetch_refs_from_bundle always runs index-pack,
            // including for small packs and thin incremental bundles.
            if !source.verify_prerequisites(store, options.dir)? {
                return Ok(Receipt::MissingPrerequisites);
            }
            let mut receive = options.receive.clone();
            receive.fix_thin = true;
            receive.keep = None;
            let incoming = store.receive(source.pack, &receive)?;
            let verified = if options.existing_promises {
                incoming.verify_tips(&mut promises::Promises::new(store, &mut boundary.links(store)), &wants)?
            } else {
                incoming.verify_tips(&mut boundary.links(store), &wants)?
            };
            let installed = verified.install()?;
            if check_objects {
                boundary.verify_objects(store, &wants, stops, &mut promised)?;
            }
            return Ok(Receipt::Success(Installation::InstalledPack(installed)));
        }
    };
    let named = session.supports_want_ref() && !(rows.is_empty() && advertised.is_empty());
    if named {
        // A name and a literal ID may refer to the same advertised tip. Keep
        // the literal want even if the server resolves that name differently.
        let mut literal = std::collections::HashSet::new();
        let requested: std::collections::HashSet<_> = wants.iter().copied().collect();
        let mapped = rows.iter().map(|row| (row.source, row.new));
        for (name, id) in mapped.chain(advertised.iter().copied()).filter(|(_, id)| requested.contains(id)) {
            if name == b"HEAD" || name.starts_with(b"refs/") {
                session.want_ref(name).map_err(transport_error)?;
            } else {
                literal.insert(id);
            }
        }
        wants.retain(|id| literal.remove(id));
    } else if aliases || wants.len() < advertised.len() {
        // Probe closure once per ID, but send one wire want per selected
        // name. Multiple destinations of one source are still one want.
        let missing: std::collections::HashSet<_> = wants.drain(..).collect();
        let mapped = rows.chunk_by(|a, b| a.source == b.source).map(|group| group[0].new);
        wants.extend(mapped.chain(advertised.iter().map(|(_, id)| *id)).filter(|id| missing.contains(id)));
    }
    if options.receive.fix_thin {
        session.request_thin();
    }
    // Legacy remote-http runs fetch-pack without clone's keep flag.
    let keep = if session.http_legacy() && matches!(options.source, Source::Clone | Source::RejectShallow) {
        Keep::Threshold(options.unpack_limit)
    } else {
        options.keep
    };
    // --from-promisor controls pack installation, not the wire filter.
    let filtered = (options.filtered_plumbing.is_some()
        || options.receive.promisor.is_some() && !options.from_promisor)
        && session.supports_filter();
    // Seeded tag backfills and plumbing calls have no mapped rows. Their
    // unpublished tips are not local refs for marking negative trees.
    let mark_boundary = ordinary
        && !rows.is_empty()
        && !hide
        && !filtered
        && seeds.is_empty()
        && !options.borrowed
        && !options.protect_local
        && !options.from_promisor;
    let accept_boundary = options.source != Source::Fetch;
    if !session.shallow.is_empty() && options.source == Source::RejectShallow {
        return Err(Error::invalid("source repository is shallow, reject to clone."));
    }
    // With an explicit depth the RPC returns the relevant boundary. The
    // server's own shallow roots may be far outside the requested history.
    let explicit_http_depth = session.http_legacy() && depth.is_some();
    // Defer peeling and alternate enumeration until there is something to transfer.
    let mut offers = if negotiate {
        // The connectivity capture already visited the ordinary refs. Its
        // HEADs and alternates are separate from this ordered negotiation list.
        let scanned = trust.as_ref().filter(|_| !hide && depth.is_none()).map(|v| v.ref_tips.as_slice());
        negotiate::offers(options.ctx, store, refs, restricted.as_deref(), seeds, scanned)?
    } else {
        Vec::new()
    };
    let mut known = if negotiate
        && depth.is_none()
        && let Some(listing) = listing
    {
        match common {
            Some(ids) => ids,
            None if restricted.is_some() => {
                negotiate::complete(&mut walk, listing, (&[], &mut []), seeds, false, options.algorithm)?
            }
            None => negotiate::common_tips(&mut walk, listing, &offers, options.algorithm)?,
        }
    } else {
        negotiate::Known::default()
    };
    let unfiltered = !session.shallow.is_empty() && !explicit_http_depth;
    // Filters constrain the pack, not the history walk. Raw hydration
    // requests have no walk and clones use their own reference window.
    let rounds = local && (session.supports_rounds() || session.stateful_rounds() && include.fits_legacy_batch());
    let direct = !rounds
        && (filtered
            || depth.is_some()
            || !boundary.original.is_empty()
            || accept_boundary && session.supports_depth());
    if unfiltered || !rounds {
        negotiate::prepend_common(&mut walk, std::mem::take(&mut known).tips, &mut offers, options.algorithm)?;
    }
    let borrowed_window = options.borrowed && (depth.is_some() || filtered) && session.supports_rounds();
    let legacy_window = direct && session.stateful_rounds() && local;
    let shallow_window =
        direct && !shallow.is_empty() && plumbing.is_some() && (session.supports_rounds() || session.stateful_rounds());
    let reference_window = (borrowed_window || shallow_window) && offers.len() < negotiate::INITIAL_FLUSH;
    if negotiate && (legacy_window || reference_window) {
        // A deepening fetch does not mark advertised commits complete.
        let known = (!legacy_window || depth.is_none()).then_some(&session);
        negotiate::initial_window(known, &mut walk, options.algorithm, &mut offers, include)?;
    }
    let filter = filtered.then_some(options.filter);
    let unbatched = if direct { !legacy_window && !shallow_window } else { !include.fits_legacy_batch() };
    if (session.http_legacy() || session.stateful_rounds() && unbatched) && offers.len() > 1 {
        negotiate::order_legacy(&session, &mut walk, &mut offers, depth.is_some())?;
    }
    if !include.is_empty() && (unfiltered || direct) {
        offers.retain(|id| !include.contains(id));
        offers.splice(..0, include.iter());
    }
    let links = if filtered && !unfiltered {
        // Only a mapped fetch may request bases. Raw lazy wants must not recurse.
        Check::Filtered { trees: options.filter.omits_trees(), mapped: !rows.is_empty() }
    } else {
        Check::Normal
    };
    let change = |id, add| {
        if depth.is_none() && shallow.is_empty() && options.source == Source::RejectShallow {
            return Err(std::io::Error::other("source repository is shallow, reject to clone."));
        }
        if updating || ordinary { boundary.source_change(id, add) } else { boundary.change(id, add) }
    };
    let stream = if unfiltered {
        for id in std::mem::take(&mut session.shallow) {
            boundary.change(id, true).map_err(transport_error)?;
        }
        session.fetch(&wants, &offers).map_err(transport_error)?
    } else if direct {
        let direct_v2 = session.supports_rounds();
        if legacy_window && offers.len() < negotiate::INITIAL_FLUSH {
            fori_core::trace::number("negotiation_v0_v1", "total_rounds", 0);
        }
        let stream =
            session.fetch_with(&wants, &offers, &shallow, depth.clone(), filter, change).map_err(transport_error)?;
        if direct_v2 {
            // This path sends wants and done together, bypassing the negotiating queue.
            fori_core::trace::number("negotiation_v2", "total_rounds", 1);
        }
        stream
    } else {
        negotiate::start_with(
            session,
            walk,
            options.algorithm,
            negotiate::Request { wants: &wants, known, shallow: &shallow, depth: depth.as_ref(), filter },
            &offers,
            include,
            change,
        )?
    };
    if options.warn_no_common && stream.no_common() {
        eprintln!("warning: no common commits");
    }
    if named {
        // fetch-pack prints the advertisement but verifies the resolved pack tips.
        for &(name, _) in advertised {
            if let Some(hex) = stream.wanted(name) {
                wants.push(Id::parse(hex)?);
            }
        }
        for row in rows {
            if let Some(hex) = stream.wanted(row.source) {
                row.new = Id::parse(hex)?;
                row.check_tracking()?;
                wants.push(row.new);
            }
        }
    }
    if named || aliases || options.refetch || !advertised.is_empty() {
        wants.sort_unstable();
        wants.dedup();
    }
    if options.borrowed && !check_objects && boundary.changed() {
        return Err(Error::unsupported("filtered clone reference with shallow source"));
    }
    if updating || ordinary && boundary.changed() {
        boundary.exclude_complete(store)?;
    }
    let write_cut = !ordinary && !updating && (depth.is_some() || !boundary.original.is_empty());
    let guard_cut = partial_pack && (ordinary || updating) && !boundary.original.is_empty();
    let lock = (write_cut || guard_cut).then(|| ShallowLock::take(&boundary, write_cut)).transpose()?;
    if write_cut && (check_objects || partial_depth) {
        // Deepening exposes parents even when the wanted tip is an existing ref.
        wants.extend(boundary.original.iter().copied().filter(|id| !boundary.current().contains(id)));
    }
    let installed = if let Some(policy) = options.filtered_plumbing.filter(|_| filtered && !unfiltered) {
        install(options, store, &boundary, stream, keep, &wants, Check::Plumbing(policy))?
    } else if check_objects && (trust.is_some() || ordinary || updating || write_cut || boundary.changed()) {
        let mut links = boundary.links(store);
        let check = if trust.is_some() { Check::RefConnectivity(&mut links) } else { Check::Track(&mut links) };
        let installed = match install(options, store, &boundary, stream, keep, &wants, check) {
            Err(error) if matches!(error.reason(), fori_core::Reason::Missing(_)) => {
                return Ok(Receipt::Incomplete(error));
            }
            result => result?,
        };
        // Only our own keep protects the verified pack from concurrent retirement.
        let stops = if options.existing_promises || depth.is_some() { &[][..] } else { &haves[..] };
        let kept = matches!(&installed, Installation::InstalledPack(pack) if pack.kept);
        let result = if let Some(trust) = trust {
            trust.verify(options.ctx, store, boundary.current(), &wants, links.deferred)
        } else {
            boundary.verify_frontier(
                store,
                kept.then_some(links),
                &wants,
                stops,
                (mark_boundary, options.existing_promises),
                promised,
            )
        };
        if let Err(error) = result {
            if matches!(error.reason(), fori_core::Reason::Missing(_)) {
                return Ok(Receipt::Incomplete(error));
            }
            return Err(error);
        }
        installed
    } else {
        install(options, store, &boundary, stream, keep, &wants, links)?
    };
    if let Some(lock) = lock {
        // A valid filtered pack need not connect the proposed history. Like
        // fetch-pack, retain its receipt but discard the cut and all tip results.
        if write_cut && partial_depth && options.source != Source::Clone {
            let check =
                boundary.verify_objects(store, &wants, &[], |id, kind| Ok(registered && promises.promised(id, kind)?));
            if let Err(error) = check {
                if matches!(error.reason(), fori_core::Reason::Missing(_)) {
                    return Ok(Receipt::DepthRejected(installed, error));
                }
                return Err(error);
            }
        }
        lock.finish(store)?;
        if write_cut {
            return Ok(Receipt::Success(installed));
        }
    }
    // Rejected shallow updates apply to mapped refs, not fetch-pack's
    // advertisement receipts. Without --update-shallow it writes no refs or cut.
    if ordinary && plumbing.is_none() && boundary.changed() {
        let mut rejected = Vec::new();
        for &id in &wants {
            if !boundary.connected(store, id, &haves)? {
                rejected.push(id);
            }
        }
        if !rejected.is_empty() {
            return Ok(Receipt::Shallow(installed, rejected));
        }
    }
    if updating && let Some(request) = plumbing {
        if boundary.changed() {
            // Only IDs supplied by the caller and verified in this response count.
            let tips = wants.into_iter().filter(|id| request.shallow_tips.contains(id));
            let filtered_parents = options.filtered_plumbing.is_some_and(|policy| policy.parents);
            boundary.retain_requested(store, tips, filtered_parents)?;
            if boundary.changed() {
                crate::effects::shallow::prepare(&boundary)?.commit(store)?;
            }
        }
    } else if (updating || accept_boundary && depth.is_none() && boundary.original.is_empty())
        && let Some(prepared) = boundary.prepare_clone(store)?
    {
        prepared.commit(store)?;
    }
    Ok(Receipt::Success(installed))
}

// Only a negotiated filter or a filtered bundle can promise absent tree links.
pub(crate) struct TreePromises<'a, C>(pub(crate) &'a mut C);
impl<H: HashKind, C: Connectivity<H>> Connectivity<H> for TreePromises<'_, C> {
    fn received(&mut self, id: Id<H>, kind: fori_core::ObjectKind, body: Option<&[u8]>) {
        self.0.received(id, kind, body);
    }

    fn shallow_cut(&self, commit: &Id<H>) -> bool {
        self.0.shallow_cut(commit)
    }

    fn local_link(&mut self, id: &Id<H>) {
        self.0.local_link(id);
    }

    fn check(&mut self, id: &Id<H>, expected: fori_core::ObjectKind) -> Result<()> {
        match self.0.check(id, expected) {
            Err(e)
                if expected == fori_core::ObjectKind::Tree && matches!(e.reason(), fori_core::Reason::Missing(_)) =>
            {
                Ok(())
            }
            result => result,
        }
    }

    fn check_parent(&mut self, commit: &Id<H>, parent: &Id<H>) -> Result<()> {
        self.0.check_parent(commit, parent)
    }
}

// Clone verifies and fills this commit's root tree before publishing any refs.
struct CheckoutTree<'a, C> {
    links: &'a mut C,
    commit: &'a [u8],
    selected: bool,
}

impl<H: HashKind, C: Connectivity<H>> Connectivity<H> for CheckoutTree<'_, C> {
    fn received(&mut self, id: Id<H>, kind: fori_core::ObjectKind, body: Option<&[u8]>) {
        self.selected = kind == fori_core::ObjectKind::Commit && id.as_bytes() == self.commit;
        self.links.received(id, kind, body);
    }

    fn check(&mut self, id: &Id<H>, expected: fori_core::ObjectKind) -> Result<()> {
        if self.selected { TreePromises(self.links).check(id, expected) } else { self.links.check(id, expected) }
    }

    fn check_parent(&mut self, commit: &Id<H>, parent: &Id<H>) -> Result<()> {
        self.links.check_parent(commit, parent)
    }
}

#[test]
fn tree_promises_only_cover_missing_tree_links() -> Result<()> {
    use fori_core::{ObjectKind, Reason, Sha1};
    struct Missing;
    impl Connectivity<Sha1> for Missing {
        fn check(&mut self, id: &Id<Sha1>, _: ObjectKind) -> Result<()> {
            Err(Reason::Missing(id.to_string()).into())
        }
    }
    let id = Id::<Sha1>::null();
    assert!(Missing.check(&id, ObjectKind::Tree).is_err());
    let mut links = TreePromises(&mut Missing);
    assert!(links.check(&id, ObjectKind::Tree).is_ok());
    assert!(links.check(&id, ObjectKind::Blob).is_err());
    assert!(links.check_parent(&id, &id).is_err());
    let mut missing = Missing;
    let mut blobs = filter::FilterLinks::new(&mut missing, Omissions::parse(BlobFilter::OMIT)?);
    assert!(blobs.check(&id, ObjectKind::Blob).is_ok());
    assert!(blobs.check(&id, ObjectKind::Tree).is_err());
    assert!(blobs.check_parent(&id, &id).is_err());

    let head = Id::<Sha1>::parse(b"1111111111111111111111111111111111111111")?;
    let mut links = CheckoutTree { links: &mut Missing, commit: head.as_bytes(), selected: false };
    assert!(links.check(&id, ObjectKind::Tree).is_err());
    links.received(head, ObjectKind::Commit, None);
    assert!(links.check(&id, ObjectKind::Tree).is_ok());
    assert!(links.check_parent(&head, &id).is_err());
    assert!(links.check(&id, ObjectKind::Blob).is_err());
    links.received(id, ObjectKind::Commit, None);
    assert!(links.check(&id, ObjectKind::Tree).is_err());
    links.received(head, ObjectKind::Tree, None);
    assert!(links.check(&id, ObjectKind::Tree).is_err());
    Ok(())
}

fn fetch_diagnostic<H: HashKind>(error: Error) -> Error {
    if let fori_core::Reason::Corrupt(key) = error.reason()
        && key != "nulInHeader"
    {
        let description = fori_odb::Inspection::<H>::diagnostic(&error, &[]);
        if description != *key {
            return Error::corrupt(description);
        }
    }
    error
}

impl Options<'_, '_> {
    fn download_pack<'a, H: HashKind>(
        &self,
        store: &'a ObjectStore<H>,
        expected: Id<H>,
        url: &[u8],
    ) -> Result<fori_odb::Received<'a, H>> {
        use std::io::{Read, Seek, SeekFrom};
        if crate::clone::bundles::origin(url).is_none() || url.contains(&b'\\') {
            return Err(Error::invalid("invalid packfile URL"));
        }
        super::check_url(self.config, url)?;
        let mut settings = super::http::authenticated(self.config, &self.ctx.cwd, url)?;
        settings.follow = 0;
        let mut download = crate::effects::download::Download::bundle()?;
        download.receive(settings, &self.ctx.cwd, url).map_err(transport_error)?;
        let mut file = download.file();
        let mut trailer = H::Bytes::default();
        file.seek(SeekFrom::End(-(trailer.as_ref().len() as i64)))
            .and_then(|_| file.read_exact(trailer.as_mut()))
            .and_then(|_| file.rewind())
            .map_err(transport_error)?;
        if trailer.as_ref() != expected.as_bytes() {
            return Err(Error::invalid("pack downloaded from URI does not match expected hash"));
        }
        // The receiver recomputes the checksum before installation. URI packs are never thin.
        let mut options = self.receive.clone();
        options.fix_thin = false;
        let incoming = store.receive(file, &options).map_err(fetch_diagnostic::<H>)?;
        download.finish()?;
        Ok(incoming)
    }
}

pub(crate) fn http_fetch(ctx: &mut Context<'_>, args: &[std::ffi::OsString]) -> Result<crate::ExitStatus> {
    use fori_core::{Format, Sha1, Sha256};
    use std::os::unix::ffi::OsStrExt;
    let args: Vec<_> = args.iter().map(|s| s.as_bytes()).collect();
    let [hash, rest @ .., url] = args.as_slice() else { return Ok(crate::ExitStatus::Usage) };
    if *hash == b"--packfile" {
        return Ok(crate::ExitStatus::Usage);
    }
    let Some(hash) = hash.strip_prefix(b"--packfile=") else { return Err(Error::unsupported("dumb HTTP fetch")) };
    let [b"--index-pack-arg=index-pack", b"--index-pack-arg=--stdin", extra @ ..] = rest else {
        return Err(Error::unsupported("HTTP pack indexer"));
    };
    let keep = match extra {
        [] => false,
        [b"--index-pack-arg=--keep"] => true,
        _ => return Err(Error::unsupported("HTTP pack arguments")),
    };
    fn run<H: HashKind>(ctx: &mut Context<'_>, hash: &[u8], url: &[u8], keep: bool) -> Result<crate::ExitStatus> {
        let mut opts = options::<H>(ctx, keep)?;
        opts.receive.keep = keep.then(Vec::new);
        opts.receive.explicit_keep = keep;
        let store = ctx.objects::<H>()?;
        let result = opts.download_pack(&store, Id::parse(hash)?, url)?.verify(&mut &store)?.install()?;
        if let Some(guard) = result.guard {
            guard.persist();
        }
        ctx.line(
            format!("{}\t{}", if result.kept { "keep" } else { "pack" }, result.checksum.hex().as_str()).as_bytes(),
        )?;
        Ok(crate::ExitStatus::Success)
    }
    match ctx.repo.layout.format {
        Format::Sha1 => run::<Sha1>(ctx, hash, url, keep),
        Format::Sha256 => run::<Sha256>(ctx, hash, url, keep),
    }
}

enum Check<'a, 'b, H: HashKind> {
    Normal,
    Plumbing(Omissions),
    Filtered { trees: bool, mapped: bool },
    Track(&'a mut super::shallow::Links<'b, H>),
    RefConnectivity(&'a mut super::shallow::Links<'b, H>),
}

fn install<'a, H: HashKind>(
    options: &Options<'_, '_>,
    store: &'a ObjectStore<H>,
    boundary: &'a Boundary<H>,
    mut stream: fori_net::session::Pack,
    keep: Keep,
    wants: &[Id<H>],
    check: Check<'_, 'a, H>,
) -> Result<Installation<H>> {
    // Choose the installation mode from the transmitted count, before
    // resolving thin bases. The receiver still checks the entire header.
    use std::io::Read;
    let mut header = [0u8; 12];
    stream.read_exact(&mut header).map_err(transport_error)?;
    let count = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    let keep = keep.required(count);
    let loose = !keep && !options.receive.strict && options.receive.promisor.is_none();
    // Only index-pack performs a requested self-containment check. Do not
    // turn a small loose transfer into a packed one to get a result.
    let single_pack = stream.uris.is_empty();
    let check_pack = !loose && options.connectivity.is_some() && single_pack;
    if options.from_promisor && !stream.uris.is_empty() {
        return Err(Error::unsupported("promisor fetch-pack with packfile URIs"));
    }
    let mut unpack;
    let receive = if !keep || check_pack {
        unpack = options.receive.clone();
        unpack.strict |= check_pack;
        if !keep {
            unpack.keep = None;
            // fetch-pack writes sought names only when it receives a keep.
            // Otherwise index-pack leaves the empty promisor marker in place.
            if let Some(marker) = &mut unpack.promisor {
                marker.clear();
            }
            unpack.retain_loose = loose;
        }
        &unpack
    } else {
        &options.receive
    };
    let report = stream.local_progress && keep && count != 0;
    let uris = std::mem::take(&mut stream.uris);
    let incoming = store.receive(header.as_slice().chain(&mut stream), receive)?;
    stream.finish().map_err(|e| match e.kind() {
        std::io::ErrorKind::Other => Error::io("finish upload", "remote", e),
        _ => transport_error(e),
    })?;
    // Keep all URI packs private until the last response has arrived intact.
    let mut staged = Vec::with_capacity(uris.len());
    for (hash, uri) in uris {
        staged.push(options.download_pack(store, Id::parse(&hash)?, &uri)?);
    }
    for pack in staged {
        let result = pack.verify(&mut &*store)?.install()?;
        options.pack_guards.borrow_mut().extend(result.guard);
    }
    let plumbing = match check {
        Check::Plumbing(policy) if !check_pack => Some(policy),
        _ => None,
    };
    let tree_promises = matches!(check, Check::Filtered { trees: true, .. });
    let checkout = options.checkout_commit.filter(|_| matches!(check, Check::Filtered { mapped: false, .. }));
    let mapped = matches!(check, Check::Filtered { mapped: true, .. });
    let recover = |ids: &mut dyn Iterator<Item = Id<H>>| {
        if !options.existing_promises && !mapped {
            return Ok(None);
        }
        let bases = promises::Promises::new(store, ()).delta_bases(ids)?;
        if super::promisor::ensure(options.ctx, store, bases)? {
            return options.ctx.objects().map(Some);
        }
        Ok(None)
    };
    let filtered = matches!(check, Check::Filtered { .. });
    let mut untracked;
    let links = match check {
        Check::Track(links) => {
            if keep {
                links.track(wants);
            }
            links
        }
        Check::RefConnectivity(links) => {
            if !receive.strict && single_pack {
                links.deferred = Some(Default::default());
            }
            links
        }
        _ => {
            untracked = boundary.links(store);
            &mut untracked
        }
    };
    let protect = options.from_promisor || options.protect_local;
    let fresh_blobless = options.source == Source::Clone
        && filtered
        && !mapped
        && !protect
        && !options.borrowed
        && !options.existing_promises
        && !check_pack
        && receive.promisor.is_some()
        && options.filter.to_string() == "blob:none";
    if fresh_blobless {
        // A fresh blobless clone names many omitted blobs. Check their
        // membership together while the completed pack is still private.
        links.batch_blobs();
    }
    let verified = if protect || options.borrowed && receive.promisor.is_some() {
        let mode = if protect {
            promises::LocalMode::Plumbing(boundary.current())
        } else {
            promises::LocalMode::Borrowed { filtered }
        };
        let mut local = promises::LocalLinks::new(links, mode);
        let result = if options.from_promisor {
            plumbing.unwrap_or_default().verify(incoming, &mut local, wants)
        } else if options.protect_local && tree_promises && !check_pack {
            // A promised tree is not a local protection root. Only waive
            // its absence after the underlying store has checked the link.
            incoming.verify_with_bases(&mut TreePromises(&mut local), Some(wants), recover)
        } else if options.protect_local {
            incoming.verify_with_bases(&mut local, Some(wants), recover)
        } else {
            incoming.verify_tips(&mut local, wants)
        };
        result.and_then(|verified| {
            local.repack(options, store, &verified)?;
            Ok(verified)
        })
    } else if options.existing_promises {
        incoming.verify_with_bases(&mut promises::Promises::new(store, &mut *links), Some(wants), recover)
    } else if let Some(policy) = plumbing {
        policy.verify(incoming, links, wants)
    } else if tree_promises && !check_pack {
        incoming.verify_with_bases(&mut TreePromises(links), Some(wants), recover)
    } else if let Some(commit) = checkout {
        incoming.verify_tips(&mut CheckoutTree { links, commit, selected: false }, wants)
    } else if fresh_blobless && options.promisor_clone && single_pack && boundary.current().is_empty() {
        incoming.verify_promisor_clone(links, wants)
    } else {
        incoming.verify_with_bases(links, Some(wants), recover)
    }
    .and_then(|verified| {
        links.finish_blobs(store)?;
        Ok(verified)
    })
    .map_err(fetch_diagnostic::<H>)?;
    if check_pack && let Some(result) = &options.connectivity {
        result.set(!links.external);
    }
    if report {
        // Report the verified wire count, not any local bases appended to a thin pack.
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), "Receiving objects: 100% ({count}/{count}), done.");
    }
    if loose {
        verified.install_loose()?;
        Ok(Installation::InstalledLoose)
    } else {
        Ok(Installation::InstalledPack(verified.install()?))
    }
}
