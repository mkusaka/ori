//! `git last-modified`. Ported from builtin/last-modified.c.

use crate::alloc::CommitRef;
use crate::bloom::{BloomFilterSettings, BloomKey, get_bloom_filter};
use crate::commit::{GENERATION_NUMBER_INFINITY, compare_commits_by_gen_then_commit_date, list_iter};
use crate::commit_graph::{commit_graph_generation, get_bloom_filter_settings};
use crate::commit_slab::CommitSlab;
use crate::config::repo_config;
use crate::diff::*;
use crate::diffcore::DiffQueue;
use crate::environment::git_default_config;
use crate::ewah::Bitmap;
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::object_name::repo_peel_to_type;
use crate::parse_options::*;
use crate::prio_queue::PrioQueue;
use crate::quote::write_name_quoted;
use crate::repository::{Repository, the_repository};
use crate::revision::{BOTTOM, BOUNDARY, RevInfo, UNINTERESTING, setup_revisions};
use crate::stdio::stdout;
use crate::strmap::StrMap;
use crate::tree_diff::diff_tree_oid;
use crate::usage::b;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

// Remember to update object flag allocation in object.h
/// used instead of SEEN
const PARENT1: u32 = 1 << 16;
/// used instead of BOTTOM, BOUNDARY
const PARENT2: u32 = 1 << 17;

struct Entry {
    oid: ObjectId,
    key: Option<BloomKey>,
    diff_idx: usize,
}

/// The paths that still need a commit.
struct Paths {
    entries: StrMap<Entry>,
    nul_termination: bool,
}

struct LastModified {
    paths: Rc<RefCell<Paths>>,
    rev: RevInfo,
    bloom_filter_settings: Option<BloomFilterSettings>,

    all_paths: Vec<Vec<u8>>,
    /// Holds a bitmap for each commit we're working with. In the bitmap, each bit
    /// represents a path in `all_paths`. An active bit indicates the path still
    /// needs to be associated to a commit.
    active_paths: CommitSlab<Option<Bitmap>>,
}

impl Paths {
    fn emit(&self, path: &[u8], commit: CommitRef) {
        let mut out = stdout();
        if commit.object.has(BOUNDARY) {
            out.putc(b'^');
        }
        out.printf(format_args!("{}\t", commit.object.oid));

        if self.nul_termination {
            out.write(path);
            out.putc(0);
        } else {
            write_name_quoted(path, &mut out, b'\n');
        }
    }

    fn mark_path(&mut self, path: &[u8], oid: Option<&ObjectId>, commit: CommitRef) {
        // Is it even a path that we are interested in?
        let Some(ent) = self.entries.get(path) else { return };

        // Is it arriving at a version of interest, or is it from a side branch
        // which did not contribute to the final state?
        if oid.is_some_and(|oid| *oid != ent.oid) {
            return;
        }

        self.emit(path, commit);
        self.entries.remove(path);
    }

    fn last_modified_diff(&mut self, queue: &DiffQueue, commit: CommitRef) {
        for p in queue {
            // There's no point in feeding a deletion, as it could
            // not have resulted in our current state, which
            // actually has the file.
            //
            // Otherwise, we care only that we somehow arrived at
            // a final oid state. Note that this covers some
            // potentially controversial areas, including:
            //
            //  1. A rename or copy will be found, as it is the
            //     first time the content has arrived at the given
            //     path.
            //
            //  2. Even a non-content modification like a mode or
            //     type change will trigger it.
            //
            // We take the inclusive approach for now, and find
            // anything which impacts the path. Options to tweak
            // the behavior (e.g., to "--follow" the content across
            // renames) can come later.
            if p.status.get() != DIFF_STATUS_DELETED {
                self.mark_path(&p.two.path.borrow(), Some(&p.two.oid.get()), commit);
            }
        }
    }
}

impl LastModified {
    fn active_paths_for(&mut self, c: CommitRef) -> &mut Bitmap {
        self.active_paths.at(c).get_or_insert_with(Bitmap::new)
    }

    fn populate_paths_from_revs(&mut self) -> i32 {
        // Create a copy of the options. In this copy a callback is
        // set that when called adds entries to `paths`.
        // This copy is used to diff the tree of the target revision against an
        // empty tree. This results in all paths in the target revision being
        // listed. After `paths` is populated, we don't need this copy no more.
        let mut diffopt = self.rev.diffopt.copy();
        diffopt.output_format = DIFF_FORMAT_CALLBACK;
        let (paths, settings) = (self.paths.clone(), self.bloom_filter_settings);
        diffopt.format_callback = Some(Rc::new(move |queue, _| {
            for p in queue {
                let path = p.two.path.borrow();
                let key = settings.as_ref().map(|settings| BloomKey::new(&path, settings));
                paths.borrow_mut().entries.put(&path, Entry { oid: p.two.oid.get(), key, diff_idx: 0 });
            }
        }));

        let r = self.rev.repo;
        let mut num_interesting = 0;
        for obj in &self.rev.pending {
            if obj.item.has(UNINTERESTING) {
                continue;
            }

            num_interesting += 1;
            if num_interesting > 1 {
                return error!("last-modified can only operate on one commit at a time");
            }

            if repo_peel_to_type(r, obj.path.as_deref(), Some(obj.item), ObjectType::Commit).is_none() {
                return error!(
                    "revision argument '{}' is a {}, not a commit-ish",
                    b(obj.name.as_deref().unwrap_or_default()),
                    obj.item.type_().name()
                );
            }

            diff_tree_oid(Some(r.hash_algo().empty_tree()), Some(&obj.item.oid), b"", &mut diffopt);
            diff_flush(&mut diffopt);
        }
        0
    }

    fn maybe_changed_path(&mut self, origin: CommitRef) -> bool {
        if self.bloom_filter_settings.is_none() || commit_graph_generation(origin) == GENERATION_NUMBER_INFINITY {
            return true;
        }
        let Some(filter) = get_bloom_filter(self.rev.repo, origin) else { return true };

        let paths = self.paths.clone();
        let paths = paths.borrow();
        let active = self.active_paths_for(origin);
        paths.entries.iter().any(|(_, ent)| {
            // An empty filter tells nothing.
            active.get(ent.diff_idx) && ent.key.as_ref().is_none_or(|key| filter.contains(key).unwrap_or(true))
        })
    }

    fn process_parent(
        &mut self,
        queue: &mut PrioQueue<'_, CommitRef>,
        c: CommitRef,
        parent: CommitRef,
        parent_i: usize,
    ) {
        if parent.parse(self.rev.repo) != 0 {
            return;
        }

        // The first time entering this function for this commit (i.e. first parent)
        // see if Bloom filters will tell us it's worth to do the diff.
        if parent_i != 0 || self.maybe_changed_path(c) {
            diff_tree_oid(Some(&parent.object.oid), Some(&c.object.oid), b"", &mut self.rev.diffopt);
            diffcore_std(&mut self.rev.diffopt);
        }

        // Test each path for TREESAME-ness against the parent. If a path is
        // TREESAME, pass it on to this parent.
        //
        // First, collect all paths that are *not* TREESAME.
        // Then, pass paths that *are* TREESAME and active to the parent.
        let mut changed = vec![false; self.all_paths.len()];
        for fp in std::mem::take(&mut self.rev.diffopt.queue) {
            if let Some(ent) = self.paths.borrow().entries.get(&fp.two.path.borrow()) {
                changed[ent.diff_idx] = true;
            }
        }
        let mut active_c = self.active_paths.at(c).take().unwrap_or_default();
        let active_p = self.active_paths_for(parent);
        for (i, changed) in changed.into_iter().enumerate() {
            if !changed && active_c.get(i) {
                active_c.unset(i);
                active_p.set(i);
            }
        }
        let any_active = !active_p.is_empty();
        *self.active_paths.at(c) = Some(active_c);

        // If parent has any active paths, put it on the queue (if not already).
        if any_active && !parent.object.has(PARENT1) {
            parent.object.set_flags(PARENT1);
            queue.put(parent);
        }
        if !parent.object.has(PARENT1) {
            *self.active_paths.at(parent) = None;
        }
    }

    fn run(&mut self) {
        let r = self.rev.repo;
        let mut queue = PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_gen_then_commit_date(*a, *b));
        let mut not_queue =
            PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_gen_then_commit_date(*a, *b));

        let commit = Rc::new(Cell::new(None));
        let (paths, current) = (self.paths.clone(), commit.clone());
        self.rev.diffopt.output_format = DIFF_FORMAT_CALLBACK;
        self.rev.diffopt.format_callback = Some(Rc::new(move |queue, _| {
            let Some(commit) = current.get() else { BUG!("no commit") };
            paths.borrow_mut().last_modified_diff(queue, commit);
        }));
        self.rev.no_walk = true;

        self.rev.prepare_walk();

        let max_count = self.rev.max_count;
        let mut queue_popped = 0;

        // The commits hold the set of boundary commits for our walk.
        //
        // Loop through each such commit, and place it in the appropriate queue.
        for c in list_iter(self.rev.commits.get()) {
            if c.object.has(BOTTOM) {
                not_queue.put(c);
                c.object.set_flags(PARENT2);
            } else if !c.object.has(PARENT1) {
                // If the commit is a starting point (and hasn't been
                // seen yet), then initialize the set of interesting
                // paths, too.
                queue.put(c);
                c.object.set_flags(PARENT1);

                let n = self.all_paths.len();
                let active = self.active_paths_for(c);
                (0..n).for_each(|i| active.set(i));
            }
        }

        while let Some(c) = queue.get() {
            queue_popped += i32::from(max_count >= 0);
            if (max_count >= 0 && max_count < queue_popped) || c.object.has(PARENT2) {
                // Either a boundary commit, or we have already seen too
                // many others. Either way, stop here.
                c.object.set_flags(PARENT2 | BOUNDARY);
                commit.set(Some(c));
                let empty_tree = r.hash_algo().empty_tree();
                diff_tree_oid(Some(empty_tree), Some(&c.object.oid), b"", &mut self.rev.diffopt);
                diff_flush(&mut self.rev.diffopt);
            } else if c.parse(r) == 0 {
                self.process_commit(&mut queue, &mut not_queue, c);
            }
            *self.active_paths.at(c) = None;
        }

        if !self.paths.borrow().entries.is_empty() {
            BUG!("paths remaining beyond boundary in last-modified");
        }
    }

    fn process_commit(
        &mut self,
        queue: &mut PrioQueue<'_, CommitRef>,
        not_queue: &mut PrioQueue<'_, CommitRef>,
        c: CommitRef,
    ) {
        // Make sure that 'c' isn't reachable from anything
        // in the '--not' queue.
        while let Some(n) = not_queue.get() {
            if n.parse(self.rev.repo) != 0 {
                continue;
            }

            for p in list_iter(n.parents()) {
                if !p.object.has(PARENT2) {
                    not_queue.put(p);
                    p.object.set_flags(PARENT2);
                }
            }

            if commit_graph_generation(n) < commit_graph_generation(c) {
                break;
            }
        }

        // Look at each parent and pass on each path that's TREESAME
        // with that parent. Stop early when no active paths remain.
        for (parent_i, parent) in list_iter(c.parents()).enumerate() {
            self.process_parent(queue, c, parent, parent_i);

            if self.active_paths_for(c).is_empty() {
                break;
            }
        }

        // Paths that remain active, or not TREESAME with any parent,
        // were changed by 'c'.
        let active_c = self.active_paths.at(c).take().unwrap_or_default();
        for (i, path) in self.all_paths.iter().enumerate() {
            if active_c.get(i) {
                self.paths.borrow_mut().mark_path(path, None, c);
            }
        }
    }
}

pub fn cmd_last_modified(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    repo: Option<&'static Repository>,
) -> i32 {
    const USAGE: &[&str] = &[
        "git last-modified [--recursive] [--show-trees] [--max-depth=<depth>] [-z]\n                  [<revision-range>] [[--] <pathspec>...]",
    ];
    let r = repo.unwrap_or_else(the_repository);
    let (max_depth, show_trees, nul_termination) = (Cell::new(0), Cell::new(false), Cell::new(false));
    let options = [
        opt_set_int(b'r', "recursive", &max_depth, "recurse into subtrees", -1),
        opt_bool(b't', "show-trees", &show_trees, "show tree entries when recursing into subtrees"),
        opt_integer(0, "max-depth", &max_depth, "maximum tree depth to recurse").flags(PARSE_OPT_NONEG),
        opt_bool(b'z', "", &nul_termination, "lines are separated with NUL character"),
    ];

    let flags = PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_DASHDASH;
    parse_options(&mut args, prefix, &options, USAGE, flags);

    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));

    let mut rev = RevInfo::new(r, prefix);
    rev.def = Some(b"HEAD".to_vec());
    rev.combine_merges = true;
    rev.show_root_diff = true;
    rev.boundary = 1;
    rev.no_commit_id = true;
    rev.diff = true;
    rev.diffopt.flags.no_recursive_diff_tree_combined = true;
    rev.diffopt.flags.recursive = true;
    rev.diffopt.flags.tree_in_recursive = show_trees.get();
    rev.diffopt.max_depth = max_depth.get();
    rev.diffopt.max_depth_valid = max_depth.get() >= 0;

    let args = setup_revisions(args, &mut rev, None);
    if args.len() > 1 {
        error!("unknown last-modified argument: {}", b(&args[1]));
        usage_with_options(USAGE, &options);
    }

    let paths = Paths { entries: StrMap::new(), nul_termination: nul_termination.get() };
    let mut lm = LastModified {
        paths: Rc::new(RefCell::new(paths)),
        rev,
        bloom_filter_settings: get_bloom_filter_settings(r),
        all_paths: Vec::new(),
        active_paths: CommitSlab::default(),
    };
    if lm.populate_paths_from_revs() < 0 {
        return -1;
    }

    lm.all_paths = lm.paths.borrow().entries.collect_keys();
    for (i, path) in lm.all_paths.iter().enumerate() {
        if let Some(ent) = lm.paths.borrow_mut().entries.get_mut(path) {
            ent.diff_idx = i;
        }
    }

    lm.run();
    0
}
