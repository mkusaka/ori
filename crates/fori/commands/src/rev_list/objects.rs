use super::filter::Rules;
use super::omitted::Omitted;
use super::{Listing, output_error, ranges, revision};
use crate::Context;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::TreeIter;
use fori_history::{Commit, History, Need, Page, Tag};
use fori_odb::ObjectStore;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum Missing {
    #[default]
    Error,
    Allow,
    Promisor,
    Print,
    Info,
}

fn object_path(ctx: &Context<'_>, name: &[u8]) -> Result<Vec<u8>> {
    let (base, path) = revision::split_path(name);
    let path = match (base, path) {
        (b"", Some([b'0'..=b'3', b':', path @ ..])) => path,
        (_, Some(path)) => path,
        _ => return Ok(Vec::new()),
    };
    Ok(revision::revision_path(ctx, path)?.into_owned())
}

fn bitmap_boundary(ctx: &Context<'_>) -> Result<bool> {
    if let Some(value) = std::env::var_os("GIT_TEST_PACK_USE_BITMAP_BOUNDARY_TRAVERSAL") {
        return fori_repo::config_boolean(Some(value.as_encoded_bytes()));
    }
    let config = &ctx.repo.config;
    config.boolean("pack.usebitmapboundarytraversal", config.boolean("feature.experimental", false)?)
}

// A display store can also locate objects by multi-pack index even if
// an individual .idx entry is damaged. Keep ordinary hits header-free.
pub(super) fn present<H: HashKind>(store: &ObjectStore<H>, id: &Id<H>) -> Result<bool> {
    if store.contains(id)? {
        return Ok(true);
    }
    match store.header(id) {
        Ok(_) => Ok(true),
        Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

struct Pending<H: HashKind> {
    item: fori_diff::Item<H>,
    name: std::ops::Range<usize>,
    base: usize,
    depth: usize,
}

pub(super) fn packs<H: HashKind>(store: &ObjectStore<H>, marker: Option<&str>) -> Result<Vec<fori_odb::PackIndex<H>>> {
    let mut indexes = Vec::new();
    for dir in store.dirs() {
        let pack = dir.join("pack");
        let entries = match std::fs::read_dir(&pack) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("list", &pack, e)),
        };
        for entry in entries {
            let path = entry.map_err(|e| Error::io("list", &pack, e))?.path();
            if path.extension().is_some_and(|ext| ext == "idx") && path.with_extension("pack").is_file() {
                if marker.is_some_and(|ext| !path.with_extension(ext).is_file()) {
                    continue;
                }
                let bytes = std::fs::read(&path).map_err(|e| Error::io("read", &path, e))?;
                indexes.push(fori_odb::PackIndex::parse(path.with_extension("pack"), bytes)?);
            }
        }
    }
    Ok(indexes)
}

struct Absent {
    serial: usize,
    kind: Option<ObjectKind>,
    info: Vec<u8>,
}

pub(super) struct Objects<'p, H: HashKind> {
    boundary: Option<&'p super::promisor::Boundary<H>>,
    max_depth: usize,
    selection: Option<Rules>,
    provided: HashSet<Id<H>>,
    omitted: Option<Omitted<H>>,
    depths: HashMap<Id<H>, usize>,
    sparse_paths: HashSet<(Id<H>, Vec<u8>)>,
    pending: Vec<Pending<H>>,
    names_buf: Vec<u8>,
    seen: HashMap<Id<H>, ObjectKind>,
    pub(super) packs: Vec<fori_odb::PackIndex<H>>,
    pub(super) roots: Vec<Id<H>>,
    pub(super) edges: Vec<Id<H>>,
    // Tags and paths share command-line order. A named ref may still need peeling.
    direct: Vec<(Id<H>, Option<ObjectKind>, Vec<u8>)>,
    missing: Missing,
    fetch_missing: bool,
    missing_only: bool,
    absent: BTreeMap<Id<H>, Absent>,
    path: Vec<u8>,
    paths: Vec<Vec<u8>>,
    patterns: Option<std::sync::Arc<fori_repo::Pathspec>>,
    bytes: Vec<u8>,
    names: bool,
    nul: bool,
    count: bool,
    total: usize,
    pub(super) ids: Option<Vec<Id<H>>>,
}
impl<'p, H: HashKind> Objects<'p, H> {
    pub(super) fn prepare(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        list: &mut Listing<'_>,
        range: &mut ranges::Range<H>,
        history: &mut History<'_, H>,
        boundary: Option<&'p super::promisor::Boundary<H>>,
    ) -> Result<Self> {
        if list.sides && list.count {
            return Err(Error::invalid("marked counting and '--objects' cannot be used together"));
        }
        let mut result = Self {
            boundary,
            max_depth: usize::try_from(ctx.repo.config.integer("core.maxtreedepth", 2048)?)
                .map_err(|_| Error::invalid("exceeded maximum allowed tree depth"))?,
            selection: None,
            provided: HashSet::new(),
            omitted: None,
            depths: HashMap::new(),
            sparse_paths: HashSet::new(),
            pending: Vec::new(),
            names_buf: Vec::new(),
            seen: HashMap::new(),
            roots: Vec::new(),
            edges: Vec::new(),
            direct: Vec::new(),
            missing: list.missing,
            fetch_missing: list.fetch_missing,
            missing_only: list.missing_only,
            absent: BTreeMap::new(),
            path: Vec::new(),
            paths: list.walk.paths.clone(),
            patterns: list.patterns.clone(),
            bytes: Vec::new(),
            names: !list.no_names,
            packs: Vec::new(),
            nul: list.nul,
            count: true,
            total: 0,
            ids: None,
        };
        let mut buf = Vec::new();
        let mut inverted = false;
        // Aggressive hints include even positive tips hidden by another
        // argument. Git appends these in command-line order after real edges.
        let mut explicit = Vec::new();
        for (index, &arg) in list.revs.iter().enumerate() {
            if arg == b"--indexed-objects" {
                let index = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?.index;
                let mut indexed = Vec::new();
                for slot in index.slots() {
                    let entry = index.entry(slot)?;
                    if entry.mode == 0o160000 {
                        continue;
                    }
                    let kind = if entry.mode == 0o040000 { ObjectKind::Tree } else { ObjectKind::Blob };
                    indexed.push((entry.id, kind, entry.path.to_vec()));
                }
                let mut stack = Vec::new();
                if let Some(root) = index.cache_tree()? {
                    stack.push((root, Vec::new()));
                }
                while let Some((node, mut path)) = stack.pop() {
                    if !path.is_empty() {
                        path.push(b'/');
                    }
                    path.extend_from_slice(node.name);
                    if let Some((_, id)) = node.valid {
                        indexed.push((id, ObjectKind::Tree, path));
                    } else {
                        stack.extend(node.children.into_iter().rev().map(|child| (child, path.clone())));
                    }
                }
                if inverted {
                    for (id, kind, _) in indexed {
                        if kind == ObjectKind::Tree {
                            result.tree(store, id, &mut buf)?;
                        } else {
                            result.visit(id, kind)?;
                        }
                    }
                } else {
                    result.direct.extend(indexed.into_iter().map(|(id, kind, path)| (id, Some(kind), path)));
                }
                continue;
            }
            // A revision naming a tree or blob belongs to the pending
            // object list, never the commit queue. Process exclusions
            // first, regardless of the order in which tips were given.
            let name = arg.strip_prefix(b"^").unwrap_or(arg);
            if !name.starts_with(b"-")
                && !name.starts_with(b":/")
                && ranges::dots(name).is_none()
                && (ranges::object_path(name)
                    || (!name.ends_with(b"^!") && !name.ends_with(b"^@") && ranges::parent_range(name)?.is_none()))
            {
                if list.missing != Missing::Error
                    && let Ok(id) = Id::<H>::parse(name)
                    && !present(store, &id)?
                {
                    let serial = result.absent.len();
                    result.absent.entry(id).or_insert(Absent { serial, kind: None, info: Vec::new() });
                    continue;
                }
                let rev = revision::resolve::<H>(ctx, name).map_err(|err| list.range_error(index, arg, err))?;
                let kind = history.tip_kind(rev.id)?;
                if kind == ObjectKind::Tag {
                    let excluded = inverted ^ arg.starts_with(b"^");
                    let (target, target_kind) =
                        match fori_history::peel_with(store, rev.id, fori_history::Peel::Tags, &mut buf, |id| {
                            if !excluded && list.selection.is_some() && !list.filter_provided {
                                result.provided.insert(id);
                            }
                        }) {
                            Ok(target) => target,
                            Err(e)
                                if !excluded
                                    && list.missing != Missing::Error
                                    && matches!(e.reason(), fori_core::Reason::Missing(_)) =>
                            {
                                // The tag itself still has to be emitted. Its
                                // missing target will be reported in finish.
                                result.named(rev.id);
                                continue;
                            }
                            Err(e) => return Err(e),
                        };
                    if excluded {
                        result.exclude(store, rev.id, &mut buf)?;
                    } else {
                        result.named(rev.id);
                    }
                    if target_kind == ObjectKind::Commit {
                        if list.aggressive {
                            explicit.push(target);
                        }
                        if excluded {
                            range.negative.push(target);
                        } else {
                            range.tips.push(target);
                        }
                    }
                    continue;
                }
                if kind == ObjectKind::Commit {
                    if list.aggressive {
                        explicit.push(rev.id);
                    }
                    if inverted ^ arg.starts_with(b"^") {
                        range.negative.push(rev.id);
                    } else {
                        range.tips.push(rev.id);
                    }
                    continue;
                }
                if matches!(kind, ObjectKind::Tree | ObjectKind::Blob) {
                    if inverted ^ arg.starts_with(b"^") {
                        if kind == ObjectKind::Tree {
                            result.tree(store, rev.id, &mut buf)?;
                        } else {
                            result.visit(rev.id, kind)?;
                        }
                    } else {
                        let path = if rev.mode.is_some() { object_path(ctx, name)? } else { Vec::new() };
                        if list.verify && kind == ObjectKind::Blob && result.provided.insert(rev.id) {
                            Self::verify_one(store, rev.id, kind, true)?;
                        }
                        result.direct.push((rev.id, Some(kind), path));
                    }
                    continue;
                }
            }
            let (before, excluded) = (range.tips.len(), range.negative.len());
            let endpoints =
                range.add_with_endpoints(ctx, store, history, arg).map_err(|err| list.range_error(index, arg, err))?;
            if list.aggressive {
                explicit.extend(range.negative.iter().skip(excluded));
                explicit.extend(range.tips.iter().skip(before));
            }
            if arg == b"--not" {
                inverted = !inverted;
                continue;
            }
            // The commit walk peels range ends, but --objects must also
            // retain the tag objects named by the positive side(s).
            if let Some(ends) = endpoints {
                for (name, tip, excluded) in ends {
                    if excluded {
                        result.exclude(store, tip.named, &mut buf)?;
                    } else {
                        if list.selection.is_some() && !list.filter_provided {
                            result.provided.insert(tip.target);
                        }
                        result.include(ctx, store, name, tip.named)?;
                    }
                }
                continue;
            }
            if !arg.starts_with(b"-") && ranges::object_path(arg) && ranges::dots(arg).is_some() {
                result.tag_end(ctx, store, arg, inverted, &mut buf)?;
                continue;
            }
            if let Some((name, _)) = ranges::parent_range(arg)? {
                result.tag_end(ctx, store, name, inverted, &mut buf)?;
                continue;
            }
            if let Some(name) = arg.strip_prefix(b"^") {
                result.tag_end(ctx, store, name, !inverted, &mut buf)?;
                continue;
            }
            if inverted {
                continue;
            }
            match arg {
                b"--all" | b"--tags" => {
                    let refs = range.references(ctx)?;
                    ranges::ref_pages(&*refs, b"refs/tags/", |page| {
                        for row in page.rows() {
                            result.named(row.id);
                        }
                        Ok(())
                    })?;
                }
                _ if !arg.starts_with(b"-") && !arg.windows(2).any(|p| p == b"..") && !arg.starts_with(b":/") => {
                    result.named(revision::resolve(ctx, arg)?.id)
                }
                _ => {}
            }
        }
        if !range.negative.is_empty() || boundary.is_some() {
            let bitmap = list.bitmap && history.allows_bitmap();
            if bitmap
                && bitmap_boundary(ctx)?
                && let Ok(Some(index)) = fori_history::Bitmap::open(
                    store,
                    None,
                    ctx.repo.config.boolean("core.multipackindex", true)?,
                    true,
                    true,
                )
            {
                // Stop at indexed ancestors; only trees above that boundary need a walk.
                let _region = fori_core::trace::region("pack-bitmap", "haves/boundary");
                let mut trees = Vec::new();
                index.fill(&range.negative, store, &mut trees, |id, kind| result.covered(id, kind))?;
                for tree in trees {
                    result.tree(store, tree, &mut buf)?;
                }
            } else if !bitmap
                && (list.missing == Missing::Error || list.exclude_promisor)
                && (!list.quiet || list.edge_hint)
            {
                // Without a limited walk Git marks only the initial tips and their immediate parents.
                let immediate = boundary.is_some()
                    && !list.children
                    && if list.walk.order == fori_history::Order::Default {
                        range.negative.is_empty()
                    } else {
                        history.graph().is_some_and(fori_history::Graph::has_generations)
                    };
                if immediate && let Some(ids) = boundary {
                    for &id in range.negative.iter().chain(range.tips.iter().filter(|id| ids.contains(id))) {
                        let pos = history.position(id)?;
                        result.tree(store, history.get(pos)?.tree, &mut buf)?;
                    }
                }
                for fori_history::ObjectEdge { id, tree } in
                    history.object_edges(&range.tips, &range.negative, &list.walk, &explicit, immediate)?
                {
                    if let Some(tree) = tree {
                        result.tree(store, tree, &mut buf)?;
                    }
                    if list.edge_hint {
                        result.edges.push(id);
                    }
                }
            } else {
                let _region = bitmap.then(|| fori_core::trace::region("pack-bitmap", "haves/classic"));
                let mut walk = history.walk(&range.negative, Default::default())?;
                let mut page = Page::default();
                while walk.read_page(Need::Bodies, 64, &mut page)? {
                    for (_, raw) in page.bodies() {
                        result.tree(store, Commit::<H>::parse(raw)?.tree, &mut buf)?;
                    }
                }
            }
        }
        if list.aggressive
            && let Some(ids) = boundary
        {
            let mut emitted: HashSet<_> = result.edges.iter().copied().collect();
            for id in explicit {
                if ids.contains(&id) && emitted.insert(id) {
                    result.edges.push(id);
                }
            }
        }
        // Negative closures are unconditional. Activate filters only once
        // those objects have been marked, before visiting any positive root.
        result.selection = list.selection.take();
        if result.selection.is_some() && !list.filter_provided {
            result.provided.extend(range.tips.iter().copied());
            result.provided.extend(result.direct.iter().map(|&(id, _, _)| id));
        }
        if list.print_omitted {
            result.omitted = Some(if result.selection.as_ref().is_some_and(Rules::combined) {
                Omitted::subfilter()
            } else {
                Omitted::new()
            });
        }
        result.total = 0;
        result.count = list.count || list.quiet;
        Ok(result)
    }
    fn named(&mut self, id: Id<H>) {
        self.direct.push((id, None, Vec::new()));
    }

    fn tag_end(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        name: &[u8],
        excluded: bool,
        buf: &mut Vec<u8>,
    ) -> Result<()> {
        let id = revision::resolve::<H>(ctx, name)?.id;
        if excluded { self.exclude(store, id, buf) } else { self.include(ctx, store, name, id) }
    }

    fn include(&mut self, ctx: &Context<'_>, store: &ObjectStore<H>, name: &[u8], id: Id<H>) -> Result<()> {
        if ranges::object_path(name)
            && let kind @ (ObjectKind::Tree | ObjectKind::Blob) = store.header(&id)?.0
        {
            self.direct.push((id, Some(kind), object_path(ctx, name)?));
        } else {
            self.named(id);
        }
        Ok(())
    }

    fn exclude(&mut self, store: &ObjectStore<H>, mut id: Id<H>, buf: &mut Vec<u8>) -> Result<()> {
        while !self.seen.contains_key(&id) {
            match store.header(&id)?.0 {
                ObjectKind::Commit => break,
                ObjectKind::Tree => return self.tree(store, id, buf),
                ObjectKind::Blob => {
                    self.seen.insert(id, ObjectKind::Blob);
                    break;
                }
                ObjectKind::Tag => {
                    self.seen.insert(id, ObjectKind::Tag);
                    store.read(&id, buf)?;
                    id = Tag::<H>::parse(buf)?.target;
                }
            }
        }
        Ok(())
    }
    // Deduplication must not conceal an incompatible type already
    // encountered at another edge. No extra object read is needed.
    fn visit(&mut self, id: Id<H>, kind: ObjectKind) -> Result<bool> {
        match self.seen.insert(id, kind) {
            None => Ok(true),
            Some(previous) if previous == kind => Ok(false),
            Some(_) => Err(Error::corrupt(format!("object {id} is not a {}", kind.name()))),
        }
    }
    pub(super) fn absent(&mut self, id: Id<H>, kind: ObjectKind) {
        let serial = self.absent.len();
        let entry = self.absent.entry(id).or_insert(Absent { serial, kind: Some(kind), info: Vec::new() });
        let info = &mut entry.info;
        if self.missing != Missing::Info || !info.is_empty() {
            return;
        }
        if self.nul && !self.path.is_empty() {
            info.extend_from_slice(b"\0path=");
            info.extend_from_slice(&self.path);
        } else if !self.path.is_empty() {
            info.extend_from_slice(b" path=");
            let start = info.len();
            fori_diff::quote_path(info, &self.path, true);
            if self.path.contains(&b' ') && info.get(start) != Some(&b'"') {
                info.insert(start, b'"');
                info.push(b'"');
            }
        }
        info.extend_from_slice(if self.nul { b"\0type=" } else { b" type=" });
        info.extend_from_slice(kind.name().as_bytes());
    }
    fn verify_one(store: &ObjectStore<H>, id: Id<H>, kind: ObjectKind, direct: bool) -> Result<()> {
        // Git diagnoses a misplaced leaf but rejects a bad command-line tip.
        match store.stream(&id, &mut std::io::sink()) {
            Ok(actual) if actual == kind => Ok(()),
            Ok(_) => Err(Error::corrupt(format!("object {id} is not a {}", kind.name()))),
            Err(err) if kind == ObjectKind::Blob => {
                use std::io::ErrorKind::{InvalidData, UnexpectedEof};
                let truncated = matches!(err.reason(), fori_core::Reason::Io { source, .. }
                    if matches!(source.kind(), UnexpectedEof | InvalidData));
                if !truncated && !err.is_hash_path_mismatch() {
                    return Err(err);
                }
                eprintln!("error: hash mismatch {id}");
                if direct {
                    return Err(Error::invalid(format!("bad object {id}")));
                }
                if truncated { Err(err) } else { Ok(()) }
            }
            Err(err) => Err(err),
        }
    }

    pub(super) fn verify(&self, store: &ObjectStore<H>) -> Result<()> {
        let mut objects: Vec<_> = self.seen.iter().collect();
        objects.sort_unstable_by_key(|&(id, _)| *id);
        for (id, &kind) in objects {
            if !self.provided.contains(id) {
                Self::verify_one(store, *id, kind, false)?;
            }
        }
        Ok(())
    }

    pub(super) fn commits_only(&self) -> bool {
        self.direct.is_empty()
    }

    fn omit(&mut self, id: Id<H>) {
        if let Some(ids) = &mut self.omitted {
            ids.insert(id);
        }
    }

    pub(super) fn commit(&self, id: Id<H>) -> bool {
        self.provided.contains(&id) || self.selection.as_ref().is_none_or(|f| f.accepts(ObjectKind::Commit, 0))
    }

    pub(super) fn covered(&mut self, id: Id<H>, kind: ObjectKind) -> Result<()> {
        if self.visit(id, kind)? {
            self.record(id, kind, 0)?;
        }
        Ok(())
    }

    fn record(&mut self, id: Id<H>, kind: ObjectKind, size: u64) -> Result<()> {
        for index in &self.packs {
            if index.find(&id)?.is_some() {
                return Ok(());
            }
        }
        if !self.provided.contains(&id)
            && let Some(filter) = &self.selection
            && !filter.accepts(kind, size)
        {
            if kind == ObjectKind::Blob && filter.omits_blob(size) {
                self.omit(id);
            } else if let Some(ids) = &mut self.omitted {
                ids.remove(&id);
            }
            return Ok(());
        }
        if let Some(ids) = &mut self.omitted {
            ids.remove(&id);
        }
        self.total = self.total.saturating_add(1);
        if let Some(ids) = &mut self.ids {
            ids.push(id);
        } else if !self.count {
            self.bytes.extend_from_slice(id.hex().as_bytes());
            if self.nul {
                self.bytes.push(0);
                if self.names && !self.path.is_empty() {
                    self.bytes.extend_from_slice(b"path=");
                    self.bytes.extend_from_slice(&self.path);
                    self.bytes.push(0);
                }
                return Ok(());
            }
            if self.names {
                self.bytes.push(b' ');
                self.bytes.extend_from_slice(self.path.split(|&b| b == b'\n').next().unwrap_or_default());
            }
            self.bytes.push(b'\n');
        }
        Ok(())
    }
    fn skipped(&self) {
        crate::trace::legacy(format_args!(
            "Skipping contents of tree {}{}...",
            String::from_utf8_lossy(&self.path),
            if self.path.is_empty() { "" } else { "/" }
        ));
    }

    fn descend(&mut self, store: &ObjectStore<H>, id: Id<H>, depth: usize, buf: &mut Vec<u8>) -> Result<()> {
        if self.boundary.is_some_and(|b| b.contains(&id)) {
            return Ok(());
        }
        let mut emit = true;
        let mut repeat = false;
        if let Some(filter) = &self.selection
            && (filter.depth.is_some() || !filter.sparse.is_empty())
        {
            let excluded = self.seen.contains_key(&id) && !self.depths.contains_key(&id);
            if excluded {
                return Ok(());
            }
            if !filter.sparse.is_empty() {
                if !self.sparse_paths.insert((id, self.path.clone())) {
                    return Ok(());
                }
            } else if self.depths.get(&id).is_some_and(|&best| best <= depth) {
                if self.omitted.is_some() {
                    self.skipped();
                }
                return Ok(());
            }
            if self.depths.insert(id, depth).is_some() {
                emit = !filter.first_path();
                repeat = emit && filter.sparse.is_empty();
            }
            if filter.depth.is_some_and(|n| depth >= n) && !self.provided.contains(&id) {
                // A shallower but still excluded occurrence cannot un-omit any child.
                if self.omitted.as_ref().is_none_or(|ids| ids.contains(&id)) {
                    self.skipped();
                    return Ok(());
                }
                if !self.seen.contains_key(&id) {
                    self.omit(id);
                }
                emit = false;
            }
        }
        if emit && !self.visit(id, ObjectKind::Tree)? && !repeat {
            if self.selection.as_ref().is_none_or(|f| f.sparse.is_empty()) {
                return Ok(());
            }
            emit = false;
        }
        if depth > self.max_depth {
            return Err(Error::invalid("exceeded maximum allowed tree depth"));
        }
        if self.missing != Missing::Error && !present(store, &id)? {
            if let Some(boundary) = self.boundary {
                if boundary.promised(store, &id)? {
                    return Ok(());
                }
                return Err(Error::invalid(format!("bad tree object {id}")));
            }
            if !matches!(self.missing, Missing::Print | Missing::Info)
                || emit
                    && (self.provided.contains(&id)
                        || self.selection.as_ref().is_none_or(|f| f.accepts(ObjectKind::Tree, 0)))
            {
                self.absent(id, ObjectKind::Tree);
            }
            return Ok(());
        }
        if emit {
            self.record(id, ObjectKind::Tree, 0)?;
        }
        if store.read(&id, buf)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        // Keep siblings on a flat stack. No Rust recursion, and just one
        // reusable object buffer even when core.maxTreeDepth is very high.
        let first = self.pending.len();
        let base = self.path.len();
        for row in TreeIter::<H>::new(buf) {
            let e = row?;
            if e.item.mode == 0o160000 {
                continue;
            }
            let start = self.names_buf.len();
            self.names_buf.extend_from_slice(e.name);
            self.pending.push(Pending { item: e.item, name: start..self.names_buf.len(), base, depth });
        }
        if let Some(children) = self.pending.get_mut(first..) {
            children.reverse();
        }
        Ok(())
    }
    fn tree(&mut self, store: &ObjectStore<H>, id: Id<H>, buf: &mut Vec<u8>) -> Result<()> {
        self.path.clear();
        self.tree_at_path(store, id, buf, None)
    }
    fn tree_at_path(
        &mut self,
        store: &ObjectStore<H>,
        id: Id<H>,
        buf: &mut Vec<u8>,
        lazy: Option<&Context<'_>>,
    ) -> Result<()> {
        self.names_buf.clear();
        let mut refreshed = None;
        self.fetch(lazy, store, id, &mut refreshed)?;
        self.descend(refreshed.as_ref().unwrap_or(store), id, 0, buf)?;
        while let Some(e) = self.pending.pop() {
            let base = e.base;
            self.path.truncate(base);
            if base != 0 {
                self.path.push(b'/');
            }
            self.path.extend_from_slice(self.names_buf.get(e.name.clone()).ok_or_else(|| Error::corrupt("tree name"))?);
            if self.names_buf.len() == e.name.end {
                self.names_buf.truncate(e.name.start);
            }
            if let Some(patterns) = &self.patterns
                && !patterns.matches(&self.path, None)?
            {
                self.path.truncate(base);
                continue;
            }
            if !self.paths.is_empty()
                && !self.paths.iter().any(|p| {
                    p.is_empty()
                        || p == &self.path
                        || self.path.strip_prefix(p.as_slice()).is_some_and(|tail| tail.starts_with(b"/"))
                        || e.item.mode == 0o040000
                            && p.strip_prefix(self.path.as_slice()).is_some_and(|tail| tail.starts_with(b"/"))
                })
            {
                self.path.truncate(base);
                continue;
            }
            // list-objects.c marks a child NOT_USER_GIVEN before filtering,
            // even if it also occurs later as a command-line root.
            if self.selection.is_some() {
                self.provided.remove(&e.item.id);
            }
            self.fetch(lazy, store, e.item.id, &mut refreshed)?;
            let store = refreshed.as_ref().unwrap_or(store);
            if e.item.mode == 0o040000 {
                self.descend(store, e.item.id, e.depth.saturating_add(1), buf)?;
                continue;
            }
            self.blob(store, e.item.id, e.depth.saturating_add(1))?;
            self.path.truncate(base);
        }
        Ok(())
    }
    fn blob(&mut self, store: &ObjectStore<H>, id: Id<H>, depth: usize) -> Result<()> {
        if self.boundary.is_some_and(|b| b.contains(&id)) {
            return Ok(());
        }
        if let Some(filter) = &self.selection
            && !self.provided.contains(&id)
        {
            if filter.depth.is_some_and(|n| depth >= n) || !filter.matches(&self.path) || filter.omits_blob(0) {
                if !self.seen.contains_key(&id) {
                    if filter.first_path() {
                        self.visit(id, ObjectKind::Blob)?;
                    }
                    self.omit(id);
                }
                return Ok(());
            }
            // A shallow path can undo a depth omission even if a type predicate hid the blob.
            if filter.first_path()
                && !filter.needs_size()
                && let Some(ids) = &mut self.omitted
            {
                ids.remove(&id);
            }
            if !filter.accepts(ObjectKind::Blob, 0) {
                if self.omitted.is_some() && !self.seen.contains_key(&id) {
                    let omitted =
                        filter.needs_size() && present(store, &id)? && filter.omits_blob(store.header(&id)?.1);
                    if filter.first_path() {
                        self.visit(id, ObjectKind::Blob)?;
                    }
                    if omitted {
                        self.omit(id);
                    }
                }
                return Ok(());
            }
        }
        if !self.visit(id, ObjectKind::Blob)? {
            return Ok(());
        }
        if !present(store, &id)? {
            if self.missing == Missing::Error {
                return Err(Error::corrupt("missing blob"));
            }
            if let Some(boundary) = self.boundary {
                if boundary.promised(store, &id)? {
                    return Ok(());
                }
                return Err(Error::invalid(format!("missing blob object '{id}'")));
            }
            self.absent(id, ObjectKind::Blob);
            return Ok(());
        }
        let size = if self.selection.as_ref().is_some_and(Rules::needs_size) { store.header(&id)?.1 } else { 0 };
        self.record(id, ObjectKind::Blob, size)
    }

    // Only direct links from promisor packs are promises. A missing link
    // from a locally written tree must still fail in a partial repository.
    fn check_promises(&mut self, store: &ObjectStore<H>, ctx: &Context<'_>) -> Result<()> {
        let mut buf = Vec::new();
        if crate::fsck::has_promisor(ctx)? {
            for pack in packs(store, Some("promisor"))? {
                pack.verify_checksum()?;
                for i in 0..pack.count() {
                    super::promisor::read_links(store, pack.id(i)?, &mut buf, |child| {
                        self.absent.remove(&child);
                    })?;
                    if self.absent.is_empty() {
                        return Ok(());
                    }
                }
            }
        }
        if let Some((id, entry)) = self.absent.iter().min_by_key(|(_, entry)| entry.serial) {
            if let Some(kind) = entry.kind {
                return Err(Error::invalid(format!("unexpected missing {} object '{id}'", kind.name())));
            }
            return Err(fori_core::Reason::Missing(id.to_string()).into());
        }
        Ok(())
    }

    // Each lazy request creates a separately observable promisor pack.
    // Fetch in display order so a failed fetch preserves the preceding rows.
    fn fetch(
        &self,
        lazy: Option<&Context<'_>>,
        store: &ObjectStore<H>,
        id: Id<H>,
        refreshed: &mut Option<ObjectStore<H>>,
    ) -> Result<()> {
        let store = refreshed.as_ref().unwrap_or(store);
        if let Some(ctx) = lazy
            && !self.seen.contains_key(&id)
            && !present(store, &id)?
            && crate::transfer::promisor::ensure(ctx, store, vec![id])?
        {
            *refreshed = Some(ctx.display_objects()?);
        }
        Ok(())
    }

    pub(super) fn finish(&mut self, store: &ObjectStore<H>, ctx: &mut Context<'_>) -> Result<usize> {
        let mut buf = Vec::new();
        if self.selection.is_some() {
            // Commit trees lose their explicit-root exemption before the
            // pending list is drained, even if also named by a tag.
            for tree in &self.roots {
                self.provided.remove(tree);
            }
        }
        for (mut id, mut known, path) in std::mem::take(&mut self.direct) {
            self.path = path;
            loop {
                let kind = if let Some(kind) = known.take() {
                    kind
                } else {
                    if self.seen.contains_key(&id) || self.boundary.is_some_and(|b| b.contains(&id)) {
                        break;
                    }
                    store.header(&id)?.0
                };
                match kind {
                    ObjectKind::Commit => break,
                    ObjectKind::Tree => {
                        self.tree_at_path(store, id, &mut buf, self.fetch_missing.then_some(ctx))?;
                        break;
                    }
                    ObjectKind::Blob => {
                        self.blob(store, id, 0)?;
                        break;
                    }
                    ObjectKind::Tag => {}
                }
                self.seen.insert(id, ObjectKind::Tag);
                store.read(&id, &mut buf)?;
                let tag = Tag::<H>::parse(&buf)?;
                self.path.extend_from_slice(tag.name);
                self.record(id, ObjectKind::Tag, 0)?;
                self.path.clear();
                id = tag.target;
                if self.missing != Missing::Error && !present(store, &id)? {
                    self.absent(id, tag.kind);
                    break;
                }
            }
        }
        for root in std::mem::take(&mut self.roots) {
            self.path.clear();
            let result = self.tree_at_path(store, root, &mut buf, self.fetch_missing.then_some(ctx));
            ctx.out.write_all(&self.bytes).map_err(output_error)?;
            result?;
            self.bytes.clear();
        }
        if self.missing == Missing::Promisor && !self.absent.is_empty() {
            self.check_promises(store, ctx)?;
        }
        ctx.out.write_all(&self.bytes).map_err(output_error)?;
        self.bytes.clear();
        Ok(self.total)
    }

    // Git builtin/rev-list.c reports omissions before missing objects, after all traversal pages.
    pub(super) fn print_reports(&mut self, ctx: &mut Context<'_>) -> Result<()> {
        if let Some(mut ids) = self.omitted.take() {
            if self.selection.as_ref().is_some_and(Rules::combined) {
                let mut union = Omitted::new();
                for &id in ids.iter() {
                    union.insert(id);
                }
                ids = union;
            }
            for id in ids.iter() {
                writeln!(ctx.out, "~{id}").map_err(output_error)?;
            }
        }
        if matches!(self.missing, Missing::Print | Missing::Info) {
            // rev-list initializes its oidmap for 16K entries; hashmap.c
            // iterates buckets in ascending order and prepends collisions.
            let mut absent: Vec<_> = std::mem::take(&mut self.absent).into_iter().collect();
            let mut buckets = 65536usize;
            while absent.len() > buckets * 4 / 5 {
                buckets *= 4;
            }
            absent.sort_unstable_by_key(|(id, entry)| {
                let hash = u32::from_ne_bytes(id.as_bytes()[..4].try_into().expect("object ID"));
                (hash as usize & (buckets - 1), std::cmp::Reverse(entry.serial))
            });
            for (id, Absent { info, .. }) in absent {
                if !self.missing_only && !self.nul {
                    self.bytes.push(b'?');
                }
                self.bytes.extend_from_slice(id.hex().as_bytes());
                if self.nul {
                    self.bytes.extend_from_slice(b"\0missing=yes");
                }
                self.bytes.extend_from_slice(&info);
                self.bytes.push(if self.nul { 0 } else { b'\n' });
            }
        }
        ctx.out.write_all(&self.bytes).map_err(output_error)
    }
}
