//! Preparing the walk, limiting and simplifying the history, and returning the
//! commits.

use super::*;
#[path = "discover.rs"]
mod discover;
use discover::Step;

struct InterestingParents<I, F> {
    iter: I,
    enqueue: F,
    first_only: bool,
    done: bool,
}

impl<I: Iterator<Item = Step<CommitRef>>, F: FnMut(CommitRef)> discover::Walk for InterestingParents<I, F> {
    type Id = CommitRef;
    fn next(&mut self) -> Step<CommitRef> {
        if self.done {
            return Step::End;
        }
        self.done = self.first_only;
        self.iter.next().unwrap_or(Step::End)
    }
    fn seen(&self, p: CommitRef) -> bool {
        p.object.has(SEEN)
    }
    fn enqueue(&mut self, p: CommitRef) {
        (self.enqueue)(p);
    }
}
use crate::commit::{
    AuthorDateSlab, compare_commits_by_author_date, compare_commits_by_gen_then_commit_date, list_copy, list_insert,
    list_sort_by_date, record_author_date, sort_in_topological_order,
};
use crate::commit_reach::reduce_heads;
use crate::environment::get_log_output_encoding;
use crate::ident::apply_mailmap_to_header;
use crate::line_log::{line_log_filter, line_log_process_ranges_arbitrary_commit};
use crate::notes::format_display_notes;
use crate::object::add_object_array;
use crate::odb::{ForEachObjectOptions, ODB_FOR_EACH_OBJECT_PROMISOR_ONLY};
use crate::packfile::{has_object_kept_pack, has_object_pack};
use crate::patch_ids::PatchIds;
use crate::pretty::repo_logmsg_reencode;

/// How many extra uninteresting commits we want to see..
const SLOP: i32 = 5;

#[path = "limit.rs"]
mod limit;

struct LimitWalk<'a> {
    revs: &'a mut RevInfo,
    queue: PrioQueue<'static, CommitRef>,
    interesting_cache: Option<CommitRef>,
    date: Timestamp,
    slop: i32,
    newlist: ListAppender,
}

impl limit::Limit for LimitWalk<'_> {
    type Id = CommitRef;

    fn process_next(&mut self) -> limit::Pop<CommitRef> {
        let Some(commit) = self.queue.get() else { return limit::Pop::End };
        if Some(commit) == self.interesting_cache {
            self.interesting_cache = None;
        }
        if self.revs.max_age != NO_AGE && commit.date() < self.revs.max_age {
            commit.object.set_flags(UNINTERESTING);
        }
        if !self.revs.process_parents(commit, Some(&mut self.queue)) {
            return limit::Pop::Error;
        }
        limit::Pop::Commit(commit)
    }

    fn negative(&self, commit: CommitRef) -> bool {
        commit.object.has(UNINTERESTING)
    }

    fn mark_and_check(&mut self, commit: CommitRef) -> bool {
        mark_parents_uninteresting(self.revs.exclude_first_parent_only, commit);
        self.slop = still_interesting(&mut self.queue, self.date, self.slop, &mut self.interesting_cache);
        self.slop != 0
    }

    fn filtered(&self, commit: CommitRef) -> bool {
        let revs = &self.revs;
        (revs.min_age != NO_AGE && commit.date() > revs.min_age && !revs.line_level_traverse)
            || (revs.max_age_as_filter != NO_AGE && commit.date() < revs.max_age_as_filter && !revs.line_level_traverse)
    }

    fn append(&mut self, commit: CommitRef) {
        self.date = commit.date();
        self.newlist.push(commit);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CommitAction {
    Ignore,
    Show,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RewriteResult {
    Ok,
    NoParents,
    Error,
}

/// `rewrite_parent_fn_t`
pub type RewriteParentFn = fn(&mut RevInfo, &Cell<CommitRef>) -> RewriteResult;

/// `struct topo_walk_info`
pub(super) struct TopoWalkInfo {
    min_generation: Timestamp,
    explore_queue: PrioQueue<'static, CommitRef>,
    indegree_queue: PrioQueue<'static, CommitRef>,
    topo_queue: PrioQueue<'static, CommitRef>,
    indegree: CommitSlab<i32>,
    author_date: Rc<RefCell<AuthorDateSlab>>,
}

thread_local! {
    static TOPO_WALK_ATEXIT_REGISTERED: Cell<bool> = const { Cell::new(false) };
    static COUNT_EXPLORE_WALKED: Cell<i64> = const { Cell::new(0) };
    static COUNT_INDEGREE_WALKED: Cell<i64> = const { Cell::new(0) };
    static COUNT_TOPO_WALKED: Cell<i64> = const { Cell::new(0) };
}

fn trace2_topo_walk_statistics_atexit() {
    let mut jw = JsonWriter::new();
    jw.object_begin(false);
    jw.object_intmax("count_explore_walked", COUNT_EXPLORE_WALKED.get());
    jw.object_intmax("count_indegree_walked", COUNT_INDEGREE_WALKED.get());
    jw.object_intmax("count_topo_walked", COUNT_TOPO_WALKED.get());
    jw.end();
    trace2::data_json("topo_walk", Some(the_repository()), "statistics", &jw);
}

fn everybody_uninteresting(orig: &PrioQueue<'static, CommitRef>, interesting_cache: &mut Option<CommitRef>) -> bool {
    if interesting_cache.is_some_and(|commit| !commit.object.has(UNINTERESTING)) {
        return false;
    }
    match orig.iter().find(|commit| !commit.object.has(UNINTERESTING)) {
        Some(commit) => {
            *interesting_cache = Some(*commit);
            false
        }
        None => true,
    }
}

fn still_interesting(
    src: &mut PrioQueue<'static, CommitRef>,
    date: Timestamp,
    slop: i32,
    interesting_cache: &mut Option<CommitRef>,
) -> i32 {
    // Since src is sorted by date, it is enough to peek at the
    // first entry to compare dates.  No entry at all means done.
    let Some(commit) = src.peek() else { return 0 };
    if date <= commit.date() {
        return SLOP;
    }

    // Does the source list still have interesting commits in
    // it? Definitely not done..
    if !everybody_uninteresting(src, interesting_cache) {
        return SLOP;
    }

    // Ok, we're closing in..
    slop - 1
}

/// "rev-list --ancestry-path=C_0 [--ancestry-path=C_1 ...] A..B"
/// computes commits that are ancestors of B but not ancestors of A but
/// further limits the result to those that have any of C in their
/// ancestry path (i.e. are either ancestors of any of C, descendants
/// of any of C, or are any of C). If --ancestry-path is specified with
/// no commit, we use all bottom commits for C.
///
/// Before this function is called, ancestors of C will have already
/// been marked with ANCESTRY_PATH previously.
///
/// This takes the list of bottom commits and the result of "A..B"
/// without --ancestry-path, and limits the latter further to the ones
/// that have any of C in their ancestry path. Since the ancestors of C
/// have already been marked (a prerequisite of this function), we just
/// need to mark the descendants, then exclude any commit that does not
/// have any of these marks.
fn limit_to_ancestry(bottoms: CommitList, list: CommitList) {
    // Reverse the list so that it will be likely that we would
    // process parents before children.
    let mut rlist: Vec<CommitRef> = list_iter(list).collect();
    rlist.reverse();

    for c in list_iter(bottoms) {
        c.object.set_flags(TMP_MARK);
    }

    // Mark the ones that can reach bottom commits in "list",
    // in a bottom-up fashion.
    loop {
        let mut made_progress = false;
        for c in &rlist {
            if c.object.flags() & (TMP_MARK | UNINTERESTING) == 0
                && list_iter(c.parents()).any(|parent| parent.object.has(TMP_MARK))
            {
                c.object.set_flags(TMP_MARK);
                made_progress = true;
            }
        }
        if !made_progress {
            break;
        }
    }

    // NEEDSWORK: decide if we want to remove parents that are
    // not marked with TMP_MARK from commit->parents for commits
    // in the resulting list.  We may not want to do that, though.

    // The ones that are not marked with either TMP_MARK or
    // ANCESTRY_PATH are uninteresting
    for c in list_iter(list) {
        if c.object.flags() & (TMP_MARK | ANCESTRY_PATH) == 0 {
            c.object.set_flags(UNINTERESTING);
        }
    }

    // We are done with TMP_MARK and ANCESTRY_PATH
    for c in list_iter(list).chain(list_iter(bottoms)) {
        c.object.clear_flags(TMP_MARK | ANCESTRY_PATH);
    }
}

fn mark_redundant_parents(commit: CommitRef) -> i32 {
    let parents: Vec<CommitRef> = list_iter(commit.parents()).collect();
    let h = reduce_heads(&parents);

    // Not ready to remove items yet, just mark them for now, based
    // on the output of reduce_heads(). reduce_heads outputs the reduced
    // set in its original order, so this isn't too hard.
    let mut pn = h.iter().peekable();
    let (mut i, mut marked) = (0, 0);
    for po in &parents {
        if pn.next_if_eq(&po).is_some() {
            i += 1;
        } else {
            po.object.set_flags(TMP_MARK);
            marked += 1;
        }
    }

    if i != h.len() || h.len() + marked != parents.len() {
        die!("mark_redundant_parents {} {} {} {}", parents.len(), h.len(), i, marked);
    }
    marked as i32
}

fn mark_treesame_root_parents(commit: CommitRef) -> i32 {
    let mut marked = 0;
    for parent in list_iter(commit.parents()) {
        if parent.parents().is_none() && parent.object.has(TREESAME) {
            parent.object.set_flags(TMP_MARK);
            marked += 1;
        }
    }
    marked
}

fn test_flag_and_insert(q: &mut PrioQueue<'static, CommitRef>, c: CommitRef, flag: u32) {
    if !c.object.has(flag) {
        c.object.set_flags(flag);
        q.put(c);
    }
}

/// `reset_revision_walk()`
pub fn reset_revision_walk() {
    the_repository().parsed_objects.clear_flags(SEEN | ADDED | SHOWN | TOPO_WALK_EXPLORED | TOPO_WALK_INDEGREE);
}

fn rewrite_one(revs: &mut RevInfo, pp: &Cell<CommitRef>) -> RewriteResult {
    let mut queue = new_commit_queue();
    let ret = revs.rewrite_one_1(pp, &mut queue);
    while let Some(item) = queue.get() {
        revs.commit_queue.put(item);
    }
    ret
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RevWalkMode {
    Reflog,
    Topo,
    Limited,
    NoWalk,
    Streaming,
}

impl RevInfo {
    /// Whether the parents could be processed; otherwise the repository is
    /// corrupt.
    fn process_parents(&mut self, commit: CommitRef, mut queue: Option<&mut PrioQueue<'static, CommitRef>>) -> bool {
        if commit.object.has(ADDED)
            || self.do_not_die_on_missing_objects && self.missing_commits.contains(&commit.object.oid)
        {
            return true;
        }
        commit.object.set_flags(ADDED);

        if self.include_check.as_ref().is_some_and(|check| !check(commit)) {
            return true;
        }

        let mut enqueue = |p: CommitRef| {
            p.object.set_flags(SEEN | NOT_USER_GIVEN);
            if let Some(queue) = &mut queue {
                queue.put(p);
            }
        };

        // If the commit is uninteresting, don't try to
        // prune parents - we want the maximal uninteresting
        // set.
        //
        // Normally we haven't parsed the parent
        // yet, so we won't have a parent of a parent
        // here. However, it may turn out that we've
        // reached this commit some other way (where it
        // wasn't uninteresting), in which case we need
        // to mark its parents recursively too..
        if commit.object.has(UNINTERESTING) {
            for p in list_iter(commit.parents()) {
                p.object.set_flags(UNINTERESTING | CHILD_VISITED);
                if p.parse_gently(self.repo, true) >= 0 {
                    if p.parents().is_some() {
                        mark_parents_uninteresting(self.exclude_first_parent_only, p);
                    }
                    if !p.object.has(SEEN) {
                        enqueue(p);
                    }
                }
                if self.exclude_first_parent_only {
                    break;
                }
            }
            return true;
        }

        // Ok, the commit wasn't uninteresting. Try to
        // simplify the commit history and find the parent
        // that has no differences in the path set if one exists.
        self.try_to_simplify_commit(commit);

        if self.no_walk {
            return true;
        }

        let pass_flags = commit.object.flags() & (SYMMETRIC_LEFT | ANCESTRY_PATH);
        let gently = self.ignore_missing_links || self.exclude_promisor_objects || self.do_not_die_on_missing_objects;

        let first_only = self.first_parent_only;
        let iter = list_iter(commit.parents()).map(|p| {
            if p.parse_gently(self.repo, gently) < 0 {
                if self.exclude_promisor_objects && is_promisor_object(self.repo, &p.object.oid) {
                    return Step::Skip;
                }
                if !self.do_not_die_on_missing_objects {
                    return Step::Error;
                }
                self.missing_commits.insert(p.object.oid);
            }
            if let Some(sources) = &mut self.sources
                && sources.at(p).is_none()
            {
                *sources.at(p) = sources.at(commit).clone();
            }
            p.object.set_flags(pass_flags | CHILD_VISITED);
            Step::Visit(p)
        });
        discover::discover(&mut InterestingParents { iter, enqueue, first_only, done: false })
    }

    fn cherry_pick_list(&mut self, list: CommitList) {
        // First count the commits on the left and on the right
        let (mut left_count, mut right_count) = (0, 0);
        for commit in list_iter(list) {
            let flags = commit.object.flags();
            if flags & BOUNDARY != 0 {
            } else if flags & SYMMETRIC_LEFT != 0 {
                left_count += 1;
            } else {
                right_count += 1;
            }
        }
        if left_count == 0 || right_count == 0 {
            return;
        }

        let left_first = left_count < right_count;
        let mut ids = PatchIds::new(self.repo);
        ids.diffopts.pathspec = self.diffopt.pathspec.clone();

        // Compute patch-ids for one side
        for commit in list_iter(list) {
            // If we have fewer left, left_first is set and we omit
            // commits on the right branch in this loop.  If we have
            // fewer right, we skip the left ones.
            if !commit.object.has(BOUNDARY) && left_first == commit.object.has(SYMMETRIC_LEFT) {
                ids.add(commit);
            }
        }

        // either cherry_mark or cherry_pick are true
        let cherry_flag = if self.cherry_mark { PATCHSAME } else { SHOWN };

        // Check the other side
        for commit in list_iter(list) {
            // If we have fewer left, left_first is set and we omit
            // commits on the left branch in this loop.
            if commit.object.has(BOUNDARY) || left_first == commit.object.has(SYMMETRIC_LEFT) {
                continue;
            }

            // Have we seen the same patch id?
            for same in ids.matches(commit) {
                commit.object.set_flags(cherry_flag);
                same.object.set_flags(cherry_flag);
            }
        }
    }

    /// Before walking the history, add the set of "negative" refs the
    /// caller has asked to exclude to the bottom list.
    ///
    /// This is used to compute "rev-list --ancestry-path A..B", as we need
    /// to filter the result of "A..B" further to the ones that can actually
    /// reach A.
    fn collect_bottom_commits(&self, list: CommitList) {
        for commit in list_iter(list).filter(|commit| commit.object.has(BOTTOM)) {
            list_insert(commit, &self.ancestry_path_bottoms);
        }
    }

    /// Assumes either left_only or right_only is set
    fn limit_left_right(&self, list: CommitList) {
        for commit in list_iter(list) {
            if commit.object.has(SYMMETRIC_LEFT) == self.right_only {
                commit.object.set_flags(SHOWN);
            }
        }
    }

    fn limit_list(&mut self) -> bool {
        let newlist = ListAppender::default();
        let mut queue = new_commit_queue();

        if self.ancestry_path_implicit_bottoms {
            self.collect_bottom_commits(self.commits.get());
            if self.ancestry_path_bottoms.get().is_none() {
                die!("--ancestry-path given but there are no bottom commits");
            }
        }

        while let Some(commit) = pop_commit(&self.commits) {
            queue.put(commit);
        }

        let mut walk =
            LimitWalk { revs: self, queue, interesting_cache: None, date: crate::date::TIME_MAX, slop: SLOP, newlist };
        if !limit::drain(&mut walk) {
            return false;
        }
        let newlist = walk.newlist.list();
        if self.cherry_pick || self.cherry_mark {
            self.cherry_pick_list(newlist);
        }

        if self.left_only || self.right_only {
            self.limit_left_right(newlist);
        }

        if self.ancestry_path {
            limit_to_ancestry(self.ancestry_path_bottoms.get(), newlist);
        }

        // Check if any commits have become TREESAME by some of their parents
        // becoming UNINTERESTING.
        if self.limiting_can_increase_treesame() {
            for c in list_iter(newlist) {
                if c.object.flags() & (UNINTERESTING | TREESAME) == 0 {
                    self.update_treesame(c);
                }
            }
        }

        self.commits.set(newlist);
        true
    }

    fn remove_duplicate_parents(&mut self, commit: CommitRef) -> usize {
        let have_treesame = self.treesame_mut(commit).is_some();

        // Examine existing parents while marking ones we have seen...
        let surviving_parents = self.remove_parents_with(commit, |revs, parent, nth_parent| {
            if parent.object.has(TMP_MARK) {
                if have_treesame {
                    revs.compact_treesame(commit, nth_parent);
                }
                return true;
            }
            parent.object.set_flags(TMP_MARK);
            false
        });
        // clear the temporary mark
        for parent in list_iter(commit.parents()) {
            parent.object.clear_flags(TMP_MARK);
        }
        // no update_treesame() - removing duplicates can't affect TREESAME
        surviving_parents
    }

    /// Removes a parent from the list, then calls `removed` for what depends on
    /// the list; `is_removed` decides on that. Returns the number of parents
    /// that are left.
    fn remove_parents_with(
        &mut self,
        commit: CommitRef,
        mut remove: impl FnMut(&mut RevInfo, CommitRef, usize) -> bool,
    ) -> usize {
        let mut nth_parent = 0;
        let mut pp = commit.parents_cell();
        while let Some(p) = pp.get() {
            let parent = p.item.get();
            // compact_treesame() looks at the list without the parent.
            pp.set(p.next.get());
            if remove(self, parent, nth_parent) {
                p.next.set(None);
                list_free(Some(p));
                continue;
            }
            pp.set(Some(p));
            nth_parent += 1;
            pp = &p.next;
        }
        nth_parent
    }

    /// Awkward naming - this means one parent we are TREESAME to.
    /// cf mark_treesame_root_parents: root parents that are TREESAME (to an
    /// empty tree). Better name suggestions?
    fn leave_one_treesame_to_parent(&mut self, commit: CommitRef) -> i32 {
        let mut marked = None;
        let treesame = self.treesame_mut(commit).map(|st| &**st).unwrap_or_default();
        for (parent, _) in list_iter(commit.parents()).zip(treesame).filter(|(_, same)| **same) {
            if !parent.object.has(TMP_MARK) {
                return 0;
            }
            marked = marked.or(Some(parent));
        }

        // If we are TREESAME to a marked-for-deletion parent, but not to any
        // unmarked parents, unmark the first TREESAME parent. This is the
        // parent that the default simplify_history==1 scan would have followed,
        // and it doesn't make sense to omit that path when asking for a
        // simplified full history. Retaining it improves the chances of
        // understanding odd missed merges that took an old version of a file.
        //
        // Example:
        //
        //   I--------*X       A modified the file, but mainline merge X used
        //    \       /        "-s ours", so took the version from I. X is
        //     `-*A--'         TREESAME to I and !TREESAME to A.
        //
        // Default log from X would produce "I". Without this check,
        // --full-history --simplify-merges would produce "I-A-X", showing
        // the merge commit X and that it changed A, but not making clear that
        // it had just taken the I version. With this check, the topology above
        // is retained.
        //
        // Note that it is possible that the simplification chooses a different
        // TREESAME parent from the default, in which case this test doesn't
        // activate, and we _do_ drop the default parent. Example:
        //
        //   I------X         A modified the file, but it was reverted in B,
        //    \    /          meaning mainline merge X is TREESAME to both
        //    *A-*B           parents.
        //
        // Default log would produce "I" by following the first parent;
        // --full-history --simplify-merges will produce "I-A-B". But this is a
        // reasonable result - it presents a logical full history leading from
        // I to X, and X is not an important merge.
        match marked {
            Some(marked) => {
                marked.object.clear_flags(TMP_MARK);
                1
            }
            None => 0,
        }
    }

    fn remove_marked_parents(&mut self, commit: CommitRef) -> usize {
        let mut removed = false;
        let nth_parent = self.remove_parents_with(commit, |revs, parent, nth_parent| {
            if !parent.object.has(TMP_MARK) {
                return false;
            }
            parent.object.clear_flags(TMP_MARK);
            removed = true;
            revs.compact_treesame(commit, nth_parent);
            true
        });

        // Removing parents can only increase TREESAMEness
        if removed && !commit.object.has(TREESAME) {
            self.update_treesame(commit);
        }
        nth_parent
    }

    fn simplify_one(&mut self, commit: CommitRef, tail: &mut ListAppender) {
        // Have we handled this one?
        if self.merge_simplification.contains_key(&commit) {
            return;
        }

        // An UNINTERESTING commit simplifies to itself, so does a
        // root commit.  We do not rewrite parents of such commit
        // anyway.
        if commit.object.has(UNINTERESTING) || commit.parents().is_none() {
            self.merge_simplification.insert(commit, commit);
            return;
        }

        // Do we know what commit all of our parents that matter
        // should be rewritten to?  Otherwise we are not ready to
        // rewrite this one yet.
        let relevant = if self.first_parent_only { 1 } else { usize::MAX };
        let mut ready = true;
        for p in list_iter(commit.parents()).take(relevant) {
            if !self.merge_simplification.contains_key(&p) {
                tail.push(p);
                ready = false;
            }
        }
        if !ready {
            tail.push(commit);
            return;
        }

        // Rewrite our list of parents. Note that this cannot
        // affect our TREESAME flags in any way - a commit is
        // always TREESAME to its simplification.
        for p in list_nodes(commit.parents()).take(relevant) {
            p.item.set(self.merge_simplification[&p.item.get()]);
        }

        let mut cnt = if self.first_parent_only { 1 } else { self.remove_duplicate_parents(commit) };

        // It is possible that we are a merge and one side branch
        // does not have any commit that touches the given paths;
        // in such a case, the immediate parent from that branch
        // will be rewritten to be the merge base.
        //
        //      o----X		X: the commit we are looking at;
        //     /    /		o: a commit that touches the paths;
        // ---o----'
        //
        // Further, a merge of an independent branch that doesn't
        // touch the path will reduce to a treesame root parent:
        //
        //  ----o----X		X: the commit we are looking at;
        //          /		o: a commit that touches the paths;
        //         r		r: a root commit not touching the paths
        //
        // Detect and simplify both cases.
        if 1 < cnt {
            let mut marked = mark_redundant_parents(commit);
            marked += mark_treesame_root_parents(commit);
            if marked != 0 {
                marked -= self.leave_one_treesame_to_parent(commit);
            }
            if marked != 0 {
                cnt = self.remove_marked_parents(commit);
            }
        }

        // A commit simplifies to itself if it is a root, if it is
        // UNINTERESTING, if it touches the given paths, or if it is a
        // merge and its parents don't simplify to one relevant commit
        // (the first two cases are already handled at the beginning of
        // this function).
        //
        // Otherwise, it simplifies to what its sole relevant parent
        // simplifies to.
        let to_itself = cnt == 0
            || commit.object.has(UNINTERESTING)
            || !commit.object.has(TREESAME)
            || self.show_pulls && commit.object.has(PULL_MERGE);
        let simplified = match self.one_relevant_parent(commit.parents()) {
            // A parent that is not known yet is NULL in C, so that this commit is
            // not known, either.
            Some(parent) if !to_itself => self.merge_simplification.get(&parent).copied(),
            _ => Some(commit),
        };
        if let Some(simplified) = simplified {
            self.merge_simplification.insert(commit, simplified);
        }
    }

    fn simplify_merges(&mut self) {
        if !self.prune {
            return;
        }

        // feed the list reversed
        let list = Cell::new(None);
        for commit in list_iter(self.commits.get()) {
            list_insert(commit, &list);
        }
        while list.get().is_some() {
            let mut yet_to_do = ListAppender::default();
            while let Some(commit) = pop_commit(&list) {
                self.simplify_one(commit, &mut yet_to_do);
            }
            list.set(yet_to_do.list());
        }

        // clean up the result, removing the simplified ones
        let mut kept = ListAppender::default();
        while let Some(commit) = pop_commit(&self.commits) {
            if self.merge_simplification.get(&commit) == Some(&commit) {
                kept.push(commit);
            }
        }
        self.commits.set(kept.list());
    }

    fn set_children(&mut self) {
        let Some(children) = &mut self.children else { return };
        for commit in list_iter(self.commits.get()) {
            for parent in list_iter(commit.parents()) {
                let list = Cell::from_mut(children.entry(parent).or_default());
                list_insert(commit, list);
            }
        }
    }

    fn explore_walk_step(&mut self, info: &mut TopoWalkInfo) {
        let Some(c) = info.explore_queue.get() else { return };
        if c.parse_gently(self.repo, true) < 0 {
            return;
        }
        count(&COUNT_EXPLORE_WALKED);

        if self.sort_order == RevSortOrder::ByAuthorDate {
            record_author_date(self.repo, &mut info.author_date.borrow_mut(), c);
        }

        if self.max_age != NO_AGE && c.date() < self.max_age {
            c.object.set_flags(UNINTERESTING);
        }

        if !self.process_parents(c, None) {
            return;
        }

        if c.object.has(UNINTERESTING) {
            mark_parents_uninteresting(self.exclude_first_parent_only, c);
        }

        for p in list_iter(c.parents()) {
            test_flag_and_insert(&mut info.explore_queue, p, TOPO_WALK_EXPLORED);
        }
    }

    fn explore_to_depth(&mut self, info: &mut TopoWalkInfo, gen_cutoff: Timestamp) {
        while info.explore_queue.peek().is_some_and(|c| commit_graph_generation(*c) >= gen_cutoff) {
            self.explore_walk_step(info);
        }
    }

    fn indegree_walk_step(&mut self, info: &mut TopoWalkInfo) {
        let Some(c) = info.indegree_queue.get() else { return };
        if c.parse_gently(self.repo, true) < 0 {
            return;
        }
        count(&COUNT_INDEGREE_WALKED);

        self.explore_to_depth(info, commit_graph_generation(c));

        for parent in list_iter(c.parents()) {
            if parent.parse_gently(self.repo, true) < 0 {
                return;
            }
            let pi = info.indegree.at(parent);
            *pi = if *pi != 0 { *pi + 1 } else { 2 };

            test_flag_and_insert(&mut info.indegree_queue, parent, TOPO_WALK_INDEGREE);

            if self.first_parent_only {
                return;
            }
        }
    }

    fn compute_indegrees_to_depth(&mut self, info: &mut TopoWalkInfo, gen_cutoff: Timestamp) {
        while info.indegree_queue.peek().is_some_and(|c| commit_graph_generation(*c) >= gen_cutoff) {
            self.indegree_walk_step(info);
        }
    }

    fn init_topo_walk(&mut self) {
        let author_date = Rc::new(RefCell::new(AuthorDateSlab::default()));
        let topo_queue = match self.sort_order {
            RevSortOrder::InGraphOrder => PrioQueue::new_lifo(),
            RevSortOrder::ByCommitDate => new_commit_queue(),
            RevSortOrder::ByAuthorDate => {
                let dates = author_date.clone();
                PrioQueue::new(move |a: &CommitRef, b: &CommitRef| {
                    compare_commits_by_author_date(&dates.borrow(), *a, *b)
                })
            }
        };
        let by_generation = |a: &CommitRef, b: &CommitRef| compare_commits_by_gen_then_commit_date(*a, *b);
        let mut info = TopoWalkInfo {
            min_generation: GENERATION_NUMBER_INFINITY,
            explore_queue: PrioQueue::new(by_generation),
            indegree_queue: PrioQueue::new(by_generation),
            topo_queue,
            indegree: CommitSlab::default(),
            author_date,
        };

        for c in list_iter(self.commits.get()) {
            if c.parse_gently(self.repo, true) != 0 {
                continue;
            }

            test_flag_and_insert(&mut info.explore_queue, c, TOPO_WALK_EXPLORED);
            test_flag_and_insert(&mut info.indegree_queue, c, TOPO_WALK_INDEGREE);

            info.min_generation = info.min_generation.min(commit_graph_generation(c));
            *info.indegree.at(c) = 1;

            if self.sort_order == RevSortOrder::ByAuthorDate {
                record_author_date(self.repo, &mut info.author_date.borrow_mut(), c);
            }
        }
        let min_generation = info.min_generation;
        self.compute_indegrees_to_depth(&mut info, min_generation);

        for c in list_iter(self.commits.get()) {
            if *info.indegree.at(c) == 1 {
                info.topo_queue.put(c);
            }
        }

        // This is unfortunate; the initial tips need to be shown
        // in the order given from the revision traversal machinery.
        if self.sort_order == RevSortOrder::InGraphOrder {
            info.topo_queue.reverse();
        }

        if trace2::is_enabled() && !TOPO_WALK_ATEXIT_REGISTERED.replace(true) {
            stdio::atexit(trace2_topo_walk_statistics_atexit);
        }
        self.topo_walk_info = Some(Box::new(info));
    }

    fn next_topo_commit(&mut self) -> Option<CommitRef> {
        let info = self.topo_walk_info.as_mut()?;
        // pop next off of topo_queue
        let c = info.topo_queue.get()?;
        *info.indegree.at(c) = 0;
        Some(c)
    }

    fn expand_topo_walk(&mut self, commit: CommitRef) {
        let Some(mut info) = self.topo_walk_info.take() else { return };
        self.expand_topo_walk_with(&mut info, commit);
        self.topo_walk_info = Some(info);
    }

    fn expand_topo_walk_with(&mut self, info: &mut TopoWalkInfo, commit: CommitRef) {
        if !self.process_parents(commit, None) && !self.ignore_missing_links {
            die!("Failed to traverse parents of commit {}", commit.object.oid);
        }

        count(&COUNT_TOPO_WALKED);

        for parent in list_iter(commit.parents()) {
            if parent.object.has(UNINTERESTING) || parent.parse_gently(self.repo, true) < 0 {
                continue;
            }

            let generation = commit_graph_generation(parent);
            if generation < info.min_generation {
                info.min_generation = generation;
                self.compute_indegrees_to_depth(info, generation);
            }

            let pi = info.indegree.at(parent);
            *pi -= 1;
            if *pi == 1 {
                info.topo_queue.put(parent);
            }

            if self.first_parent_only {
                return;
            }
        }
    }

    /// `rev_info_commit_list_to_queue()`
    pub fn commit_list_to_queue(&mut self) {
        while let Some(commit) = pop_commit(&self.commits) {
            self.commit_queue.put(commit);
        }
    }

    /// `prepare_revision_walk()`: whether it succeeded.
    pub fn prepare_walk(&mut self) -> bool {
        let old_pending = std::mem::take(&mut self.pending);
        // The commits that are already there are not kept in C, either.
        let mut next = ListAppender::default();
        for entry in &old_pending {
            if let Some(commit) = self.handle_commit(entry)
                && !commit.object.has(SEEN)
            {
                commit.object.set_flags(SEEN);
                next.push(commit);
            }
        }
        if let commits @ Some(_) = next.list() {
            self.commits.set(commits);
        }

        // Signal whether we need per-parent treesame decoration
        if self.simplify_merges || (self.limited && self.limiting_can_increase_treesame()) {
            self.treesame.get_or_insert_default();
        }

        if self.exclude_promisor_objects {
            let options = ForEachObjectOptions { flags: ODB_FOR_EACH_OBJECT_PROMISOR_ONLY, ..Default::default() };
            let repo = self.repo;
            repo.objects().for_each_object(None, &options, &mut |oid, _| {
                repo.lookup_unknown_object(oid).set_flags(UNINTERESTING | SEEN);
                0
            });
        }

        if self.reflog_info.is_none() {
            self.prepare_to_use_bloom_filter();
        }
        if !self.unsorted_input {
            list_sort_by_date(&self.commits);
        }
        if self.no_walk {
            return true;
        }
        if self.limited {
            if !self.limit_list() {
                return false;
            }
            if self.topo_order {
                sort_in_topological_order(self.repo, &self.commits, self.sort_order);
            }
        } else if self.topo_order {
            self.init_topo_walk();
        }
        if self.line_level_traverse && self.want_ancestry() {
            // At the moment we can only do line-level log with parent
            // rewriting by performing this expensive pre-filtering step.
            // If parent rewriting is not requested, then we rather
            // perform the line-level log filtering during the regular
            // history traversal.
            line_log_filter(self);
        }
        if self.simplify_merges {
            self.simplify_merges();
        }
        self.set_children();
        true
    }

    fn rewrite_one_1(&mut self, pp: &Cell<CommitRef>, queue: &mut PrioQueue<'static, CommitRef>) -> RewriteResult {
        loop {
            let p = pp.get();
            if !self.limited && !self.process_parents(p, Some(queue)) {
                return RewriteResult::Error;
            }
            if p.object.has(UNINTERESTING) || !p.object.has(TREESAME) {
                return RewriteResult::Ok;
            }
            if p.parents().is_none() {
                return RewriteResult::NoParents;
            }
            match self.one_relevant_parent(p.parents()) {
                Some(p) => pp.set(p),
                None => return RewriteResult::Ok,
            }
        }
    }

    /// `rewrite_parents()`: whether it succeeded.
    pub fn rewrite_parents_with(&mut self, commit: CommitRef, rewrite_parent: RewriteParentFn) -> bool {
        let mut pp = commit.parents_cell();
        while let Some(parent) = pp.get() {
            match rewrite_parent(self, &parent.item) {
                RewriteResult::Ok => pp = &parent.next,
                RewriteResult::NoParents => {
                    pp.set(parent.next.take());
                    list_free(Some(parent));
                }
                RewriteResult::Error => return false,
            }
        }
        self.remove_duplicate_parents(commit);
        true
    }

    fn commit_match(&mut self, commit: CommitRef) -> bool {
        if self.grep_filter.pattern_list.is_empty() && self.grep_filter.header_list.is_empty() {
            return true;
        }

        // Prepend "fake" headers as needed
        let mut buf = Vec::new();
        if self.grep_filter.use_reflog_filter {
            buf.extend_from_slice(b"reflog ");
            if let Some(info) = &self.reflog_info {
                info.message(&mut buf);
            }
            buf.push(b'\n');
        }

        // We grep in the user's output encoding, under the assumption that it
        // is the encoding they are most likely to write their grep pattern
        // for. In addition, it means we will match the "notes" encoding below,
        // so we will not end up with a buffer that has two different encodings
        // in it.
        let encoding = get_log_output_encoding();
        let (message, _) = repo_logmsg_reencode(the_repository(), commit, Some(&encoding));

        // Copy the commit to temporary if we are using "fake" headers
        if !buf.is_empty() {
            buf.extend_from_slice(&message);
        }

        if !self.grep_filter.header_list.is_empty()
            && let Some(mailmap) = &self.mailmap
        {
            if buf.is_empty() {
                buf.extend_from_slice(&message);
            }
            apply_mailmap_to_header(&mut buf, &[b"author ", b"committer "], mailmap);
        }

        // Append "fake" message parts as needed
        if self.show_notes {
            if buf.is_empty() {
                buf.extend_from_slice(&message);
            }
            format_display_notes(&commit.object.oid, &mut buf, &encoding, true);
        }

        // Find either in the original commit message, or in the temporary.
        crate::grep::grep_buffer(&mut self.grep_filter, if buf.is_empty() { &message } else { &buf })
    }

    /// `want_ancestry()`
    pub(crate) fn want_ancestry(&self) -> bool {
        self.rewrite_parents || self.children.is_some()
    }

    /// Return a timestamp to be used for --since/--until comparisons for this
    /// commit, based on the revision options.
    fn comparison_date(&self, commit: CommitRef) -> Timestamp {
        self.reflog_info.as_ref().map_or_else(|| commit.date(), |info| info.timestamp())
    }

    /// Whether the commit is ignored by the cheap checks that read only its
    /// traversal flags and pack membership (e.g. already shown, or marked
    /// uninteresting), before any check that examines the commit's date,
    /// parents, message, or diff.
    fn commit_early_ignore(&self, commit: CommitRef) -> bool {
        commit.object.has(SHOWN)
            || self.maximal_only && commit.object.has(CHILD_VISITED)
            || self.unpacked && has_object_pack(self.repo, &commit.object.oid)
            || self.no_kept_objects && has_object_kept_pack(self.repo, &commit.object.oid, self.keep_pack_cache_flags)
            || commit.object.has(UNINTERESTING)
    }

    /// Decide whether this commit is shown or ignored.  Keep it a pure
    /// predicate: callers such as the commit graph depend on it having no
    /// side effects, so per-commit mutations (such as -L range tracking)
    /// belong in the caller, simplify_commit(), not here.
    pub fn get_commit_action(&mut self, commit: CommitRef) -> CommitAction {
        if self.commit_early_ignore(commit)
            || self.min_age != NO_AGE && self.comparison_date(commit) > self.min_age
            || self.max_age_as_filter != NO_AGE && self.comparison_date(commit) < self.max_age_as_filter
        {
            return CommitAction::Ignore;
        }
        if self.min_parents != 0 || self.max_parents >= 0 {
            let n = list_count(commit.parents()) as i32;
            if n < self.min_parents || self.max_parents >= 0 && n > self.max_parents {
                return CommitAction::Ignore;
            }
        }
        if !self.commit_match(commit) {
            return CommitAction::Ignore;
        }
        // Commit without changes?
        if self.prune && self.dense && commit.object.has(TREESAME) {
            // drop merges unless we want parenthood
            if !self.want_ancestry() {
                return CommitAction::Ignore;
            }

            if self.show_pulls && commit.object.has(PULL_MERGE) {
                return CommitAction::Show;
            }

            // If we want ancestry, then need to keep any merges
            // between relevant commits to tie together topology.
            // For consistency with TREESAME and simplification
            // use "relevant" here rather than just INTERESTING,
            // to treat bottom commit(s) as part of the topology.
            if list_iter(commit.parents()).filter(|p| relevant_commit(*p)).nth(1).is_none() {
                return CommitAction::Ignore;
            }
        }
        CommitAction::Show
    }

    /// You may only call save_parents() once per commit (this is checked
    /// for non-root commits).
    fn save_parents(&mut self, commit: CommitRef) {
        // When walking with reflogs, we may visit the same commit
        // several times: once for each appearance in the reflog.
        //
        // In this case, save_parents() will be called multiple times.
        // We want to keep only the first set of parents.
        let slab = self.saved_parents_slab.get_or_insert_default();
        slab.at(commit).get_or_insert_with(|| list_copy(commit.parents()));
    }

    /// `get_saved_parents()`
    pub fn get_saved_parents(&self, commit: CommitRef) -> CommitList {
        match &self.saved_parents_slab {
            Some(slab) => slab.peek(commit).copied().flatten().flatten(),
            None => commit.parents(),
        }
    }

    /// `simplify_commit()`
    pub fn simplify_commit(&mut self, commit: CommitRef) -> CommitAction {
        // For a line-level log without parent rewriting, fold each commit's
        // ranges as the walk reaches it (parent rewriting does this eagerly in
        // prepare_revision_walk()).  Fold before get_commit_action() so the
        // ranges carry across a commit that a later, cheaper check ignores;
        // the commit_early_ignore() guard skips a commit get_commit_action()
        // would ignore outright.
        if self.line_level_traverse
            && !self.want_ancestry()
            && !self.commit_early_ignore(commit)
            && !line_log_process_ranges_arbitrary_commit(self, commit)
        {
            return CommitAction::Ignore;
        }

        let action = self.get_commit_action(commit);

        if action == CommitAction::Show && self.prune && self.dense && self.want_ancestry() {
            // --full-diff on simplified parents is no good: it
            // will show spurious changes from the commits that
            // were elided.  So we save the parents on the side
            // when --full-diff is in effect.
            if self.full_diff {
                self.save_parents(commit);
            }
            if !self.rewrite_parents_with(commit, rewrite_one) {
                return CommitAction::Error;
            }
        }
        action
    }

    fn track_linear(&mut self, commit: CommitRef) {
        self.linear =
            std::mem::take(&mut self.track_first_time) || list_iter(self.previous_parents).any(|p| p == commit);
        if self.reverse && self.linear {
            commit.object.set_flags(TRACK_LINEAR);
        }
        list_free(self.previous_parents);
        self.previous_parents = list_copy(commit.parents());
    }

    fn get_walk_mode(&self) -> RevWalkMode {
        if self.reflog_info.is_some() {
            RevWalkMode::Reflog
        } else if self.topo_walk_info.is_some() {
            RevWalkMode::Topo
        } else if self.limited {
            RevWalkMode::Limited
        } else if self.no_walk {
            RevWalkMode::NoWalk
        } else {
            RevWalkMode::Streaming
        }
    }

    fn get_revision_1(&mut self) -> Option<CommitRef> {
        let mode = self.get_walk_mode();
        if mode == RevWalkMode::Streaming {
            self.commit_list_to_queue();
        }

        stream::get(self, mode)
    }
}

#[path = "stream.rs"]
mod stream;

impl stream::Stream for RevInfo {
    type Id = CommitRef;
    type Mode = RevWalkMode;

    fn pop(&mut self, mode: RevWalkMode) -> Option<CommitRef> {
        let commit = match mode {
            RevWalkMode::Reflog => self.reflog_info.as_mut()?.next_entry(),
            RevWalkMode::Topo => self.next_topo_commit(),
            RevWalkMode::Limited | RevWalkMode::NoWalk => pop_commit(&self.commits),
            RevWalkMode::Streaming => self.commit_queue.get(),
        }?;

        if mode == RevWalkMode::Reflog {
            commit.object.clear_flags(ADDED | SEEN | SHOWN);
        }

        Some(commit)
    }

    fn too_old(&self, mode: RevWalkMode, commit: CommitRef) -> bool {
        // Do the date-based limiting that we'd otherwise have done in limit_list().
        mode != RevWalkMode::Limited && self.max_age != NO_AGE && self.comparison_date(commit) < self.max_age
    }

    fn expand(&mut self, mode: RevWalkMode, commit: CommitRef) {
        match mode {
            RevWalkMode::Reflog | RevWalkMode::NoWalk => self.try_to_simplify_commit(commit),
            RevWalkMode::Topo => self.expand_topo_walk(commit),
            RevWalkMode::Streaming => {
                let mut queue = std::mem::replace(&mut self.commit_queue, PrioQueue::new_lifo());
                let ok = self.process_parents(commit, Some(&mut queue));
                self.commit_queue = queue;
                if !ok && !self.ignore_missing_links {
                    die!("Failed to traverse parents of commit {}", commit.object.oid);
                }
            }
            RevWalkMode::Limited => {}
        }
    }

    fn show(&mut self, commit: CommitRef) -> bool {
        match self.simplify_commit(commit) {
            CommitAction::Ignore => false,
            CommitAction::Error => die!("Failed to simplify parents of commit {}", commit.object.oid),
            CommitAction::Show => {
                if self.track_linear {
                    self.track_linear(commit);
                }
                true
            }
        }
    }
}

impl RevInfo {
    fn create_boundary_commit_list(&mut self) {
        // If revs->commits is non-NULL at this point, an error occurred in
        // get_revision_1().  Ignore the error and continue printing the
        // boundary commits anyway.  (This is what the code has always
        // done.)
        list_free(self.commits.take());

        // Put all of the actual boundary commits from revs->boundary_commits
        // into revs->commits
        for entry in &self.boundary_commits {
            let Some(c) = entry.item.as_commit() else { continue };
            if !c.object.has(CHILD_SHOWN) || c.object.flags() & (SHOWN | BOUNDARY) != 0 {
                continue;
            }
            c.object.set_flags(BOUNDARY);
            list_insert(c, &self.commits);
        }

        // If revs->topo_order is set, sort the boundary commits
        // in topological order
        sort_in_topological_order(self.repo, &self.commits, self.sort_order);
    }

    fn get_revision_internal(&mut self) -> Option<CommitRef> {
        if self.boundary == 2 {
            // All of the normal commits have already been returned,
            // and we are now returning boundary commits.
            // create_boundary_commit_list() has populated
            // revs->commits with the remaining commits to return.
            let c = pop_commit(&self.commits)?;
            c.object.set_flags(SHOWN);
            return Some(c);
        }

        // If our max_count counter has reached zero, then we are done. We
        // don't simply return NULL because we still might need to show
        // boundary commits. But we want to avoid calling get_revision_1, which
        // might do a considerable amount of work finding the next commit only
        // for us to throw it away.
        //
        // If it is non-zero, then either we don't have a max_count at all
        // (-1), or it is still counting, in which case we decrement.
        let mut c = None;
        if self.max_count != 0 {
            c = self.get_revision_1();
            while c.is_some() && self.skip_count > 0 {
                self.skip_count -= 1;
                c = self.get_revision_1();
                if let Some(c) = c {
                    crate::commit::set_commit_buffer(c, None);
                }
            }

            if self.max_count > 0 {
                self.max_count -= 1;
            }
        }

        if let Some(c) = c {
            c.object.set_flags(SHOWN);
        }

        if self.boundary == 0 {
            return c;
        }

        let Some(c) = c else {
            // get_revision_1() runs out the commits, and
            // we are done computing the boundaries.
            // switch to boundary commits output mode.
            self.boundary = 2;

            // Update revs->commits to contain the list of
            // boundary commits.
            self.create_boundary_commit_list();

            return self.get_revision_internal();
        };

        // boundary commits are the commits that are parents of the
        // ones we got from get_revision_1() but they themselves are
        // not returned from get_revision_1().  Before returning
        // 'c', we need to mark its parents that they could be boundaries.
        for p in list_iter(c.parents()) {
            if p.object.flags() & (CHILD_SHOWN | SHOWN) != 0 {
                continue;
            }
            p.object.set_flags(CHILD_SHOWN);
            // If array is on the verge of a realloc, garbage-collect any entries
            // that have already been shown to try to free up some space.
            if self.boundary_commits.len() == self.boundary_commits.capacity() {
                self.boundary_commits.retain(|entry| !entry.item.has(SHOWN));
            }
            add_object_array(p.obj(), None, &mut self.boundary_commits);
        }

        Some(c)
    }

    fn retrieve_oldest_commits(&mut self) -> CommitList {
        let max_count = self.max_count as usize;
        let mut queue = std::collections::VecDeque::new();
        // In C, there are two lists: commits enter the first one, and all of them
        // move to the second one when it is empty, from which the oldest leaves.
        // Only those that are not boundary commits count, and only while they are
        // in the first list.
        let (mut queuei, mut queueo) = (0usize, 0usize);
        let mut queuei_count = 0;

        self.max_count = -1;
        while let Some(c) = self.get_revision_internal() {
            // We need to reset SHOWN status otherwise --graph breaks.
            // It is fine to do, get_revision_internal() doesn't consider
            // children commits as they have been already processed and the
            // traversal happens only child to parent.
            //
            // We do this because the --graph machinery relies on the status
            // of the parents to decide how the printing will happen.
            //
            // We can't simply replace this instruction with a
            // graph_update() as it doesn't do the actualy printing, we'd
            // have to remove any commit that goes over the
            // --max-count-oldest limit from revs->graph.
            c.object.clear_flags(SHOWN | CHILD_SHOWN);
            queue.push_back(c);
            queuei += 1;
            if !c.object.has(BOUNDARY) {
                queuei_count += 1;
            }
            while queuei_count + queueo > max_count {
                if queueo == 0 {
                    queueo = std::mem::take(&mut queuei);
                    queuei_count = 0;
                }
                let Some(c) = queue.pop_front() else { break };
                queueo -= 1;
                // We need to do this otherwise we'll discard the
                // commits that go over the --max-count-oldest limit but
                // not their respective boundaries. This matters only if
                // we're discarding the commit right before the boundary.
                for p in list_iter(c.parents()) {
                    p.object.clear_flags(CHILD_SHOWN);
                }
            }
        }
        crate::commit::list_from(queue)
    }

    /// Returns the next commit that will be shown, regardless of whether it comes
    /// directly from the revision walk or from the list saved by the staged output
    /// of --max-count-oldest.
    fn next_commit_to_show(&mut self) -> Option<CommitRef> {
        if !self.max_count_stage {
            return self.get_revision_internal();
        }
        let c = pop_commit(&self.commits)?;
        c.object.set_flags(SHOWN);
        if !c.object.has(BOUNDARY) {
            for p in list_iter(c.parents()) {
                p.object.set_flags(CHILD_SHOWN);
            }
        }
        Some(c)
    }

    /// `get_revision()`
    pub fn get_revision(&mut self) -> Option<CommitRef> {
        if self.max_count_oldest && !self.max_count_stage {
            let queue = self.retrieve_oldest_commits();
            list_free(self.commits.replace(queue));
            self.max_count_stage = true;
        }

        if self.reverse {
            let reversed = Cell::new(None);
            while let Some(c) =
                if self.max_count_oldest { pop_commit(&self.commits) } else { self.get_revision_internal() }
            {
                list_insert(c, &reversed);
            }
            list_free(self.commits.replace(reversed.get()));
            self.reverse = false;
            self.reverse_output_stage = true;
        }

        if self.reverse_output_stage {
            let c = pop_commit(&self.commits);
            if self.track_linear {
                self.linear = c.is_some_and(|c| c.object.has(TRACK_LINEAR));
            }
            return c;
        }

        let c = match self.graph.clone() {
            Some(graph) => {
                let next = graph.borrow_mut().pop_lookahead();
                let c = next.or_else(|| self.next_commit_to_show());
                if let Some(c) = c {
                    while graph.borrow().lookahead_room() {
                        let Some(next) = self.next_commit_to_show() else { break };
                        graph.borrow_mut().push_lookahead(next);
                    }
                    graph.borrow_mut().update(self, c);
                }
                c
            }
            None => self.next_commit_to_show(),
        };

        if c.is_none() {
            self.saved_parents_slab = None;
            list_free(self.previous_parents.take());
        }
        c
    }
}

/// `get_revision_mark()`
pub fn get_revision_mark(revs: Option<&RevInfo>, commit: CommitRef) -> &'static str {
    let has = |flag| commit.object.has(flag);
    if has(BOUNDARY) {
        "-"
    } else if has(UNINTERESTING) {
        "^"
    } else if has(PATCHSAME) {
        "="
    } else if revs.is_none_or(|revs| revs.left_right) {
        if has(SYMMETRIC_LEFT) { "<" } else { ">" }
    } else if revs.is_some_and(|revs| revs.graph.is_some()) {
        "*"
    } else if revs.is_some_and(|revs| revs.cherry_mark) {
        "+"
    } else {
        ""
    }
}

/// `put_revision_mark()`
pub fn put_revision_mark(revs: Option<&RevInfo>, commit: CommitRef) {
    let mark = get_revision_mark(revs, commit);
    if !mark.is_empty() {
        printf!("{} ", mark);
    }
}
