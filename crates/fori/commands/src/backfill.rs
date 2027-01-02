//! Collect missing blobs before opening a transport. Without path filters,
//! a tree shared by many revisions needs scanning only once.
use crate::{Context, ExitStatus, ranges, revision, sparse_checkout::Rules, transfer::promisor};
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
    let mut batch = None;
    let mut literals = false;
    let explicit = args.iter().any(|arg| arg == "--");
    let original = args;
    let mut args = args.iter();
    let paths: &[OsString];
    loop {
        let Some(arg) = args.next() else {
            paths = &[];
            break;
        };
        match arg.as_bytes() {
            b"--" => {
                paths = args.as_slice();
                break;
            }
            b"--end-of-options" if !literals => literals = true,
            a if !literals && (a == b"--min-batch-size" || a.starts_with(b"--min-batch-size=")) => {
                let raw = a.strip_prefix(b"--min-batch-size=").or_else(|| args.next().map(|s| s.as_bytes()));
                let Some(size) = raw.and_then(|s| revision::number(s).ok()) else {
                    eprintln!("error: option `min-batch-size' expects a non-negative integer");
                    return crate::help::usage_error(b"backfill");
                };
                batch = Some(size.clamp(1, 50_000));
            }
            a if !explicit && crate::rev_parse::implicit_path(ctx, a)? => {
                crate::rev_parse::verify_paths(ctx, args.clone().map(|s| s.as_bytes()))?;
                paths = &original[original.len() - args.len() - 1..];
                break;
            }
            a if literals => revisions.push(a),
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
    let filtered = !paths.is_empty();
    let paths = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, paths)?;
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
    let mut range = ranges::Range::quiet();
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
    if revisions.is_empty() && revision::head::<H>(&ctx.repo.layout)?.id.is_some() {
        revisions.push(b"HEAD");
    }
    for arg in revisions {
        if let Err(e) = range.add(ctx, &store, &mut history, arg) {
            if revision::is_missing(&e) {
                return Err(if explicit || arg.starts_with(b"^") {
                    Error::invalid(format!("bad revision '{}'", String::from_utf8_lossy(arg)))
                } else {
                    revision::unknown_argument(arg)
                });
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
        filtered: sparse || filtered,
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
    // Like builtin/backfill.c:download_batch, use the same remote order, depth
    // and quarantine checks as any other direct request for promised objects.
    let blobs = scan.blobs.into_iter().collect();
    if let Some(batch) = batch {
        for ids in promisor::missing(&store, blobs)?.chunks(batch) {
            promisor::ensure(ctx, &store, ids.to_vec())?;
        }
    } else {
        promisor::ensure(ctx, &store, blobs)?;
    }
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
