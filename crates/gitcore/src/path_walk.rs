//! Walking the object graph in batches by the paths that can reach those
//! objects. Ported from path-walk.c.

use crate::alloc::ObjectRef;
use crate::blob::lookup_blob;
use crate::dir::{PatternList, PatternMatch, match_pathspec};
use crate::hash::ObjectId;
use crate::list_objects::mark_edges_uninteresting;
use crate::list_objects_filter_options::{ListObjectsFilterChoice, ListObjectsFilterOptions};
use crate::object::{ObjectType, s_isdir, s_isgitlink};
use crate::object_name::{GET_OID_BLOB, repo_get_oid_with_flags};
use crate::path::dir_prefix;
use crate::revision::{RevInfo, SEEN, UNINTERESTING};
use crate::trace2;
use crate::tree::lookup_tree;
use crate::tree_walk::TreeDesc;
use crate::usage::b;
use std::collections::{BTreeSet, HashMap};

const ROOT_PATH: &[u8] = b"";

struct TypeAndOidList {
    ty: ObjectType,
    oids: Vec<ObjectId>,
    maybe_interesting: bool,
}

/// The type of the function that is called on a list of
/// objects reachable at a given path. A result other than 0 ends the walk.
pub type PathFn<'a> = dyn FnMut(&[u8], &[ObjectId], ObjectType) -> i32 + 'a;

/// `struct path_walk_info`
pub struct PathWalkInfo<'a> {
    /// The definitions for the commit walk, including
    /// which commits are UNINTERESTING or not.
    pub revs: &'a mut RevInfo,

    /// The caller wishes to execute custom logic on objects reachable at a
    /// given path. Every reachable object will be visited exactly once, and
    /// the first path to see an object wins. This may not be a stable choice.
    pub path_fn: Box<PathFn<'a>>,

    // Which object types `path_fn` should be called on. This
    // could also limit the walk to skip blobs if not set.
    //
    // Note: even when `blobs` or `trees` is disabled, objects that are
    // directly requested as pending objects will still be emitted to
    // `path_fn`. Only objects discovered during the tree walk are filtered by
    // these flags.
    pub commits: bool,
    pub trees: bool,
    pub blobs: bool,
    pub tags: bool,

    /// If set, then direct object requests will no longer
    /// override the object type restrictions.
    pub strict_types: bool,

    /// If non-zero, specifies a maximum blob size. Blobs with a
    /// size equal to or greater than this limit will not be
    /// emitted unless included in the pending objects.
    pub blob_limit: u64,

    /// When this is set and a path has all objects
    /// marked as UNINTERESTING, then the path-walk will not visit those
    /// objects. It will not call `path_fn` on those objects and will not
    /// walk the children of such trees.
    pub prune_all_uninteresting: bool,

    /// When this is set, then the revision walk will use
    /// the '--object-edge-aggressive' option to mark even more objects
    /// as uninteresting.
    pub edge_aggressive: bool,

    /// Specify a sparse-checkout definition to match our paths to. Do not
    /// walk outside of this sparse definition. If the patterns are in
    /// cone mode, then the search may prune directories that are outside
    /// of the cone. If not in cone mode, then all tree paths will be
    /// explored but `path_fn` will only be called when the path matches
    /// the sparse-checkout patterns.
    ///
    /// When `pl_sparse_trees` is not set, the sparse patterns only restrict
    /// blobs and all trees are included in the walk output. This matches
    /// the behavior of the sparse:oid object filter. When set, trees
    /// are also pruned by the sparse patterns (as used by backfill).
    pub pl: Option<PatternList>,
    pub pl_sparse_trees: bool,
}

impl<'a> PathWalkInfo<'a> {
    pub fn new(revs: &'a mut RevInfo, path_fn: impl FnMut(&[u8], &[ObjectId], ObjectType) -> i32 + 'a) -> Self {
        PathWalkInfo {
            revs,
            path_fn: Box::new(path_fn),
            commits: true,
            trees: true,
            blobs: true,
            tags: true,
            strict_types: false,
            blob_limit: 0,
            prune_all_uninteresting: false,
            edge_aggressive: false,
            pl: None,
            pl_sparse_trees: false,
        }
    }
}

struct PathWalkContext<'c, 'a> {
    info: &'c mut PathWalkInfo<'a>,

    /// The objects discovered at each path.
    paths_to_lists: HashMap<Vec<u8>, TypeAndOidList>,

    /// Store the current list of paths in a sorted set,
    /// using object type as a sorting mechanism: tags are taken first, and
    /// blobs second. Tagged trees can
    /// discover new objects at an already visited path.
    path_stack: BTreeSet<(u8, Vec<u8>)>,

    exact_pathspecs: bool,
}

/// Paths starting with '/' (e.g., "/tags", "/tagged-blobs") hold objects that
/// were directly requested by pending objects rather than discovered during
/// tree traversal.
fn path_is_for_direct_objects(path: &[u8]) -> bool {
    path.first() == Some(&b'/')
}

impl PathWalkContext<'_, '_> {
    fn push_to_stack(&mut self, path: &[u8]) {
        let rank = match self.paths_to_lists[path].ty {
            ObjectType::Tag => 0,
            ObjectType::Blob => 1,
            _ => 2,
        };
        self.path_stack.insert((rank, path.to_vec()));
    }

    fn add_path_to_list(&mut self, path: &[u8], ty: ObjectType, oid: ObjectId, interesting: bool) {
        if !self.paths_to_lists.contains_key(path) {
            let list = TypeAndOidList { ty, oids: Vec::new(), maybe_interesting: false };
            self.paths_to_lists.insert(path.to_vec(), list);
        }
        let list = self.paths_to_lists.get_mut(path).expect("just added");
        list.maybe_interesting |= interesting;
        list.oids.push(oid);
    }

    /// Whether the path is within or leads to one of the paths that were asked for.
    fn matches_exact_pathspec(&self, path: &[u8]) -> bool {
        let path = path.strip_suffix(b"/").unwrap_or(path);
        let mut items = self.info.revs.prune_data.items.iter();
        items.any(|item| dir_prefix(path, &item.match_) || dir_prefix(&item.match_, path))
    }

    fn add_tree_entries(&mut self, base_path: &[u8], oid: &ObjectId) -> i32 {
        let repo = self.info.revs.repo;
        let Some(tree) = lookup_tree(repo, oid) else {
            return error!("failed to walk children of tree {}: not found", oid);
        };
        if tree.parse_gently(repo, true) != 0 {
            return error!(raw "bad tree object {}", oid);
        }

        let mut path = base_path.to_vec();
        let base_len = path.len();
        let buffer = tree.buffer().unwrap_or_default();
        let mut desc = TreeDesc::new(oid.algo(), &buffer);
        while let Some(entry) = desc.next_entry() {
            // Skip submodules, and if the caller doesn't want blobs, then don't bother.
            let is_tree = s_isdir(entry.mode);
            if s_isgitlink(entry.mode) || !self.info.blobs && !is_tree {
                continue;
            }
            let (ty, child) = if is_tree {
                (ObjectType::Tree, lookup_tree(repo, &entry.oid).map(|t| t.obj()))
            } else {
                (ObjectType::Blob, lookup_blob(repo, &entry.oid).map(|b| b.obj()))
            };
            let Some(o) = child else { return error!("failed to find object {}", entry.oid) };

            path.truncate(base_len);
            path.extend_from_slice(entry.path);
            // Trees will end with "/" for concatenation and distinction
            // from blobs at the same path.
            if is_tree {
                path.push(b'/');
            }

            let pattern_match = |pl: &PatternList| {
                let mut dtype = if is_tree { libc::DT_DIR } else { libc::DT_REG };
                pl.path_matches(&path, base_len, &mut dtype, &repo.index())
            };
            if o.has(SEEN) {
                // A tree with a shared OID may appear at multiple
                // paths. Even though we already added this tree to
                // the output at some other path, we still need to
                // walk into it at this in-cone path to discover
                // blobs that were not found at the earlier
                // out-of-cone path.
                //
                // Only do this for paths not yet in our map, to
                // avoid duplicate entries when the same tree OID
                // appears at the same path across multiple commits.
                if is_tree
                    && !self.info.pl_sparse_trees
                    && let Some(pl) = self.info.pl.as_ref().filter(|pl| pl.use_cone_patterns)
                    && !self.paths_to_lists.contains_key(&path)
                    && pattern_match(pl) != PatternMatch::NotMatched
                {
                    self.add_path_to_list(&path, ty, entry.oid, !o.has(UNINTERESTING));
                    self.push_to_stack(&path);
                }
                continue;
            }

            if let Some(pl) = &self.info.pl {
                let match_ = pattern_match(pl);
                let skip = if pl.use_cone_patterns {
                    match_ == PatternMatch::NotMatched && (!is_tree || self.info.pl_sparse_trees)
                } else {
                    !is_tree && match_ != PatternMatch::Matched
                };
                if skip {
                    continue;
                }
            }
            // Skip paths that do not match the prefix.
            if self.exact_pathspecs && !self.matches_exact_pathspec(&path) {
                continue;
            }

            o.set_flags(SEEN);
            self.add_path_to_list(&path, ty, entry.oid, !o.has(UNINTERESTING));
            self.push_to_stack(&path);
        }
        tree.free_buffer();
        0
    }

    fn is_interesting(&self, ty: ObjectType, oid: &ObjectId) -> bool {
        let repo = self.info.revs.repo;
        let obj = match ty {
            ObjectType::Tree => lookup_tree(repo, oid).map(|t| t.obj()),
            ObjectType::Blob => lookup_blob(repo, oid).map(|b| b.obj()),
            // Tags are always interesting if visited.
            _ => return true,
        };
        obj.is_some_and(|obj| !obj.has(UNINTERESTING))
    }

    fn is_skipped(&self, path: &[u8], list: &TypeAndOidList, direct: bool) -> bool {
        // Without interest if all objects were UNINTERESTING when added to the
        // list. But it's still possible that the objects were set
        // as UNINTERESTING after being added.
        let interesting = || list.maybe_interesting && list.oids.iter().any(|oid| self.is_interesting(list.ty, oid));
        let revs = &*self.info.revs;
        list.oids.is_empty()
            || self.info.prune_all_uninteresting && !interesting()
            || list.ty == ObjectType::Blob
                && !revs.prune_data.items.is_empty()
                && !direct
                && match_pathspec(Some(&revs.repo.index()), &revs.prune_data, path, 0, None, false) == 0
    }

    /// Walk the trees at a path another level
    /// and add any found blobs to the batch (but only if they exist and
    /// haven't been added yet).
    fn walk_path(&mut self, path: &[u8]) -> i32 {
        let Some(list) = self.paths_to_lists.remove(path) else {
            BUG!("provided path '{}' that had no associated list", b(path))
        };
        let direct = path_is_for_direct_objects(path);
        if self.is_skipped(path, &list, direct) {
            // More objects may be found at this path.
            self.paths_to_lists.insert(path.to_vec(), list);
            return 0;
        }

        // Evaluate the function on this data, if requested.
        // Ignore object type filters for tagged objects (path starts
        // with `/`), first for blobs and then other types.
        let info = &mut *self.info;
        let repo = info.revs.repo;
        let mut ret = 0;
        if list.ty == ObjectType::Blob && info.blob_limit != 0 && !direct {
            let is_small = |oid: &&ObjectId| {
                !matches!(repo.objects().object_info(oid),
                    Some((ObjectType::Blob, size)) if size as u64 >= info.blob_limit)
            };
            let filtered: Vec<ObjectId> = list.oids.iter().filter(is_small).copied().collect();
            if !filtered.is_empty() {
                ret = (info.path_fn)(path, &filtered, list.ty);
            }
        } else if !info.strict_types && direct
            || match list.ty {
                ObjectType::Tree => info.trees,
                ObjectType::Blob => info.blobs,
                ObjectType::Tag => info.tags,
                _ => false,
            }
        {
            ret = (info.path_fn)(path, &list.oids, list.ty);
        }

        // Expand tree children, except when the set is directly requested
        // _and_ we are otherwise filtering out trees.
        if list.ty == ObjectType::Tree && (!direct || info.trees) {
            // Use root path if expanding from tagged/direct trees.
            let expand_path = if path == b"/tagged-trees" { ROOT_PATH } else { path };
            for oid in &list.oids {
                ret |= self.add_tree_entries(expand_path, oid);
            }
        }
        ret
    }

    fn setup_pending_objects(&mut self) {
        let (mut tags, mut tagged_blobs, mut tagged_trees) = (Vec::new(), Vec::new(), Vec::new());

        // Pending objects include:
        // * Commits at branch tips.
        // * Annotated tags at tag tips.
        // * Any kind of object at lightweight tag tips.
        // * Trees and blobs in the index (with an associated path).
        let mut i = 0;
        while i < self.info.revs.pending.len() {
            let pending = &self.info.revs.pending[i];
            i += 1;
            let mut obj: ObjectRef = pending.item;
            // Commits will be picked up by revision walk.
            if obj.type_() == ObjectType::Commit {
                continue;
            }

            // Navigate annotated tag object chains.
            while let Some(tag) = obj.as_tag().filter(|_| !obj.has(SEEN)) {
                obj.set_flags(SEEN);
                if self.info.tags {
                    tags.push(obj.oid);
                }
                obj = tag.tagged().unwrap_or_else(|| die!("unable to parse object: {}", obj.oid));
            }

            // We are now at a non-tag object.
            if obj.type_() == ObjectType::Tag || obj.has(SEEN) {
                continue;
            }
            obj.set_flags(SEEN);

            match (obj.type_(), pending.path.clone()) {
                (ObjectType::Tree, Some(mut path)) if !path.is_empty() => {
                    path.push(b'/');
                    self.add_path_to_list(&path, ObjectType::Tree, obj.oid, true);
                }
                (ObjectType::Tree, Some(_)) if self.info.trees => {
                    self.add_path_to_list(ROOT_PATH, ObjectType::Tree, obj.oid, true);
                }
                (ObjectType::Tree, _) => tagged_trees.push(obj.oid),
                (ObjectType::Blob, Some(path)) => self.add_path_to_list(&path, ObjectType::Blob, obj.oid, true),
                (ObjectType::Blob, None) => tagged_blobs.push(obj.oid),
                // Make sure it is in the object walk
                (ObjectType::Commit, _) => self.info.revs.add_pending_object(Some(obj), b""),
                _ => BUG!("should not see any other type here"),
            }
        }

        // Add tag objects and tagged blobs if they exist.
        for (path, ty, oids) in [
            (&b"/tagged-blobs"[..], ObjectType::Blob, tagged_blobs),
            (b"/tagged-trees", ObjectType::Tree, tagged_trees),
            (b"/tags", ObjectType::Tag, tags),
        ] {
            if !oids.is_empty() {
                self.paths_to_lists.insert(path.to_vec(), TypeAndOidList { ty, oids, maybe_interesting: true });
                self.push_to_stack(path);
            }
        }
    }

    fn walk_paths(&mut self, paths_nr: &mut i64) -> i32 {
        while let Some((_, path)) = self.path_stack.pop_first() {
            *paths_nr += 1;
            let ret = self.walk_path(&path);
            if ret != 0 {
                return ret;
            }
        }
        0
    }
}

/// Without `info`, only checks whether the filter is supported.
fn prepare_filters_one(mut info: Option<&mut PathWalkInfo<'_>>, options: &ListObjectsFilterOptions) -> bool {
    match &options.choice {
        ListObjectsFilterChoice::Disabled => {}
        ListObjectsFilterChoice::BlobNone => {
            if let Some(info) = info {
                info.blobs = false;
            }
        }
        &ListObjectsFilterChoice::BlobLimit(limit) => {
            if let Some(info) = info {
                if limit == 0 {
                    info.blobs = false;
                } else if info.blob_limit == 0 || info.blob_limit > limit {
                    info.blob_limit = limit;
                }
            }
        }
        ListObjectsFilterChoice::TreeDepth(depth) => {
            if *depth != 0 {
                error!("tree:{} filter not supported by the path-walk API", depth);
                return false;
            }
            if let Some(info) = info {
                info.trees = false;
                info.blobs = false;
            }
        }
        &ListObjectsFilterChoice::ObjectType(ty) => {
            if let Some(info) = info {
                info.commits &= ty == ObjectType::Commit;
                info.tags &= ty == ObjectType::Tag;
                info.trees &= ty == ObjectType::Tree;
                info.blobs &= ty == ObjectType::Blob;
                info.strict_types = true;
            }
        }
        ListObjectsFilterChoice::SparseOid(name) => {
            let Some(info) = info else { return true };
            if info.pl.is_some() {
                warning!("sparse filter cannot be combined with existing sparse patterns");
                return false;
            }
            let Ok(sparse_oid) = repo_get_oid_with_flags(info.revs.repo, name, GET_OID_BLOB) else {
                error!("unable to access sparse blob in '{}'", b(name));
                return false;
            };
            let mut pl = PatternList { use_cone_patterns: true, ..Default::default() };
            if !pl.add_from_blob(&sparse_oid, b"") {
                error!("unable to parse sparse filter data in '{}'", sparse_oid);
                return false;
            }
            if !pl.use_cone_patterns {
                warning!("sparse filter is not cone-mode compatible");
                return false;
            }
            info.pl = Some(pl);
        }
        ListObjectsFilterChoice::Combine(subs) => {
            return subs.iter().all(|sub| prepare_filters_one(info.as_deref_mut(), sub));
        }
        ListObjectsFilterChoice::Auto => {
            error!("object filter '{}' not supported by the path-walk API", b(options.spec()));
            return false;
        }
    }
    true
}

/// Given a set of options for filtering objects, tells whether the options
/// are compatible with the path-walk API.
pub fn path_walk_filter_compatible(options: &ListObjectsFilterOptions) -> bool {
    prepare_filters_one(None, options)
}

/// Given the configuration of `info`, walk the commits based on `info.revs` and
/// call `info.path_fn` on each discovered path.
///
/// Returns nonzero on an error.
pub fn walk_objects_by_path(info: &mut PathWalkInfo<'_>) -> i32 {
    let repo = info.revs.repo;
    trace2::region_enter("path-walk", "commit-walk", Some(repo));

    let filter = std::mem::take(&mut info.revs.filter);
    if !prepare_filters_one(Some(info), &filter) {
        info.revs.filter = filter;
        return -1;
    }

    if info.tags {
        info.revs.tag_objects = true;
    }

    // Ensure that prepare_walk() keeps all pending objects
    // even through an object type filter.
    info.revs.blob_objects = true;
    info.revs.tree_objects = true;
    if !info.revs.prepare_walk() {
        die!("failed to setup revision walk");
    }
    info.revs.blob_objects = info.blobs;
    info.revs.tree_objects = info.trees;

    // Walk trees to mark them as UNINTERESTING.
    // This is particularly important when 'edge_aggressive' is set.
    info.revs.edge_hint_aggressive = info.edge_aggressive;
    let mut root_trees = Vec::new();
    let mut show_edge = |commit: crate::alloc::CommitRef| {
        let Some(tree) = commit.tree(repo).map(|t| t.obj()) else { return };
        if commit.object.has(UNINTERESTING) {
            tree.set_flags(UNINTERESTING);
        }
        if !tree.has(SEEN) {
            tree.set_flags(SEEN);
            root_trees.push(tree.oid);
        }
    };
    mark_edges_uninteresting(info.revs, &mut show_edge, info.prune_all_uninteresting);

    info.revs.blob_objects = false;
    info.revs.tree_objects = false;

    let prune_data = &info.revs.prune_data;
    let exact_pathspecs = !prune_data.items.is_empty() && !prune_data.has_wildcard && prune_data.magic == 0;
    let mut ctx =
        PathWalkContext { info, paths_to_lists: HashMap::new(), path_stack: BTreeSet::new(), exact_pathspecs };

    // Insert a single list for the root tree into the paths.
    let root_tree_list = TypeAndOidList { ty: ObjectType::Tree, oids: root_trees, maybe_interesting: true };
    ctx.paths_to_lists.insert(ROOT_PATH.to_vec(), root_tree_list);
    ctx.push_to_stack(ROOT_PATH);

    trace2::region_enter("path-walk", "pending-walk", Some(repo));
    ctx.setup_pending_objects();
    trace2::region_leave("path-walk", "pending-walk", Some(repo));

    let mut commits_nr = 0;
    let mut commits = Vec::new();
    while let Some(c) = ctx.info.revs.get_revision() {
        commits_nr += 1;
        if ctx.info.commits {
            commits.push(c.object.oid);
        }

        // If we only care about commits, then skip trees.
        if !ctx.info.trees && !ctx.info.blobs {
            continue;
        }

        let Some(t) = c.tree(repo) else {
            return error!("unable to load root tree for commit {}", c.object.oid);
        };
        if !t.object.has(SEEN) {
            t.object.set_flags(SEEN);
            ctx.paths_to_lists.get_mut(ROOT_PATH).expect("just added").oids.push(t.object.oid);
        }
    }

    trace2::data_intmax("path-walk", Some(repo), "commits", commits_nr);
    trace2::region_leave("path-walk", "commit-walk", Some(repo));

    // Track all commits.
    let mut ret = 0;
    if !commits.is_empty() {
        ret = (ctx.info.path_fn)(b"", &commits, ObjectType::Commit);
    }

    trace2::region_enter("path-walk", "path-walk", Some(repo));
    let mut paths_nr = 0;
    if ret == 0 {
        ret = ctx.walk_paths(&mut paths_nr);
    }

    // Are there paths remaining? Likely they are from indexed objects.
    let remaining: Vec<Vec<u8>> = ctx.paths_to_lists.keys().cloned().collect();
    remaining.iter().for_each(|path| ctx.push_to_stack(path));
    if ret == 0 {
        ret = ctx.walk_paths(&mut paths_nr);
    }

    trace2::data_intmax("path-walk", Some(repo), "paths", paths_nr);
    trace2::region_leave("path-walk", "path-walk", Some(repo));
    ret
}
