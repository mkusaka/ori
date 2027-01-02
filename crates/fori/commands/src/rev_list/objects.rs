use super::filter::Selection;
use super::{Listing, output_error, ranges, revision};
use crate::Context;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::TreeIter;
use fori_history::{Commit, History, Need, Page, Tag};
use fori_odb::ObjectStore;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum Missing {
    #[default]
    Error,
    Allow,
    Promisor,
    Print,
    Info,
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

pub(super) struct Objects<'p, H: HashKind> {
    boundary: Option<&'p super::promisor::Boundary<H>>,
    max_depth: usize,
    selection: Option<Selection<H>>,
    provided: HashSet<Id<H>>,
    depths: HashMap<Id<H>, usize>,
    sparse_paths: HashSet<(Id<H>, Vec<u8>)>,
    pending: Vec<Pending<H>>,
    names_buf: Vec<u8>,
    runs: fori_diff::TreeRuns<H>,
    settled: Vec<Option<(Id<H>, ObjectKind)>>,
    seen: HashMap<Id<H>, ObjectKind>,
    pub(super) packs: Vec<fori_odb::PackIndex<H>>,
    pub(super) roots: Vec<Id<H>>,
    pub(super) edges: Vec<Id<H>>,
    // Tags and paths share command-line order. A named ref may still need peeling.
    direct: Vec<(Id<H>, Option<ObjectKind>, Vec<u8>)>,
    missing: Missing,
    fetch_missing: bool,
    pub(super) report: super::missing::Report<H>,
    path: Vec<u8>,
    paths: Vec<Vec<u8>>,
    pub(super) validated_literal_trees: HashSet<Id<H>>,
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
        report: super::missing::Report<H>,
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
            depths: HashMap::new(),
            sparse_paths: HashSet::new(),
            pending: Vec::new(),
            names_buf: Vec::new(),
            runs: fori_diff::TreeRuns::default(),
            settled: Vec::new(),
            seen: HashMap::new(),
            roots: Vec::new(),
            edges: Vec::new(),
            direct: Vec::new(),
            missing: list.missing,
            fetch_missing: list.fetch_missing,
            report,
            path: Vec::new(),
            paths: list.walk.paths.clone(),
            validated_literal_trees: HashSet::new(),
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
        // Aggressive hints include even positive tips hidden by another
        // argument. Git appends these in command-line order after real edges.
        let mut explicit = Vec::new();
        let mut ignore_missing = false;
        for (index, &arg) in list.revs.iter().enumerate() {
            if list.ignore_missing_input && arg == b"--ignore-missing" {
                ignore_missing = true;
                continue;
            }
            if ignore_missing && list.input_revs.contains(&index) && !arg.starts_with(b"-") {
                // Skip only absent literal tips, never dangling links or corrupt objects.
                let id = Id::<H>::from_hex(arg.strip_prefix(b"^").unwrap_or(arg))
                    .ok_or_else(|| Error::refused("rev-list --ignore-missing with non-ID stdin revisions"))?;
                if !store.stored(&id)? {
                    continue;
                }
            }
            let inverted = range.inverted();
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
            let mut add = |range: &mut ranges::Range<H>, id: Id<H>, excluded: bool, path: Vec<u8>| -> Result<()> {
                let kind = match history.tip_kind(id) {
                    Ok(kind) => kind,
                    Err(err) if result.report.cached_tip(history, id, &err)? => ObjectKind::Commit,
                    Err(err) => {
                        result.report.missing_tip(err, id, excluded)?;
                        return Ok(());
                    }
                };
                let (target, target_kind) = if kind == ObjectKind::Tag {
                    match fori_history::peel_with(store, id, fori_history::Peel::Tags, &mut buf, |member| {
                        if !excluded && list.selection.is_some() && !list.filter_provided {
                            result.provided.insert(member);
                        }
                    }) {
                        Ok(target) => target,
                        Err(err) => {
                            if result.report.missing_tip(err, id, excluded)? && !excluded {
                                result.named(id);
                            }
                            return Ok(());
                        }
                    }
                } else {
                    (id, kind)
                };
                if kind != ObjectKind::Commit {
                    if excluded {
                        result.exclude(store, id, &mut buf)?;
                    } else if kind == ObjectKind::Tag {
                        result.named(id);
                    } else {
                        if list.verify && kind == ObjectKind::Blob && result.provided.insert(id) {
                            Self::verify_one(store, id, kind, true)?;
                        }
                        result.direct.push((id, Some(kind), path));
                    }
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
                Ok(())
            };
            if arg.starts_with(b"-") && range.group(ctx, arg, |range, id, _| add(range, id, inverted, Vec::new()))? {
                continue;
            }
            let name = arg.strip_prefix(b"^").unwrap_or(arg);
            if !name.starts_with(b"-")
                && !name.starts_with(b":/")
                && ranges::dots(name).is_none()
                && (ranges::object_path(name)
                    || (!name.ends_with(b"^!") && !name.ends_with(b"^@") && ranges::parent_range(name)?.is_none()))
            {
                let rev = revision::resolve::<H>(ctx, name).map_err(|err| list.range_error(index, arg, err))?;
                let path = if rev.mode.is_some() { revision::object_path(ctx, name)? } else { Vec::new() };
                add(range, rev.id, inverted ^ arg.starts_with(b"^"), path)?;
                continue;
            }
            let (before, excluded) = (range.tips.len(), range.negative.len());
            let endpoints =
                range.add_with_endpoints(ctx, store, history, arg).map_err(|err| list.range_error(index, arg, err))?;
            if list.aggressive {
                explicit.extend(range.negative.iter().skip(excluded));
                explicit.extend(range.tips.iter().skip(before));
            }
            if arg == b"--not" {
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
            if !arg.starts_with(b"-") && !arg.windows(2).any(|p| p == b"..") && !arg.starts_with(b":/") {
                result.named(revision::resolve(ctx, arg)?.id);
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
                let need = if result.report.graph_tips { Need::Ids } else { Need::Bodies };
                while walk.read_page(need, 64, &mut page)? {
                    if need == Need::Ids {
                        for &id in page.ids() {
                            result.tree(store, walk.commit_tree(id)?, &mut buf)?;
                        }
                    }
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
        result.selection = list.selection.take().map(|rules| rules.activate(list.print_omitted));
        if result.selection.is_some() && !list.filter_provided {
            result.provided.extend(range.tips.iter().copied());
            result.provided.extend(result.direct.iter().map(|&(id, _, _)| id));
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
            self.direct.push((id, Some(kind), revision::object_path(ctx, name)?));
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

    pub(super) fn commit(&self, id: Id<H>) -> bool {
        self.provided.contains(&id) || self.selection.as_ref().is_none_or(|f| f.accepts(ObjectKind::Commit))
    }

    pub(super) fn covered(&mut self, id: Id<H>, kind: ObjectKind) -> Result<()> {
        if self.visit(id, kind)? {
            self.record(id, kind)?;
        }
        Ok(())
    }

    fn record(&mut self, id: Id<H>, kind: ObjectKind) -> Result<()> {
        for index in &self.packs {
            if index.find(&id)?.is_some() {
                return Ok(());
            }
        }
        if kind == ObjectKind::Tag
            && !self.provided.contains(&id)
            && self.selection.as_ref().is_some_and(|f| !f.accepts(kind))
        {
            return Ok(());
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

    fn descend(
        &mut self,
        store: &ObjectStore<H>,
        reader: Option<&mut fori_odb::Reader<'_, H>>,
        id: Id<H>,
        depth: usize,
        buf: &mut Vec<u8>,
    ) -> Result<()> {
        if self.boundary.is_some_and(|b| b.contains(&id)) {
            return Ok(());
        }
        let mut emit = true;
        let mut repeat = false;
        let mut prune = false;
        if let Some(filter) = &mut self.selection
            && !self.provided.contains(&id)
        {
            let level = filter.depth(depth);
            let previous = self.depths.get(&id).copied();
            if previous.is_none() && self.seen.contains_key(&id) {
                self.visit(id, ObjectKind::Tree)?;
                return Ok(());
            }
            if filter.sparse != 0 {
                if !self.sparse_paths.insert((id, self.path.clone())) {
                    return Ok(());
                }
            } else if previous.is_some_and(|best| best <= level) {
                self.skipped();
                return Ok(());
            }
            if filter.paths {
                self.depths.insert(id, previous.map_or(level, |best| best.min(level)));
            }
            let (show, descend) = filter.tree(id, level, previous);
            if !descend && filter.paths {
                self.skipped();
                return Ok(());
            }
            if !filter.paths && !show {
                self.visit(id, ObjectKind::Tree)?;
            }
            prune = !descend;
            emit = show;
            repeat = previous.is_some();
        }
        if emit && !self.visit(id, ObjectKind::Tree)? && !repeat {
            return Ok(());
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
            // Git list-objects.c:process_tree only checks promises for shown trees.
            if emit {
                self.report.link(store, id, ObjectKind::Tree, &self.path)?;
            }
            return Ok(());
        }
        if emit {
            self.record(id, ObjectKind::Tree)?;
        }
        let kind = match reader {
            Some(reader) => reader.read(&id, buf)?,
            None => store.read(&id, buf)?,
        };
        if kind != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        if prune {
            self.skipped();
            return Ok(());
        }
        // Keep siblings on a flat stack. No Rust recursion, and just one
        // reusable object buffer even when core.maxTreeDepth is very high.
        let first = self.pending.len();
        let base = self.path.len();
        let selected = |name: &[u8], kind| {
            self.paths.is_empty()
                || self.paths.iter().any(|path| {
                    let path = path.as_slice();
                    let dir = self.path.as_slice();
                    if path.is_empty() || dir == path || dir.strip_prefix(path).is_some_and(|s| s.starts_with(b"/")) {
                        return true;
                    }
                    let remaining = if dir.is_empty() {
                        Some(path)
                    } else {
                        path.strip_prefix(dir).and_then(|s| s.strip_prefix(b"/"))
                    };
                    remaining.is_some_and(|path| {
                        path == name
                            || kind == ObjectKind::Tree && path.strip_prefix(name).is_some_and(|s| s.starts_with(b"/"))
                    })
                })
        };
        let mut component: Option<&[u8]> = None;
        let dir = self.path.as_slice();
        for path in &self.paths {
            if path.is_empty() || dir == path || dir.strip_prefix(path.as_slice()).is_some_and(|s| s.starts_with(b"/"))
            {
                component = None;
                break;
            }
            let rest = if dir.is_empty() {
                Some(path.as_slice())
            } else {
                path.strip_prefix(dir).and_then(|tail| tail.strip_prefix(b"/"))
            };
            if let Some(name) = rest.and_then(|rest| rest.split(|&b| b == b'/').next())
                && component.is_none_or(|last| {
                    fori_diff::base_name_compare(name, fori_diff::DIRECTORY, last, fori_diff::DIRECTORY).is_gt()
                })
            {
                component = Some(name);
            }
        }
        let upper = component.filter(|_| self.validated_literal_trees.contains(&id));
        let unfiltered = self.selection.is_none();
        let seen = &self.seen;
        let settled = &mut self.settled;
        let mut entry = |e: fori_diff::TreeEntry<'_, H>| {
            let kind = if e.item.mode == 0o040000 { ObjectKind::Tree } else { ObjectKind::Blob };
            if e.item.mode == 0o160000 {
                return Ok(true);
            }
            if unfiltered {
                let id = e.item.id;
                let byte = id.as_bytes().first_chunk().copied().map_or(0, u16::from_ne_bytes);
                let slot = settled.get_mut(usize::from(byte) & ((1 << 14) - 1));
                if slot.as_deref().is_some_and(|entry| *entry == Some((id, kind))) {
                    return Ok(true);
                }
                if seen.get(&id) == Some(&kind) {
                    if let Some(slot) = slot {
                        *slot = Some((id, kind));
                    }
                    return Ok(true);
                }
            }
            let start = self.names_buf.len();
            self.names_buf.extend_from_slice(e.name);
            self.pending.push(Pending { item: e.item, name: start..self.names_buf.len(), base, depth });
            Ok(false)
        };
        if unfiltered && self.paths.is_empty() {
            self.runs.scan(buf, entry)?;
        } else {
            for row in TreeIter::<H>::new(buf) {
                let e = row?;
                if upper.is_some_and(|name| {
                    fori_diff::base_name_compare(e.name, e.item.mode, name, fori_diff::DIRECTORY).is_gt()
                }) {
                    break;
                }
                let kind = if e.item.mode == 0o040000 { ObjectKind::Tree } else { ObjectKind::Blob };
                if selected(e.name, kind) {
                    entry(e)?;
                }
            }
        }
        if component.is_some() && upper.is_none() {
            self.validated_literal_trees.insert(id);
        }
        if let Some(children) = self.pending.get_mut(first..) {
            children.reverse();
        }
        Ok(())
    }
    fn tree(&mut self, store: &ObjectStore<H>, id: Id<H>, buf: &mut Vec<u8>) -> Result<()> {
        self.path.clear();
        self.tree_at_path(store, &mut store.sequential_reader(), id, buf, None)
    }
    fn tree_at_path(
        &mut self,
        store: &ObjectStore<H>,
        reader: &mut fori_odb::Reader<'_, H>,
        id: Id<H>,
        buf: &mut Vec<u8>,
        lazy: Option<&Context<'_>>,
    ) -> Result<()> {
        self.names_buf.clear();
        if let Some(filter) = &mut self.selection {
            filter.start(&self.path, self.provided.contains(&id));
        }
        let mut refreshed = None;
        self.fetch(lazy, store, id, &mut refreshed)?;
        self.descend(refreshed.as_ref().unwrap_or(store), refreshed.is_none().then_some(&mut *reader), id, 0, buf)?;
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
            // list-objects.c marks a child NOT_USER_GIVEN before filtering,
            // even if it also occurs later as a command-line root.
            if self.selection.is_some() {
                self.provided.remove(&e.item.id);
            }
            self.fetch(lazy, store, e.item.id, &mut refreshed)?;
            let store = refreshed.as_ref().unwrap_or(store);
            if e.item.mode == 0o040000 {
                self.descend(
                    store,
                    refreshed.is_none().then_some(&mut *reader),
                    e.item.id,
                    e.depth.saturating_add(1),
                    buf,
                )?;
                continue;
            }
            self.blob(store, refreshed.is_none().then_some(&*reader), e.item.id, e.depth.saturating_add(1))?;
            self.path.truncate(base);
        }
        Ok(())
    }
    fn blob(
        &mut self,
        store: &ObjectStore<H>,
        reader: Option<&fori_odb::Reader<'_, H>>,
        id: Id<H>,
        depth: usize,
    ) -> Result<()> {
        if self.boundary.is_some_and(|b| b.contains(&id)) {
            return Ok(());
        }
        let mut size = None;
        if let Some(filter) = &mut self.selection
            && !self.provided.contains(&id)
        {
            if self.seen.get(&id) == Some(&ObjectKind::Blob) {
                return Ok(());
            }
            if !filter.blob(id, filter.depth(depth), &self.path, || {
                if let Some(cached) = size {
                    return Ok(cached);
                }
                let value = if present(store, &id)? { Some(store.header(&id)?.1) } else { None };
                size = Some(value);
                Ok(value)
            })? {
                if !filter.paths && size.is_some() {
                    self.visit(id, ObjectKind::Blob)?;
                }
                return Ok(());
            }
        }
        if !self.visit(id, ObjectKind::Blob)? {
            return Ok(());
        }
        let exists = match size {
            Some(value) => value.is_some(),
            None => match reader {
                Some(reader) if reader.display_pack_hit(&id)? => true,
                _ => present(store, &id)?,
            },
        };
        if !exists {
            if self.missing == Missing::Error {
                return Err(Error::corrupt("missing blob"));
            }
            if let Some(boundary) = self.boundary {
                if boundary.promised(store, &id)? {
                    return Ok(());
                }
                return Err(Error::invalid(format!("missing blob object '{id}'")));
            }
            self.report.link(store, id, ObjectKind::Blob, &self.path)?;
            return Ok(());
        }
        self.record(id, ObjectKind::Blob)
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

    pub(super) fn finish(
        &mut self,
        store: &ObjectStore<H>,
        ctx: &mut Context<'_>,
        display_count: bool,
    ) -> Result<usize> {
        let mut buf = Vec::new();
        let mut reader = store.sequential_reader();
        self.settled.clear();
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
                        self.tree_at_path(store, &mut reader, id, &mut buf, self.fetch_missing.then_some(ctx))?;
                        break;
                    }
                    ObjectKind::Blob => {
                        if let Some(filter) = &mut self.selection {
                            filter.start(&self.path, false);
                        }
                        self.blob(store, None, id, 0)?;
                        break;
                    }
                    ObjectKind::Tag => {}
                }
                self.seen.insert(id, ObjectKind::Tag);
                store.read(&id, &mut buf)?;
                let tag = Tag::<H>::parse(&buf)?;
                self.path.extend_from_slice(tag.name);
                self.record(id, ObjectKind::Tag)?;
                self.path.clear();
                id = tag.target;
                if self.missing != Missing::Error && !present(store, &id)? {
                    if self.boundary.is_some() {
                        self.report.link(store, id, tag.kind, &[])?;
                    } else {
                        self.report.record_tip(id);
                    }
                    break;
                }
            }
        }
        // The ordered output walk never changes an already seen object's kind.
        // Only memoize exact seen edges after direct tags have been processed.
        if !self.count && self.selection.is_none() && self.paths.is_empty() && self.roots.len() >= 128 {
            self.settled.resize(1 << 14, None);
        }
        // A count needs neither Git's order nor names, so trees are read in pack order.
        // A lowered depth limit depends on the path by which Git first meets a tree.
        if self.count
            && self.max_depth >= 2048
            && self.selection.is_none()
            && self.patterns.is_none()
            && self.paths.is_empty()
            && self.boundary.is_none()
            && self.missing == Missing::Error
            && !self.fetch_missing
        {
            let mut frontier = Vec::new();
            for root in std::mem::take(&mut self.roots) {
                if !self.seen.contains_key(&root) {
                    frontier.push(root);
                }
                self.covered(root, ObjectKind::Tree)?;
            }
            let mut blobs = Vec::new();
            let mut found = Vec::new();
            let mut check_blobs = |blobs: &mut Vec<Id<H>>| -> Result<()> {
                store.probe(blobs, &mut found)?;
                for (id, hit) in blobs.drain(..).zip(&found) {
                    if !hit && !present(store, &id)? {
                        return Err(Error::corrupt("missing blob"));
                    }
                }
                Ok(())
            };
            fori_history::walk_trees(store, frontier, self.max_depth, display_count, |id, kind| {
                let new = self.visit(id, kind)?;
                if new {
                    if kind == ObjectKind::Blob {
                        if display_count {
                            blobs.push(id);
                            if blobs.len() == 4096 {
                                check_blobs(&mut blobs)?;
                            }
                        } else if !present(store, &id)? {
                            return Err(Error::corrupt("missing blob"));
                        }
                    }
                    self.record(id, kind)?;
                }
                Ok(new)
            })?;
            check_blobs(&mut blobs)?;
        }
        for root in std::mem::take(&mut self.roots) {
            self.path.clear();
            let result = self.tree_at_path(store, &mut reader, root, &mut buf, self.fetch_missing.then_some(ctx));
            ctx.out.write_all(&self.bytes).map_err(output_error)?;
            result?;
            self.bytes.clear();
        }
        ctx.out.write_all(&self.bytes).map_err(output_error)?;
        self.bytes.clear();
        self.runs.trace("rev-list");
        Ok(self.total)
    }

    // Git builtin/rev-list.c reports omissions before missing objects, after all traversal pages.
    pub(super) fn print_omitted(&mut self, ctx: &mut Context<'_>) -> Result<()> {
        if let Some(ids) = self.selection.take().and_then(Selection::omissions) {
            for id in ids.iter() {
                writeln!(ctx.out, "~{id}").map_err(output_error)?;
            }
        }
        Ok(())
    }
}
