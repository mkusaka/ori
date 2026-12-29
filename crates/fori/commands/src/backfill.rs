//! Collect missing blobs before opening a transport. Without path filters,
//! a tree shared by many revisions needs scanning only once.
use crate::{
    Context, ExitStatus,
    effects::refs,
    ranges, revision,
    sparse_checkout::Rules,
    transfer::{self, receive},
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::TreeIter;
use fori_history::{Commit, Need, Options, Page};
use fori_odb::ObjectStore;
use fori_repo::Pathspec;
use std::{collections::HashSet, ffi::OsString, io::Read, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args),
        Format::Sha256 => execute::<Sha256>(ctx, args),
    }
}

fn execute<H: HashKind>(ctx: &Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let config = &ctx.repo.config;
    let mut sparse = config.boolean("core.sparsecheckout", false)?;
    let mut edges = true;
    let mut options = Options::default();
    let mut revisions = Vec::new();
    let mut stdin = false;
    let mut input = Vec::new();
    let mut args = args.iter();
    for arg in args.by_ref() {
        match arg.as_bytes() {
            b"--" => break,
            b"--sparse" => sparse = true,
            b"--no-sparse" => sparse = false,
            b"--include-edges" => edges = true,
            b"--no-include-edges" => edges = false,
            b"--first-parent" => options.first_parent = true,
            b"--objects" => (),
            b"--stdin" if stdin => return Err(Error::invalid("duplicate --stdin")),
            b"--stdin" => stdin = true,
            a if a.starts_with(b"--filter=blob:limit=") => {
                return Err(Error::invalid("cannot backfill with blob size limits"));
            }
            a if a.starts_with(b"--filter=tree:") => {
                let filter = a.strip_prefix(b"--filter=").unwrap_or_default();
                eprintln!("error: {} filter not supported by the path-walk API", String::from_utf8_lossy(filter));
                return Err(Error::invalid("cannot backfill with these filter options"));
            }
            a if a.starts_with(b"--since=") => {
                let text = a.strip_prefix(b"--since=@").ok_or_else(|| Error::unsupported("backfill since date"))?;
                options.since = Some(
                    std::str::from_utf8(text)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(|| Error::unsupported("backfill since date"))?,
                );
            }
            a => revisions.push(a),
        }
    }
    let paths = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, args.as_slice())?;
    if paths.needs_attributes() {
        return Err(Error::unsupported("backfill attribute pathspec"));
    }
    let rules = if sparse {
        let Some(rules) = Rules::open(ctx)? else {
            eprintln!("error: problem loading sparse-checkout");
            return Ok(ExitStatus::Failure);
        };
        Some(rules)
    } else {
        None
    };
    let store = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &store)?;
    let mut range = ranges::Range::default();
    if stdin {
        const LIMIT: u64 = 1 << 20;
        std::io::stdin().lock().take(LIMIT + 1).read_to_end(&mut input).map_err(|e| Error::io("read", "stdin", e))?;
        if input.len() as u64 > LIMIT {
            return Err(Error::unsupported("backfill revision input over 1 MiB"));
        }
        for line in input.split_inclusive(|&c| c == b'\n') {
            let rev = line.strip_suffix(b"\n").unwrap_or(line);
            if rev.is_empty() || rev.starts_with(b"-") || rev.contains(&0) || rev.ends_with(b"\r") {
                return Err(Error::unsupported("backfill expects one revision per line"));
            }
            revisions.push(rev);
        }
    }
    if revisions.is_empty() {
        revisions.push(b"HEAD");
    }
    for arg in revisions {
        if let Err(e) = range.add(ctx, &store, &mut history, arg) {
            if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "Needed a single revision") {
                return Err(Error::invalid(format!(
                    "ambiguous argument '{}': unknown revision or path not in the working tree.\nUse '--' to separate paths from revisions, like this:\n'git <command> [<revision>...] -- [<file>...]'",
                    String::from_utf8_lossy(arg)
                )));
            }
            return Err(e);
        }
    }
    // Edge hints come from excluded revisions, not the date cutoff.
    let boundary = edges && !range.negative.is_empty();
    let first_parent = options.first_parent;
    let mut walk = history.excluding(&range.tips, &range.negative, options)?;
    let mut page = Page::default();
    let mut roots = std::collections::BTreeSet::new();
    let mut seen = HashSet::new();
    let mut parents = HashSet::new();
    while walk.read_page(Need::Bodies, 128, &mut page)? {
        for (id, raw) in page.bodies() {
            let c = Commit::<H>::parse(raw)?;
            roots.insert(c.tree);
            if boundary {
                seen.insert(id);
                parents.extend(c.parents().take(if first_parent { 1 } else { usize::MAX }));
            }
        }
    }
    let mut buf = Vec::new();
    for id in parents.difference(&seen) {
        roots.insert(revision::tree(&store, *id, &mut buf)?);
    }
    let mut scan = Scan {
        store: &store,
        paths,
        rules,
        blobs: HashSet::new(),
        trees: HashSet::new(),
        path: Vec::new(),
        filtered: sparse || !args.as_slice().is_empty(),
        traced: (std::env::var_os("GIT_TRACE2_EVENT").is_some()
            || std::env::var_os("GIT_TRACE2_PERF").is_some()
            || config.raw("trace2.eventtarget").is_some()
            || config.raw("trace2.perftarget").is_some())
        .then(|| (HashSet::new(), 64 * 1024 * 1024)),
        remaining: 16_000_000,
    };
    for root in roots {
        scan.visit(root, 0)?;
    }
    if let Some((paths, _)) = scan.traced {
        fori_core::trace::number("path-walk", "paths", paths.len());
    }
    let mut ids: Vec<_> = scan.blobs.into_iter().collect();
    let mut present = Vec::new();
    store.probe(&ids, &mut present)?;
    let mut present = present.into_iter();
    ids.retain(|_| !present.next().unwrap_or(false));
    if ids.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if std::env::var_os("GIT_NO_LAZY_FETCH").is_some_and(|v| !matches!(v.as_bytes(), b"0" | b"false" | b"no" | b"off"))
    {
        return Err(Error::invalid("lazy fetching disabled; some objects may not be available"));
    }
    if ids.len() > 50_000 {
        return Err(Error::unsupported("backfill multiple batches"));
    }
    let mut promisor = None;
    for name in transfer::config::ordered_names(config) {
        let remote_name = std::str::from_utf8(name).map_err(|_| Error::unsupported("non-UTF-8 remote name"))?;
        if config.boolean(&format!("remote.{remote_name}.promisor"), false)?
            && promisor.replace(name).is_some_and(|prev| prev != name)
        {
            return Err(Error::unsupported("multiple promisor remotes"));
        }
    }
    let Some(name) = promisor else { return Err(Error::unsupported("backfill without a promisor remote")) };
    let remote = transfer::config::fetch_remote(config, Some(&ctx.repo.layout), Some(name))?;
    let refs = refs::store::<H>(ctx)?;
    let mut opts = receive::options::<H>(ctx, false)?;
    opts.missing_blobs();
    ids.sort_unstable();
    let peer = transfer::open_remote(config, ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.cwd), &remote)?;
    let session = peer.list::<H>(|_| Ok(())).map_err(transfer::transport_error)?;
    fori_core::trace::number("promisor", "fetch_count", ids.len());
    let _pack = receive::fetch(&opts, session, None, &*refs, &store, ids.into_iter())?;
    Ok(ExitStatus::Success)
}

struct Scan<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    paths: Pathspec,
    rules: Option<Rules>,
    blobs: HashSet<Id<H>>,
    trees: HashSet<Id<H>>,
    path: Vec<u8>,
    filtered: bool,
    traced: Option<(HashSet<Vec<u8>>, usize)>,
    remaining: usize,
}
impl<H: HashKind> Scan<'_, H> {
    // Count each path once across revisions, including the root directory.
    fn record_path(&mut self) {
        if let Some((paths, budget)) = &mut self.traced
            && !paths.contains(self.path.as_slice())
        {
            // Omit the metric rather than retaining arbitrarily many names.
            let Some(left) = budget.checked_sub(self.path.len().saturating_add(64)) else {
                self.traced = None;
                return;
            };
            *budget = left;
            paths.insert(self.path.clone());
        }
    }

    fn visit(&mut self, id: Id<H>, depth: u8) -> Result<()> {
        self.record_path();
        if !self.filtered && !self.trees.insert(id) {
            return Ok(());
        }
        if depth >= 100 {
            return Err(Error::unsupported("deep backfill tree"));
        }
        let mut raw = Vec::new();
        if self.store.read(&id, &mut raw)? != ObjectKind::Tree {
            return Err(Error::corrupt("invalid backfill tree"));
        }
        let prefix = self.path.len();
        for row in TreeIter::<H>::new(&raw) {
            self.remaining =
                self.remaining.checked_sub(1).ok_or_else(|| Error::unsupported("backfill tree expansion limit"))?;
            let row = row?;
            self.path.truncate(prefix);
            self.path.extend_from_slice(row.name);
            match row.item.mode {
                0o160000 => (),
                0o040000 => {
                    self.path.push(b'/');
                    if self.rules.as_ref().is_none_or(|r| r.descend(&self.path)) {
                        self.visit(row.item.id, depth + 1)?;
                    }
                }
                _ if self.rules.as_ref().is_none_or(|r| r.includes(&self.path))
                    && self.paths.matches(&self.path, None)? =>
                {
                    self.record_path();
                    self.blobs.insert(row.item.id);
                }
                _ => (),
            }
        }
        self.path.truncate(prefix);
        Ok(())
    }
}
