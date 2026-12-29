use crate::prune_packed::Stamp;
use crate::{Context, ExitStatus};
use fori_core::{Error, FileMode, Format, HashKind, Id, Lock, ObjectKind, Result, Sha1, Sha256, TempFile};
use fori_history::{BloomWrite, Graph, Peel, peel};
use fori_odb::{ObjectStore, PackIndex};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((action, args)) = args.split_first() else {
        eprintln!("error: need a subcommand");
        return Ok(usage());
    };
    match action.as_bytes() {
        b"write" => {
            fori_core::trace::mode("write");
            return write(ctx, args, None);
        }
        b"verify" => fori_core::trace::mode("verify"),
        _ => {
            eprintln!("error: unknown subcommand: `{}'", action.to_string_lossy());
            return Ok(usage());
        }
    }
    let mut dir = None;
    let mut shallow = false;
    let mut progress = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--shallow" => shallow = true,
            b"--no-shallow" => shallow = false,
            b"--progress" | b"--no-progress" => progress = arg == "--progress",
            b"--object-dir" => {
                let Some(path) = args.next() else { return Ok(ExitStatus::Usage) };
                dir = Some(path.as_os_str());
            }
            b"--" if args.len() == 0 => break,
            raw => {
                let Some(value) = raw.strip_prefix(b"--object-dir=") else { return Ok(ExitStatus::Usage) };
                dir = Some(OsStr::from_bytes(value));
            }
        }
    }
    let path = dir.map_or_else(|| ctx.repo.layout.objects_dir.clone(), |d| ctx.cwd.join(d));
    let path = path.canonicalize().map_err(|e| Error::io("resolve object directory", &path, e))?;
    match ctx.repo.layout.format {
        Format::Sha1 => verify(&ctx.objects::<Sha1>()?, &path, Check::Command { shallow, progress }),
        Format::Sha256 => verify(&ctx.objects::<Sha256>()?, &path, Check::Command { shallow, progress }),
    }
}

fn usage() -> ExitStatus {
    // Git builtin/commit-graph.c, builtin_commit_graph_usage.
    eprintln!(
        "usage: git commit-graph verify [--object-dir <dir>] [--shallow] [--[no-]progress]\n   or: git commit-graph write [--object-dir <dir>] [--append]\n                              [--split[=<strategy>]] [--reachable | --stdin-packs | --stdin-commits]\n                              [--changed-paths] [--[no-]max-new-filters <n>] [--[no-]progress]\n                              <split-options>\n"
    );
    ExitStatus::Usage
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Shape {
    Whole,
    Split,
    KeepLayers,
    Replace,
}

struct Options {
    shape: Shape,
    append: bool,
    reachable: bool,
    stdin_commits: bool,
    stdin_packs: bool,
    progress: bool,
    changed_paths: Option<bool>,
    multiple: usize,
    max_commits: usize,
    max_filters: i64,
    expire: Option<u64>,
    maintenance: Option<crate::maintenance::GraphTask>,
}

pub(super) fn check_layout(ctx: &Context<'_>, dir: &Path) -> Result<()> {
    if ctx.storage()?.shared_repository != 0 {
        return Err(Error::unsupported("shared commit-graph permissions"));
    }
    let info = dir.join("info");
    let split = info.join("commit-graphs");
    for path in [&info, &split] {
        match path.symlink_metadata() {
            Ok(m) if m.is_dir() => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(Error::unsupported("unexpected commit-graph directory")),
        }
    }
    if Stamp::get(&info.join("commit-graph"))?.is_some() && Stamp::get(&split.join("commit-graph-chain"))?.is_some() {
        return Err(Error::unsupported("overlapping commit-graph layouts"));
    }
    Ok(())
}

pub(super) fn gc(ctx: &Context<'_>, progress: bool) -> Result<ExitStatus> {
    let mode = if progress { "--progress" } else { "--no-progress" };
    write(ctx, &["--reachable".into(), mode.into()], None)
}

pub(super) fn maintain(ctx: &Context<'_>, task: crate::maintenance::GraphTask) -> Result<ExitStatus> {
    write(ctx, &["--split".into(), "--reachable".into()], Some(task))
}

fn defaults(ctx: &Context<'_>, maintenance: Option<crate::maintenance::GraphTask>) -> Result<Options> {
    Ok(Options {
        maintenance,
        shape: Shape::Whole,
        append: false,
        reachable: false,
        stdin_commits: false,
        stdin_packs: false,
        progress: false,
        changed_paths: None,
        multiple: 2,
        max_commits: 0,
        max_filters: ctx.repo.config.integer("commitgraph.maxnewfilters", -1)?,
        expire: None,
    })
}

/// Single-remote fetch supplies only the refs it updated. Without a graph
/// to extend (or for multi-remote fetch), seed the first layer from all refs.
pub(super) fn after_fetch<H: HashKind>(
    ctx: &Context<'_>,
    updated: Option<&[Id<H>]>,
    progress: bool,
) -> Result<ExitStatus> {
    let dir = &ctx.repo.layout.objects_dir;
    if !ctx.repo.config.boolean("core.commitgraph", true)? {
        return Ok(ExitStatus::Success);
    }
    let tips = updated.filter(|_| Graph::<H>::open_for_walk(dir).is_some());
    if tips.is_some_and(<[_]>::is_empty) {
        return Ok(ExitStatus::Success);
    }
    let opts = Options { shape: Shape::Split, reachable: tips.is_none(), progress, ..defaults(ctx, None)? };
    let _region = fori_core::trace::region("fetch", "write-commit-graph");
    generate(ctx, opts, dir, tips)
}

fn write(
    ctx: &Context<'_>,
    args: &[OsString],
    maintenance: Option<crate::maintenance::GraphTask>,
) -> Result<ExitStatus> {
    let mut opts = defaults(ctx, maintenance)?;
    let mut dir = ctx.repo.layout.objects_dir.clone();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--reachable" => opts.reachable = true,
            b"--no-reachable" => opts.reachable = false,
            b"--stdin-commits" => opts.stdin_commits = true,
            b"--stdin-packs" => opts.stdin_packs = true,
            b"--append" => opts.append = true,
            b"--no-append" => opts.append = false,
            b"--changed-paths" => opts.changed_paths = Some(true),
            b"--no-changed-paths" => opts.changed_paths = Some(false),
            b"--no-max-new-filters" => opts.max_filters = -1,
            b"--split" => opts.shape = Shape::Split,
            b"--split=no-merge" => opts.shape = Shape::KeepLayers,
            b"--split=replace" => opts.shape = Shape::Replace,
            b"--progress" | b"--no-progress" => opts.progress = arg == "--progress",
            b"--" if args.len() == 0 => break,
            raw => {
                let mut parts = raw.splitn(2, |&c| c == b'=');
                let key = parts.next().unwrap_or_default();
                let Some(value) = parts.next().or_else(|| args.next().map(|s| s.as_bytes())) else {
                    return Ok(ExitStatus::Usage);
                };
                let number = || {
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|s| s.parse::<usize>().ok())
                        .ok_or_else(|| Error::invalid("invalid graph option value"))
                };
                match key {
                    b"--object-dir" => dir = ctx.cwd.join(OsStr::from_bytes(value)),
                    b"--size-multiple" => {
                        opts.multiple = match number()? {
                            0 => 2,
                            n => n,
                        }
                    }
                    b"--max-commits" => opts.max_commits = number()?,
                    b"--expire-time" => {
                        let cutoff = match jiff::Timestamp::strptime("%Y-%m-%d %H:%M %:z", value) {
                            Ok(time) => {
                                u64::try_from(time.as_second()).map_err(|_| Error::invalid("graph expiration"))?
                            }
                            Err(_) => crate::prune::expiry(value)?,
                        };
                        opts.expire = (cutoff != 0).then_some(cutoff);
                    }
                    b"--max-new-filters" => {
                        let Some(n) = std::str::from_utf8(value).ok().and_then(|s| s.parse::<i32>().ok()) else {
                            eprintln!("error: option `max-new-filters' expects a numerical value");
                            return Ok(ExitStatus::Usage);
                        };
                        opts.max_filters = n.into();
                    }
                    _ => return Ok(ExitStatus::Usage),
                }
            }
        }
    }
    if [opts.stdin_commits, opts.stdin_packs, opts.reachable].into_iter().filter(|v| *v).count() > 1 {
        return Err(Error::invalid("conflicting commit-graph input options"));
    }
    let dir = dir.canonicalize().map_err(|e| Error::io("resolve object directory", &dir, e))?;
    match ctx.repo.layout.format {
        Format::Sha1 => generate::<Sha1>(ctx, opts, &dir, None),
        Format::Sha256 => generate::<Sha256>(ctx, opts, &dir, None),
    }
}

fn pack_tips<H: HashKind>(store: &ObjectStore<H>, path: &Path, tips: &mut Vec<Id<H>>) -> Result<()> {
    let bytes = fs::read(path).map_err(|e| Error::io("read pack index", path, e))?;
    let index = PackIndex::<H>::parse(path.with_extension("pack"), bytes)?;
    index.verify_checksum()?;
    let mut reader = store.reader();
    for row in 0..index.count() {
        let id = index.id(row)?;
        if reader.header(&id)?.0 == ObjectKind::Commit {
            tips.push(id);
        }
    }
    Ok(())
}

fn referenced<H: HashKind>(
    store: &ObjectStore<H>,
    refs: &dyn fori_refs::RefStore<H>,
    tips: &mut Vec<Id<H>>,
) -> Result<()> {
    let mut scratch = Vec::new();
    crate::ranges::ref_pages(refs, b"refs/", |page| {
        for row in page.rows() {
            let (id, kind) = peel(store, row.id, Peel::Tags, &mut scratch)?;
            if kind == ObjectKind::Commit {
                tips.push(id);
            }
        }
        Ok(())
    })
}

pub(super) fn needed<H: HashKind>(ctx: &Context<'_>, limit: usize) -> Result<bool> {
    if limit == 0 {
        return Ok(true);
    }
    let store = ctx.objects::<H>()?;
    let refs = crate::revision::refs::<H>(&ctx.repo.layout)?;
    let mut tips = Vec::new();
    referenced(&store, refs.as_ref(), &mut tips)?;
    let graph = if ctx.repo.config.boolean("core.commitgraph", true)? {
        Graph::<H>::open_for_walk(&ctx.repo.layout.objects_dir)
    } else {
        None
    };
    Graph::needs_layer(&store, &tips, graph.as_ref(), limit)
}

#[derive(Default)]
struct ChainFiles<H: HashKind> {
    local: Vec<(Id<H>, PathBuf, Stamp)>,
    borrowed: Vec<(PathBuf, Stamp)>,
    fixed_layers: usize,
}

impl<H: HashKind> ChainFiles<H> {
    fn load(&mut self, store: &ObjectStore<H>, dir: &Path, path: &Path) -> Result<Graph<H>> {
        let stamp = Stamp::get(path)?.ok_or_else(changed_graph)?;
        if stamp.len > 256 * 66 {
            return Err(Error::corrupt("oversized commit-graph chain"));
        }
        let list = fs::read(path).map_err(|e| Error::io("read graph chain", path, e))?;
        let graph = Graph::open_split_for_write(&list, |id| {
            for root in std::iter::once(dir).chain(store.dirs().filter(|root| *root != dir)) {
                let file = layer_path(&root.join("info/commit-graphs"), id);
                let Some(prior) = Stamp::get(&file)? else { continue };
                let data = fs::read(&file).map_err(|e| Error::io("read graph layer", &file, e))?;
                if root == dir {
                    self.local.push((id, file, prior));
                } else {
                    self.borrowed.push((file, prior));
                    self.fixed_layers = self.local.len() + self.borrowed.len();
                }
                return Ok(data);
            }
            Err(changed_graph())
        })?;
        graph.warn_incompatible_bloom(|message| eprintln!("{message}"));
        if !stamp.matches(path) {
            return Err(changed_graph());
        }
        if path.parent() != Some(dir.join("info/commit-graphs").as_path()) {
            self.borrowed.push((path.to_owned(), stamp));
        }
        Ok(graph)
    }
}

fn generate<H: HashKind>(
    ctx: &Context<'_>,
    opts: Options,
    dir: &Path,
    updated: Option<&[Id<H>]>,
) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    if !store.dirs().any(|d| d == dir) {
        return Err(Error::invalid("unknown object directory"));
    }
    let storage = ctx.storage()?;
    check_layout(ctx, dir)?;
    let cfg = &ctx.repo.config;
    let corrected = cfg.integer("commitgraph.generationversion", 2)? >= 2;
    let layout = &ctx.repo.layout;
    let refs = crate::revision::refs::<H>(layout)?;
    if !cfg.boolean("core.commitgraph", true)? {
        eprintln!("warning: attempting to write a commit-graph, but 'core.commitGraph' is disabled");
        return Ok(ExitStatus::Success);
    }
    for name in ["shallow", "info/grafts"] {
        let path = layout.common_dir.join(name);
        if path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
            return Ok(ExitStatus::Success);
        }
    }
    // Like Git's commit-graph builtin, write from the physical objects
    // even when replacement refs exist. Graph construction uses the raw
    // store, and walks applying replacements bypass the graph.
    let mut tips = Vec::new();
    let mut scratch = Vec::new();
    let packs = dir.join("pack");
    if let Some(updated) = updated {
        for &id in updated {
            let (commit, kind) = peel(&store, id, Peel::Tags, &mut scratch)?;
            if kind == ObjectKind::Commit {
                tips.push(commit);
            }
        }
    } else if opts.reachable {
        referenced(&store, refs.as_ref(), &mut tips)?;
    } else if opts.stdin_commits || opts.stdin_packs {
        let mut input = io::stdin().lock();
        let mut line = Vec::new();
        loop {
            line.clear();
            if input.read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0 {
                break;
            }
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            if opts.stdin_commits {
                let Some(id) = line.get(..2 * H::LEN).and_then(Id::from_hex) else {
                    eprintln!("error: unexpected non-hex object ID: {}", String::from_utf8_lossy(line));
                    return Ok(ExitStatus::Failure);
                };
                match peel(&store, id, Peel::Tags, &mut scratch) {
                    Ok((commit, ObjectKind::Commit)) => tips.push(commit),
                    Ok(_) => (),
                    Err(_) => {
                        eprintln!("error: invalid object: {id}");
                        return Ok(ExitStatus::Failure);
                    }
                }
            } else {
                let path = packs.join(OsStr::from_bytes(line));
                if line.contains(&b'/') || !line.ends_with(b".idx") || pack_tips(&store, &path, &mut tips).is_err() {
                    eprintln!("error: error adding pack {}", path.display());
                    return Ok(ExitStatus::Failure);
                }
            }
        }
    } else if packs.try_exists().map_err(|e| Error::io("stat", &packs, e))? {
        for item in fs::read_dir(&packs).map_err(|e| Error::io("read directory", &packs, e))? {
            let path = item.map_err(|e| Error::io("read directory", &packs, e))?.path();
            if path.extension().is_some_and(|ext| ext == "idx") && path.with_extension("pack").is_file() {
                pack_tips(&store, &path, &mut tips)?;
            }
        }
    }
    if opts.progress {
        let phase = if opts.stdin_commits || updated.is_some() {
            "Collecting commits from input"
        } else if opts.reachable {
            "Collecting referenced commits"
        } else {
            "Finding commits for commit graph"
        };
        let count =
            if opts.reachable { tips.iter().collect::<std::collections::HashSet<_>>().len() } else { tips.len() };
        eprintln!("{phase}: {count}, done.");
    }
    let info = dir.join("info");
    let single = info.join("commit-graph");
    let split_dir = info.join("commit-graphs");
    let chain = split_dir.join("commit-graph-chain");
    let split = opts.shape != Shape::Whole;
    let old_single = Stamp::get(&single)?;
    let old_chain = Stamp::get(&chain)?;
    if old_single.is_some() && old_chain.is_some() {
        return Err(changed_graph());
    }
    let target = if split { &chain } else { &single };
    // A whole rewrite derives its closure from the objects, not from the
    // old cache. Never reuse corrupt rows for --append or a chain update.
    let rebuild = old_single.is_some() && !split && !opts.append;
    let mut files = ChainFiles::default();
    let mut base = if old_chain.is_some() {
        Some(files.load(&store, dir, &chain)?)
    } else if old_single.is_some() {
        match Graph::<H>::open(dir) {
            Some(graph) if graph.verify_checksums() => Some(graph),
            Some(_) if rebuild => None,
            None if rebuild => {
                if let Err(err) = Graph::<H>::check_files(&store, dir, false) {
                    graph_error(&err);
                }
                None
            }
            Some(_) => return Err(Error::corrupt("invalid prior commit-graph checksum")),
            None => return Err(Error::corrupt("invalid commit-graph")),
        }
    } else if matches!(opts.shape, Shape::Split | Shape::KeepLayers) && store.dirs().next() == Some(dir) {
        // Whole graphs have no stable layer name. Only a published chain
        // can be the prefix of a fork's first local incremental graph.
        let mut inherited = None;
        for alternate in store.dirs().skip(1) {
            let path = alternate.join("info/commit-graphs/commit-graph-chain");
            if Stamp::get(&path)?.is_some() {
                inherited = Some(files.load(&store, dir, &path)?);
                break;
            }
        }
        inherited
    } else {
        None
    };
    if updated.is_some() && base.is_none() {
        // The previously observed graph disappeared before loading. Do
        // not publish an incomplete first layer from a single fetch.
        return Err(changed_graph());
    }
    let read = cfg.boolean("commitgraph.readchangedpaths", true)?;
    let version = cfg.integer("commitgraph.changedpathsversion", if read { -1 } else { 0 })?;
    if !(-1..=2).contains(&version) {
        eprintln!(
            "warning: attempting to write a commit-graph, but 'commitGraph.changedPathsVersion' ({version}) is not supported"
        );
        return Ok(ExitStatus::Success);
    }
    // Config false leaves existing filters alone. Only --no-changed-paths drops them.
    let changed = cfg.boolean("commitgraph.changedpaths", false)?
        || (version != 0 && base.as_ref().is_some_and(Graph::has_changed_paths));
    let mut filters = if opts.changed_paths.unwrap_or(changed) {
        let existing = base.as_ref().and_then(Graph::bloom_parameters);
        let mut settings = BloomWrite::new(match version {
            2 => 2,
            0 | 1 => 1,
            -1 => existing.map_or(1, |(v, _, _)| v),
            _ => return Err(Error::invalid("unsupported Bloom filter version")),
        });
        if let Some((_, hashes, bits)) = existing {
            settings.hashes = hashes;
            settings.bits = bits;
        } else {
            let setting = |key, default| -> Result<u32> {
                let Some(raw) = ctx.repo.local_env(key) else { return Ok(default) };
                let value = fori_repo::config_integer(raw.as_bytes())?;
                u32::try_from(value).map_err(|_| Error::invalid("invalid Bloom filter setting"))
            };
            settings.hashes = setting("GIT_TEST_BLOOM_SETTINGS_NUM_HASHES", settings.hashes)?;
            settings.bits = setting("GIT_TEST_BLOOM_SETTINGS_BITS_PER_ENTRY", settings.bits)?;
            settings.max_paths = setting("GIT_TEST_BLOOM_SETTINGS_MAX_CHANGED_PATHS", 512)? as usize;
        }
        if opts.max_filters >= 0 {
            if !opts.reachable && !opts.stdin_commits {
                return Err(Error::unsupported("pack-ordered Bloom filter budget"));
            }
            settings.limit =
                Some(usize::try_from(opts.max_filters).map_err(|_| Error::invalid("invalid filter limit"))?);
        }
        Some(settings)
    } else {
        None
    };
    if opts.append
        && let Some(graph) = &base
    {
        tips.extend(graph.commit_ids());
    }
    let previous = files.local;
    // A prior expiration grace period may have left unreferenced layers.
    // Snapshot them before publication, never sweep entries created later.
    let mut stale = Vec::new();
    if let Ok(entries) = fs::read_dir(&split_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "graph")
                && !previous.iter().any(|(_, prior, _)| *prior == path)
                && let Ok(Some(stamp)) = Stamp::get(&path)
                && opts.expire.map_or_else(|| stamp.expired(), |time| stamp.older_than_or_equal(time))
                && !marked(&path)
            {
                stale.push((path, stamp));
            }
        }
    }
    // Whole rewrites derive ancestry from objects. Keep the old graph only
    // as a source of filter bits indexed by the same immutable commit ID.
    let prior = if matches!(opts.shape, Shape::Replace | Shape::Whole) { base.take() } else { None };
    if let Some(settings) = &mut filters {
        settings.prior = prior.as_ref();
    }
    let Some(mut layer) = Graph::encode_layer_with_budget(&store, &tips, base.as_ref(), corrected, filters)? else {
        return Ok(ExitStatus::Success);
    };
    let new_commits = layer.count;
    if opts.progress {
        eprintln!("Computing commit graph generation numbers: 100% ({new_commits}/{new_commits}), done.");
        if filters.is_some() {
            eprintln!("Computing commit changed paths Bloom filters: 100% ({new_commits}/{new_commits}), done.");
        }
    }
    if opts.shape == Shape::Split {
        let mut count = layer.count;
        while let Some(graph) = base.as_ref() {
            if graph.layer_count() <= files.fixed_layers {
                break;
            }
            let prior = graph.tip_count();
            if prior > count.saturating_mul(opts.multiple) && (opts.max_commits == 0 || count <= opts.max_commits) {
                break;
            }
            count = count.checked_add(prior).ok_or_else(|| Error::invalid("too many commits"))?;
            base = base.take().and_then(|graph| graph.absorb_tip(&mut tips));
        }
        if count != layer.count {
            drop(layer);
            layer = Graph::encode_layer_with_budget(&store, &tips, base.as_ref(), corrected, filters)?
                .ok_or_else(|| Error::corrupt("empty merged graph"))?;
        }
    }
    if opts.maintenance.as_ref().is_some_and(|task| new_commits < task.threshold) {
        return Ok(ExitStatus::Success);
    }
    let _maintenance_lock = if let Some(run) = opts.maintenance.as_ref().and_then(|task| task.run) {
        let Some(lock) = run.acquire(ctx)? else { return Ok(ExitStatus::Success) };
        if run.child {
            crate::maintenance::background::release(None)?;
        }
        Some(lock)
    } else {
        None
    };
    let _task = opts.maintenance.map(|_| fori_core::trace::region("maintenance", "commit-graph"));
    let sync = storage.fsync_commit_graph.then_some(storage.fsync_method);
    let parent = if split { &split_dir } else { &info };
    fs::create_dir_all(parent).map_err(|e| Error::io("create directory", parent, e))?;
    let mut lock = Lock::take(target, FileMode::ReadOnly)?;
    // The old layout remains the active one until the replacement is
    // completely published. Hold its own writer lock across the switch.
    let retiring =
        if split { old_single.map(|stamp| (&single, stamp)) } else { old_chain.map(|stamp| (&chain, stamp)) };
    let _old_lock = retiring.map(|(path, _)| Lock::take(path, FileMode::ReadOnly)).transpose()?;
    if old_single != Stamp::get(&single)?
        || old_chain != Stamp::get(&chain)?
        || (old_single.is_some() && marked(&single))
        || retiring.is_some_and(|(path, _)| marked(path))
    {
        return Err(changed_graph());
    }
    for (path, stamp) in &files.borrowed {
        if !stamp.matches(path) {
            return Err(changed_graph());
        }
    }
    for (_, path, stamp) in &previous {
        if Stamp::get(path)? != Some(*stamp) {
            return Err(changed_graph());
        }
    }
    if split {
        if old_single.is_some()
            && let Some(graph) = &base
        {
            let id = graph.layer_ids().next().ok_or_else(changed_graph)?;
            let data = fs::read(&single).map_err(|e| Error::io("read graph", &single, e))?;
            if old_single != Stamp::get(&single)? {
                return Err(changed_graph());
            }
            install_layer(&split_dir, id, &data, sync)?;
        }
        install_layer(&split_dir, layer.checksum, &layer.bytes, sync)?;
        if let Some(base) = &base {
            for id in base.layer_ids() {
                writeln!(lock, "{id}").map_err(|e| Error::io("write graph chain", target, e))?;
            }
        }
        writeln!(lock, "{}", layer.checksum).map_err(|e| Error::io("write graph chain", target, e))?;
    } else {
        lock.write_all(&layer.bytes).map_err(|e| Error::io("write graph", target, e))?;
    }
    if let Some(method) = sync {
        fori_core::fsync_with(lock.file(), method).map_err(|e| Error::io("sync graph", target, e))?;
    }
    let installed = lock.file().metadata().map_err(|e| Error::io("stat graph lock", target, e))?;
    lock.commit()?;
    if let Some((path, stamp)) = retiring {
        let _replacement = Lock::take(target, FileMode::ReadOnly)?;
        let current = Stamp::get(target)?.ok_or_else(changed_graph)?;
        if current.device != installed.dev()
            || current.inode != installed.ino()
            || current.len != installed.len()
            || marked(path)
            || Stamp::get(path)? != Some(stamp)
        {
            return Err(changed_graph());
        }
        fs::remove_file(path).map_err(|e| Error::io("retire old graph layout", path, e))?;
    }
    // Do not race a writer starting just after commit(). Losing this lock
    // only postpones collection of unreferenced, immutable graph layers.
    if (!previous.is_empty() || !stale.is_empty())
        && let Ok(_guard) = Lock::take(target, FileMode::ReadOnly)
        && split_dir.symlink_metadata().is_ok_and(|meta| meta.is_dir())
    {
        // A whole graph supersedes the chain. Block a concurrent split
        // writer from adopting an orphan while we consider removing it.
        let _chain_guard = if !split && old_chain.is_none() {
            let Ok(guard) = Lock::take(&chain, FileMode::ReadOnly) else { return Ok(ExitStatus::Success) };
            if Stamp::get(&chain)?.is_some() {
                return Ok(ExitStatus::Success);
            }
            Some(guard)
        } else {
            None
        };
        let expected = base.iter().flat_map(Graph::layer_ids).chain([layer.checksum]);
        let published = if split && !files.borrowed.is_empty() {
            ChainFiles::<H>::default().load(&store, dir, &chain).is_ok_and(|g| g.layer_ids().eq(expected))
        } else {
            Graph::<H>::open(dir).is_some_and(|g| g.layer_ids().eq(expected) && g.verify_checksums())
        };
        if published {
            for (id, path, stamp) in previous {
                if (split && id == layer.checksum)
                    || base.as_ref().is_some_and(|g| g.layer_ids().any(|base| base == id))
                {
                    continue;
                }
                if !stamp.matches(&path) || marked(&path) {
                    continue;
                }
                // Grace starts when a layer leaves the chain, not when its
                // commits were first indexed.
                let now = std::time::SystemTime::now();
                if opts
                    .expire
                    .is_some_and(|time| now.duration_since(std::time::UNIX_EPOCH).is_ok_and(|t| t.as_secs() > time))
                {
                    if let Ok(file) = fs::File::open(&path)
                        && file.metadata().is_ok_and(|m| Stamp::from_metadata(&m) == stamp)
                    {
                        let _ = file.set_modified(now);
                    }
                } else if stamp.expired() {
                    stale.push((path, stamp));
                }
            }
            // A whole-to-split transition can adopt an orphan as its base.
            let live = base
                .iter()
                .flat_map(Graph::layer_ids)
                .chain([layer.checksum])
                .map(|id| layer_path(&split_dir, id))
                .collect::<std::collections::HashSet<_>>();
            for (path, stamp) in stale {
                if (!split || !live.contains(&path)) && !marked(&path) && stamp.matches(&path) {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }
    Ok(ExitStatus::Success)
}

fn marked(path: &Path) -> bool {
    !matches!(path.with_extension("keep").symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn changed_graph() -> Error {
    Error::invalid("commit-graph changed while preparing update")
}

fn layer_path<H: HashKind>(dir: &Path, id: Id<H>) -> PathBuf {
    dir.join(format!("graph-{id}.graph"))
}

fn install_layer<H: HashKind>(dir: &Path, id: Id<H>, data: &[u8], sync: Option<fori_core::FsyncMethod>) -> Result<()> {
    let path = layer_path(dir, id);
    if Stamp::get(&path)?.is_some() {
        if fs::read(&path).map_err(|e| Error::io("read graph", &path, e))? != data {
            return Err(Error::corrupt("existing graph differs"));
        }
        return Ok(());
    }
    let mut temp = TempFile::new(dir, FileMode::ReadOnly)?;
    temp.write_all(data).map_err(|e| Error::io("write graph", &path, e))?;
    if let Some(method) = sync {
        fori_core::fsync_with(temp.file(), method).map_err(|e| Error::io("sync graph", &path, e))?;
    }
    temp.persist_new(&path)
}

pub(super) enum Check {
    Command { shallow: bool, progress: bool },
    Fsck { progress: bool },
}

fn graph_error(err: &Error) {
    if let fori_core::Reason::Io { path, source, .. } = err.reason() {
        eprintln!("error: Could not open '{}': {source}", path.display());
    } else {
        eprintln!("error: {err}");
    }
}

pub(super) fn verify<H: HashKind>(store: &ObjectStore<H>, dir: &Path, check: Check) -> Result<ExitStatus> {
    let shallow = matches!(check, Check::Command { shallow: true, .. });
    if !store.dirs().any(|d| d == dir) {
        return Err(Error::invalid("unknown object directory"));
    }
    if matches!(check, Check::Command { .. }) && !dir.join("info/commit-graph").exists() {
        let chain = dir.join("info/commit-graphs/commit-graph-chain");
        if chain.metadata().is_ok_and(|stat| stat.len() > 0 && stat.len() < (2 * H::LEN) as u64) {
            eprintln!("warning: commit-graph chain file too small");
            eprintln!("fatal: could not open commit-graph chain '{}': Invalid argument", chain.display());
            return Ok(ExitStatus::Fatal);
        }
    }
    let report = match Graph::<H>::check_files(store, dir, shallow) {
        Ok(report) => report,
        Err(err) => {
            graph_error(&err);
            return Ok(ExitStatus::Failure);
        }
    };
    if let Some(warning) = &report.chain_warning {
        // fsck loads the graph for its walk and again for verification.
        if matches!(check, Check::Fsck { .. }) {
            eprintln!("{warning}");
        }
        eprintln!("{warning}");
    }
    let count = report.checked_commits;
    if matches!(check, Check::Command { progress: true, .. } | Check::Fsck { progress: true }) && count != 0 {
        eprintln!("Verifying commits in commit graph: 100% ({count}/{count}), done.");
    }
    if !report.checksums_match {
        eprintln!("the commit-graph file has incorrect checksum and is likely corrupt");
    }
    if let Some(parent) = report.invalid_parent {
        eprintln!("fatal: invalid parent position {parent}");
        return Ok(ExitStatus::Fatal);
    }
    if let Some(problem) = report.problem {
        eprintln!("{problem}");
        return Ok(ExitStatus::Failure);
    }
    if !report.complete && count != 0 {
        eprintln!("error: one or more commit-graph chain files could not be loaded");
    }
    let code = u8::from(!report.complete) | (u8::from(!report.checksums_match) << 1);
    Ok(if code == 0 { ExitStatus::Success } else { ExitStatus::Code(code) })
}
