//! A text-based representation of the commit history, drawn line by line.
//! Ported from graph.c.
//!
//! - [`RevInfo::get_revision`] calls [`Graph::update`] for each commit.
//! - For each commit, [`Graph::next_line`] is called until
//!   [`Graph::is_commit_finished`]. The lines have no newlines.
//!
//! The graph must be updated with commits in topological order, and with a
//! contiguous group of commits: a pruned set only works if the parent lists have
//! been rewritten to include only ancestors from that set.
//!
//! Between updates, a graph does not depend on the state of the walk: what C
//! reads from its `struct rev_info` when printing is copied by the update.

use crate::alloc::CommitRef;
use crate::color::{COLUMN_COLORS_ANSI, GIT_COLOR_RESET, color_parse};
use crate::commit::list_iter;
use crate::diff::{graph_setup_line_prefix, want_color};
use crate::revision::{BOUNDARY, CHILD_SHOWN, CommitAction, RevInfo, get_revision_mark};
use crate::usage::b;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

#[derive(Clone, Copy)]
struct Column {
    /// The parent commit of this column.
    commit: CommitRef,
    /// The color to (optionally) print this column in.  This is an
    /// index into the column colors.
    color: usize,
    /// Marks if a commit is a non-first parent of a merge. These columns are
    /// already visually connected to the merge commit and do not need
    /// indentation.
    ///
    /// The first parent is the one that inherits the column and it can need
    /// indentation if turns out to be a visual root and there's still
    /// commits to render.
    is_merge_parent: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GraphState {
    Padding,
    Skip,
    PreCommit,
    PreRoot,
    Commit,
    PostMerge,
    Collapsing,
}

thread_local! {
    static COLUMN_COLORS: RefCell<Option<Rc<Vec<Vec<u8>>>>> = const { RefCell::new(None) };
}

fn parse_graph_colors_config(string: &[u8]) -> Vec<Vec<u8>> {
    let mut colors = Vec::new();
    // A trailing comma does not start another color.
    for color in string.strip_suffix(b",").unwrap_or(string).split(|&c| c == b',') {
        if string.is_empty() {
            break;
        }
        match color_parse(color) {
            Some(parsed) => colors.push(parsed),
            None => warning!("ignored invalid color '{}' in log.graphColors", b(color)),
        }
    }
    colors.push(GIT_COLOR_RESET.to_vec());
    colors
}

struct GraphLine<'a> {
    buf: &'a mut Vec<u8>,
    width: usize,
}

impl GraphLine<'_> {
    fn addch(&mut self, c: u8) {
        self.buf.push(c);
        self.width += 1;
    }

    fn addchars(&mut self, c: u8, n: usize) {
        self.buf.resize(self.buf.len() + n, c);
        self.width += n;
    }

    fn addstr(&mut self, s: &str) {
        self.buf.extend_from_slice(s.as_bytes());
        self.width += s.len();
    }

    fn write_column(&mut self, graph: &Graph, c: &Column, col_char: u8) {
        if c.color < graph.colors_max() {
            self.buf.extend_from_slice(&graph.colors[c.color]);
        }
        self.addch(col_char);
        if c.color < graph.colors_max() {
            self.buf.extend_from_slice(&graph.colors[graph.colors_max()]);
        }
    }
}

/// `struct git_graph`
pub struct Graph {
    /// The commit currently being processed
    commit: Option<CommitRef>,
    /// The interesting parents that this commit has.
    ///
    /// Note that this is not the same as the actual parents.
    /// This excludes parents that won't be printed in the graph
    /// output, as determined by is_interesting().
    parents: Vec<CommitRef>,
    /// The width of the graph output for this commit.
    /// All rows for this commit are padded to this width, so that
    /// messages printed after the graph output are aligned.
    width: usize,
    /// The next expansion row to print
    /// when state is PreCommit
    expansion_row: i32,
    /// The current output state.
    /// This tells us what kind of line next_line() should output.
    state: GraphState,
    /// The output state for the previous line of output.
    /// This is primarily used to determine how the first merge line
    /// should appear, based on the last line of the previous commit.
    prev_state: GraphState,
    /// The index of the column that refers to this commit.
    ///
    /// If none of the incoming columns refer to this commit,
    /// this will be equal to the number of columns.
    commit_index: usize,
    /// The commit_index for the previously displayed commit.
    ///
    /// This is used to determine how the first line of a merge
    /// graph output should appear, based on the last line of the
    /// previous commit.
    prev_commit_index: usize,
    /// Which layout variant to use to display merge commits. If the
    /// commit's first parent is known to be in a column to the left of the
    /// merge, then this value is 0 and we use the layout on the left.
    /// Otherwise, the value is 1 and the layout on the right is used. This
    /// field tells us how many columns the first parent occupies.
    ///
    /// ```text
    ///      0)          1)
    ///
    ///      | | | *-.       | | *---.
    ///      | |_|/|\ \      | | |\ \ \
    ///      |/| | | | |     | | | | | *
    /// ```
    ///
    /// It is -1 until the first parent is known.
    merge_layout: i32,
    /// The number of columns added to the graph by the current commit. For
    /// 2-way and octopus merges, this is usually one less than the
    /// number of parents:
    ///
    /// ```text
    ///      | | |           | |    \
    ///      | * |           | *---. \
    ///      | |\ \          | |\ \ \ \
    ///      | | | |         | | | | | |
    ///
    ///      num_parents: 2      num_parents: 4
    ///      edges_added: 1      edges_added: 3
    /// ```
    ///
    /// For left-skewed merges, the first parent fuses with its neighbor and
    /// so one less column is added:
    ///
    /// ```text
    ///      | | |           | |  \
    ///      | * |           | *-. \
    ///      |/| |           |/|\ \ \
    ///      | | |           | | | | |
    ///
    ///      num_parents: 2      num_parents: 4
    ///      edges_added: 0      edges_added: 2
    /// ```
    ///
    /// This number determines how edges to the right of the merge are
    /// displayed in commit and post-merge lines; if no columns have been
    /// added then a vertical line should be used where a right-tracking
    /// line would otherwise be used.
    ///
    /// ```text
    ///      | * \           | * |
    ///      | |\ \          |/| |
    ///      | | * \         | * |
    /// ```
    edges_added: i32,
    /// The number of columns added by the previous commit, which is used to
    /// smooth edges appearing to the right of a commit in a commit line
    /// following a post-merge line.
    prev_edges_added: i32,
    /// The column state before we output the current commit. Columns are also
    /// called "branch lines" in some places.
    columns: Vec<Column>,
    /// The new column state after we output the current commit.
    /// Only valid when state is Collapsing.
    new_columns: Vec<Column>,
    /// The number of entries in the mapping array
    mapping_size: usize,
    /// An array that tracks the current state of each
    /// character in the output line during state Collapsing.
    /// Each entry is -1 if this character is empty, or a non-negative
    /// integer if the character contains a branch line.  The value of
    /// the integer indicates the target position for this branch line.
    /// (I.e., this array maps the current column positions to their
    /// desired positions.)
    mapping: Vec<i32>,
    /// A copy of the contents of the mapping array from the last commit,
    /// which we use to improve the display of columns that are tracking
    /// from right to left through a commit line.  We also use this to
    /// avoid allocating a fresh array when we compute the next mapping.
    old_mapping: Vec<i32>,
    colors: Rc<Vec<Vec<u8>>>,
    /// The current default column color being used.  This is
    /// stored as an index into `colors`.
    default_column_color: usize,
    /// Lookahead buffer: up to 2 pre-fetched commits that will be shown.
    /// Populated by get_revision() so peek_next_visible() can use
    /// actual walk results instead of peeking at the walk's internals.
    lookahead: VecDeque<CommitRef>,
    /// If a commit is a visual root, we need to indent it to prevent
    /// unrelated commits from being vertically adjacent to it.
    is_visual_root: bool,
    /// Indentation increases for each visual root adjacent to another visual
    /// root, making visual root commits indentation cascade.
    visual_root_depth: usize,
    /// When a visual root is adjacent to other visual roots, the first one
    /// can avoid indentation and the rest cascades, increasing the indentation
    /// for each one.
    visual_root_cascade: bool,
    /// Set when the current commit was already present in the columns
    /// before being processed.
    commit_in_columns: bool,

    // What an update copies from the revisions.
    max_lanes: usize,
    no_indent: bool,
    use_color: bool,
    commit_char: &'static str,
}

const LOOKAHEAD: usize = 2;

#[derive(Default)]
struct LookaheadFlags {
    /// Set when there will be a commit after the current one that will be
    /// rendered.
    is_next_visible: bool,
    /// Set when the next visible commit is candidate to be a visual root.
    is_next_visual_root: bool,
    /// Set when the next visible commit will be rendered under the current
    /// commit.
    next_has_column: bool,
}

impl Graph {
    /// `graph_init()`: also makes all the diff output align with the graph
    /// lines.
    pub fn init(opt: &mut RevInfo) -> Rc<RefCell<Graph>> {
        let colors = COLUMN_COLORS.with_borrow_mut(|colors| {
            colors
                .get_or_insert_with(|| {
                    Rc::new(match opt.repo.config_get_string("log.graphcolors") {
                        // not configured -- use default
                        None => COLUMN_COLORS_ANSI.into_iter().chain([GIT_COLOR_RESET]).map(<[u8]>::to_vec).collect(),
                        Some(string) => parse_graph_colors_config(&string),
                    })
                })
                .clone()
        });
        if let Some(val) = opt.repo.config_get_bool("log.graphIndent") {
            opt.no_graph_indent = !val;
        }

        // Allocate a reasonably large default number of columns
        // We'll automatically grow columns later if we need more room.
        let column_capacity = 30;
        let graph = Rc::new(RefCell::new(Graph {
            commit: None,
            parents: Vec::new(),
            width: 0,
            expansion_row: 0,
            state: GraphState::Padding,
            prev_state: GraphState::Padding,
            commit_index: 0,
            prev_commit_index: 0,
            merge_layout: 0,
            edges_added: 0,
            prev_edges_added: 0,
            columns: Vec::with_capacity(column_capacity),
            new_columns: Vec::with_capacity(column_capacity),
            mapping_size: 0,
            mapping: vec![-1; 2 * column_capacity],
            old_mapping: vec![-1; 2 * column_capacity],
            // Start the column color at the maximum value, since we'll
            // always increment it for the first commit we output.
            // This way we start at 0 for the first commit.
            default_column_color: colors.len().saturating_sub(2),
            colors,
            lookahead: VecDeque::with_capacity(LOOKAHEAD),
            is_visual_root: false,
            visual_root_depth: 0,
            visual_root_cascade: false,
            commit_in_columns: false,
            max_lanes: 0,
            no_indent: false,
            use_color: false,
            commit_char: "",
        }));

        // The diff output prefix callback, with this we can make
        // all the diff output to align with the graph lines.
        let prefix_graph = graph.clone();
        opt.diffopt.output_prefix = Some(Rc::new(move |opt| {
            let mut prefix = opt.line_prefix.clone().unwrap_or_default();
            prefix_graph.borrow_mut().padding_line(&mut prefix);
            prefix
        }));
        graph
    }

    /// `graph_clear()`: stops showing the graph of the revisions.
    pub fn clear(opt: &mut RevInfo) {
        if opt.graph.take().is_some() {
            opt.diffopt.output_prefix = None;
            if opt.diffopt.line_prefix.is_some() {
                graph_setup_line_prefix(&mut opt.diffopt);
            }
        }
    }

    /// The index of the color that resets.
    fn colors_max(&self) -> usize {
        self.colors.len() - 1
    }

    fn needs_truncation(&self, lane: usize) -> bool {
        // Ignore values <= 0, meaning no limit.
        self.max_lanes > 0 && lane >= self.max_lanes
    }

    fn update_state(&mut self, s: GraphState) {
        self.prev_state = self.state;
        self.state = s;
    }

    /// Returns whether the commit will be printed in the graph output.
    fn is_interesting(&self, revs: &mut RevInfo, commit: CommitRef) -> bool {
        // Commits in the lookahead buffer have been pre-fetched by
        // get_revision() and will be shown in the future. They already have
        // the SHOWN flag set when they were pre-fetched but the graph still
        // needs to treat them as interesting parents.
        if self.lookahead.contains(&commit) {
            return true;
        }
        // If revs->boundary is set, commits whose children have
        // been shown are always interesting, even if they have the
        // UNINTERESTING or TREESAME flags set.
        if revs.boundary != 0 && commit.object.has(CHILD_SHOWN) {
            return true;
        }

        // Otherwise, use get_commit_action() to see if this commit is
        // interesting
        revs.get_commit_action(commit) == CommitAction::Show
    }

    /// `first_interesting_parent()` and `next_interesting_parent()`
    fn interesting_parents(&self, revs: &mut RevInfo, commit: CommitRef) -> Vec<CommitRef> {
        // If revs->first_parent_only is set, only the first
        // parent is interesting.  None of the others are.
        let limit = if revs.first_parent_only { 1 } else { usize::MAX };
        list_iter(commit.parents()).take(limit).filter(|parent| self.is_interesting(revs, *parent)).collect()
    }

    fn get_current_column_color(&self) -> usize {
        if self.use_color { self.default_column_color } else { self.colors_max() }
    }

    /// Update the graph's default column color.
    fn increment_column_color(&mut self) {
        self.default_column_color = (self.default_column_color + 1).checked_rem(self.colors_max()).unwrap_or(0);
    }

    fn find_commit_color(&self, commit: CommitRef) -> usize {
        let column = self.columns.iter().find(|column| column.commit == commit);
        column.map_or_else(|| self.get_current_column_color(), |column| column.color)
    }

    fn find_new_column_by_commit(&self, commit: CommitRef) -> Option<usize> {
        self.new_columns.iter().position(|column| column.commit == commit)
    }

    /// `idx` is the column of the current commit if `commit` is its parent.
    /// Returns the new column.
    fn insert_into_new_columns(&mut self, commit: CommitRef, idx: Option<usize>) -> usize {
        // Get the initial merge_layout before it's modified to know if this
        // is a merge.
        let initial_merge_layout = self.merge_layout;
        let num_parents = self.parents.len() as i32;

        // If the commit is not already in the new_columns array, then add it
        // and record it as being in the final column.
        let i = self.find_new_column_by_commit(commit).unwrap_or_else(|| {
            let color = self.find_commit_color(commit);
            self.new_columns.push(Column { commit, color, is_merge_parent: false });
            self.new_columns.len() - 1
        });

        let mapping_idx;
        if let Some(idx) = idx
            && num_parents > 1
            && self.merge_layout == -1
        {
            // If this is the first parent of a merge, choose a layout for
            // the merge line based on whether the parent appears in a
            // column to the left of the merge
            let dist = idx as i32 - i as i32;
            let shift = if dist > 1 { 2 * dist - 3 } else { 1 };

            self.merge_layout = i32::from(dist <= 0);
            self.edges_added = num_parents + self.merge_layout - 2;

            mapping_idx = (self.width as i32 + (self.merge_layout - 1) * shift) as usize;
            self.width += 2 * self.merge_layout as usize;
        } else if idx.is_none() && self.edges_added > 0 && i as i32 == self.mapping[self.width - 2] {
            // If some columns have been added by a merge, but this commit
            // was found in the last existing column, then adjust the
            // numbers so that the two edges immediately join, i.e.:
            //
            //		* |		* |
            //		|\ \	=>	|\|
            //		| |/		| *
            //		| *
            mapping_idx = self.width - 2;
            self.edges_added = -1;
        } else {
            mapping_idx = self.width;
            self.width += 2;
        }

        self.mapping[mapping_idx] = i as i32;

        // Mark non-first parents of a merge.
        if num_parents > 1 && initial_merge_layout >= 0 && idx.is_some() {
            self.new_columns[i].is_merge_parent = true;
        }
        i
    }

    fn update_columns(&mut self, commit: CommitRef) {
        // Swap the columns with the new columns:
        // columns contains the state for the previous commit,
        // and new_columns now contains the state for our commit.
        //
        // We'll re-use the old columns array as storage to compute the new
        // columns list for the commit after this one.
        std::mem::swap(&mut self.columns, &mut self.new_columns);
        self.new_columns.clear();

        // Now update new_columns and mapping with the information for the
        // commit after this one.
        //
        // First, make sure we have enough room.  At most, there will
        // be num_columns + num_parents columns for the next
        // commit.
        let num_columns = self.columns.len();
        let max_new_columns = num_columns + self.parents.len();
        let mut capacity = self.mapping.len();
        while capacity < 2 * max_new_columns {
            capacity *= 2;
        }
        self.mapping.resize(capacity, -1);
        self.old_mapping.resize(capacity, -1);

        // Clear out the mapping
        self.mapping_size = 2 * max_new_columns;
        self.mapping[..self.mapping_size].fill(-1);

        self.width = 0;
        self.prev_edges_added = self.edges_added;
        self.edges_added = 0;

        // Populate new_columns and mapping
        //
        // Some of the parents of this commit may already be in
        // columns.  If so, new_columns should only contain a
        // single entry for each such commit.  mapping should
        // contain information about where each current branch line is
        // supposed to end up after the collapsing is performed.
        let mut seen_this = false;
        self.commit_in_columns = true;
        for i in 0..=num_columns {
            let column = self.columns.get(i).copied();
            if column.is_none() {
                if seen_this {
                    break;
                }
                self.commit_in_columns = false;
            }

            if let Some(column) = column.filter(|column| column.commit != commit) {
                // This column is not the current commit, but we need to
                // propagate the flag until the commit is processed.
                let j = self.insert_into_new_columns(column.commit, None);
                if column.is_merge_parent {
                    self.new_columns[j].is_merge_parent = true;
                }
                continue;
            }

            seen_this = true;
            self.commit_index = i;
            self.merge_layout = -1;
            for p in 0..self.parents.len() {
                // If this is a merge, or the start of a new
                // childless column, increment the current
                // color.
                if self.parents.len() > 1 || !self.commit_in_columns {
                    self.increment_column_color();
                }
                self.insert_into_new_columns(self.parents[p], Some(i));
            }
            // We always need to increment the width by at
            // least 2, even if it has no interesting parents.
            // The current commit always takes up at least 2
            // spaces.
            if self.parents.is_empty() {
                self.width += 2;
            }
        }

        // If graph_max_lanes is set, cap the width
        if self.max_lanes > 0 {
            // width of "| " per lanes plus truncation mark "~ ".
            // Allow commits from merges to align to the merged lane.
            self.width = self.width.min(self.max_lanes * 2 + 2);
        }

        // Shrink mapping_size to be the minimum necessary
        while self.mapping_size > 1 && self.mapping[self.mapping_size - 1] < 0 {
            self.mapping_size -= 1;
        }
    }

    fn num_dashed_parents(&self) -> i32 {
        self.parents.len() as i32 + self.merge_layout - 3
    }

    fn num_expansion_rows(&self) -> i32 {
        // Normally, we need two expansion rows for each dashed parent line from
        // an octopus merge:
        //
        // 		| *
        // 		| |\
        // 		| | \
        // 		| |  \
        // 		| *-. \
        // 		| |\ \ \
        //
        // If the merge is skewed to the left, then its parents occupy one less
        // column, and we don't need as many expansion rows to route around it;
        // in some cases that means we don't need any expansion rows at all:
        //
        // 		| *
        // 		| |\
        // 		| * \
        // 		|/|\ \
        self.num_dashed_parents() * 2
    }

    fn needs_pre_commit_line(&self) -> bool {
        self.parents.len() >= 3
            && self.commit_index + 1 < self.columns.len()
            && self.expansion_row < self.num_expansion_rows()
    }

    /// `graph_pop_lookahead()`
    pub fn pop_lookahead(&mut self) -> Option<CommitRef> {
        self.lookahead.pop_front()
    }

    /// `graph_get_lookahead_room()`
    pub fn lookahead_room(&self) -> bool {
        self.lookahead.len() < LOOKAHEAD
    }

    /// `graph_push_lookahead()`
    pub fn push_lookahead(&mut self, c: CommitRef) {
        if !self.lookahead_room() {
            BUG!("pushing into lookahead buffer when it is already full");
        }
        self.lookahead.push_back(c);
    }

    /// A commit can be a visual root when:
    ///
    /// - It has no parents.
    ///
    /// - It has parents but they are all filtered out and
    ///   the parent list arrives empty.
    ///
    /// - Its parents are uninteresting.
    ///
    /// - It is not a boundary commit. Boundary commits also have no visible
    ///   parents, but they are not selected as visual roots because they cannot
    ///   cause the ambiguity of being vertically adjacent because:
    ///
    ///   1. A boundary only appears because an included commit is its child.
    ///      Children are always above, and the renderer draws an edge down to
    ///      the boundary from that child. Rather than starting a column like a
    ///      visual root would do, it inherits its child column.
    ///
    ///   2. Included commits cannot appear below a boundary. Boundaries are
    ///      ancestors of the exclusion point; if an included commit were an
    ///      ancestor of the boundary it would be excluded and not rendered.
    ///      Boundaries therefore always sink to the bottom.
    fn is_visual_root_candidate(&self, revs: &mut RevInfo, c: CommitRef) -> bool {
        !c.object.has(BOUNDARY) && !list_iter(c.parents()).any(|p| self.is_interesting(revs, p))
    }

    /// This must be only called for the current commit as graph contains
    /// the state for the current commit only.
    ///
    /// To check if a commit is a visual root, call is_visual_root_candidate()
    /// but we won't know if it is really a visual root until we get to the
    /// next commit state.
    ///
    /// The current commit is an actual visual root if it is a candidate and
    /// the commit is not a non-first parent of a merge.
    ///
    /// ```text
    ///   *
    ///   |\
    ///   | *    <- it is a visual root candidate but it shouldn't be indented
    ///   *         because it is already connected by an edge.
    ///   ^         if commit_in_columns && is_merge_parent means the commit
    ///   |         was put by a merge and is connected.
    ///   |
    ///   `-------- if !is_next_visible means we're on the last commit, avoid
    ///             indentation unless the one before is a visual root, then
    ///             we need to differentiate from the one above.
    /// ```
    ///
    /// If next_has_columns means that the next commit has
    /// already a column, so it will not be rendered below, the
    /// current commit has to act as the last commit and omit
    /// indentation.
    ///
    /// If there are columns to the right of the commit, they collapse
    /// into its column once it is rendered, so nothing can be rendered
    /// right below it and there is no need to indent it.
    ///
    /// ```text
    ///   * | <- visual root with a column to its right
    ///    /
    ///   | *
    /// ```
    ///
    /// Indenting it would also push these columns to the right, but
    /// the collapsing code does not know about that offset.
    fn compute_is_visual_root(&self, revs: &mut RevInfo, commit: CommitRef, flags: &LookaheadFlags) -> bool {
        self.is_visual_root_candidate(revs, commit)
            && !(self.commit_in_columns && self.columns[self.commit_index].is_merge_parent)
            && self.commit_index + 1 >= self.columns.len()
            && flags.is_next_visible
            && (!flags.next_has_column || self.visual_root_depth > 0)
    }

    /// Peeks the next commits via the lookahead buffer and sets the lookahead flags.
    fn peek_next_visible(&self, revs: &mut RevInfo) -> LookaheadFlags {
        let Some(&next) = self.lookahead.front() else { return LookaheadFlags::default() };
        LookaheadFlags {
            is_next_visible: true,
            next_has_column: self.find_new_column_by_commit(next).is_some(),
            is_next_visual_root: self.is_visual_root_candidate(revs, next) && self.lookahead.len() >= 2,
        }
    }

    fn needs_pre_root_line(&self) -> bool {
        self.commit_in_columns
            && self.is_visual_root
            && !self.columns.is_empty()
            && !self.visual_root_cascade
            && !self.no_indent
    }

    /// `graph_update()`: begins outputting lines for the new commit the next time
    /// [`Self::next_line`] is called.
    ///
    /// If this is called before [`Self::is_commit_finished`] returns true, the
    /// next line will be an ellipsis ("...") to indicate that a portion of the
    /// graph is missing.
    pub fn update(&mut self, revs: &mut RevInfo, commit: CommitRef) {
        self.max_lanes = usize::try_from(revs.graph_max_lanes).unwrap_or(0);
        self.no_indent = revs.no_graph_indent;
        self.use_color = want_color(revs.diffopt.use_color);
        // For boundary commits, print 'o'
        // (We should only see boundary commits when revs->boundary is set.)
        self.commit_char = if commit.object.has(BOUNDARY) { "o" } else { get_revision_mark(Some(revs), commit) };

        // Set the new commit
        self.commit = Some(commit);

        // Find the interesting parents this commit has
        self.parents = self.interesting_parents(revs, commit);

        // Store the old commit_index in prev_commit_index.
        // update_columns() will update commit_index for this
        // commit.
        self.prev_commit_index = self.commit_index;

        // Update columns, new_columns, and mapping.
        self.update_columns(commit);

        let flags = self.peek_next_visible(revs);
        self.is_visual_root = self.compute_is_visual_root(revs, commit, &flags);

        if self.is_visual_root {
            // If next is a visual root we can omit the indent for the first
            // visual root and start cascading.
            if self.visual_root_depth == 0 && flags.is_next_visual_root {
                self.visual_root_cascade = true;
            }

            // We wrap the cascading at a max of four columns at most, after
            // that we wrap it back to the initial column.
            //
            // This could cause ambiguity in case of the next commit not
            // being a visual root and be at the initial column after the
            // first wrap.
            //
            // In case of being a non-visual-root the next, stop the
            // cascading to get the commit indented.
            if !flags.is_next_visual_root && self.visual_root_depth != 0 && self.visual_root_depth.is_multiple_of(4) {
                self.visual_root_cascade = false;
            }

            self.visual_root_depth += 1;
        } else {
            self.visual_root_depth = 0;
            self.visual_root_cascade = false;
        }

        self.expansion_row = 0;

        // Update the state.
        // Note that we don't call update_state() here, since
        // we don't want to update prev_state.  No line for
        // the state was ever printed.
        //
        // If the previous commit didn't get to the Padding state,
        // it never finished its output.  Goto Skip, to print out
        // a line to indicate that portion of the graph is missing.
        //
        // If there are 3 or more parents, we may need to print extra rows
        // before the commit, to expand the branch lines around it and make
        // room for it.  We need to do this only if there is a branch row
        // (or more) to the right of this commit.
        //
        // If it is a visual root, we need to print an extra row to
        // connect the indentation.
        //
        // If there are less than 3 parents, we can immediately print the
        // commit line.
        self.state = if self.state != GraphState::Padding {
            GraphState::Skip
        } else if self.needs_pre_root_line() {
            GraphState::PreRoot
        } else if self.needs_pre_commit_line() {
            GraphState::PreCommit
        } else {
            GraphState::Commit
        };
    }

    /// The mapping is up to date if each entry is at its target,
    /// or is 1 greater than its target.
    /// (If it is 1 greater than the target, '/' will be printed, so it
    /// will look correct on the next row.)
    fn is_mapping_correct(&self) -> bool {
        self.mapping[..self.mapping_size].iter().enumerate().all(|(i, &target)| target < 0 || target == (i / 2) as i32)
    }

    fn finish_or_collapse(&mut self) {
        let state = if self.is_mapping_correct() { GraphState::Padding } else { GraphState::Collapsing };
        self.update_state(state);
    }

    /// Add additional spaces to the end of the line, so that all
    /// lines for a particular commit have the same width.
    ///
    /// This way, fields printed to the right of the graph will remain
    /// aligned for the entire commit.
    fn pad_horizontally(&self, line: &mut GraphLine<'_>) {
        line.addchars(b' ', self.width.saturating_sub(line.width));
    }

    /// Output a padding row, that leaves all branch lines unchanged
    fn output_padding_line(&self, line: &mut GraphLine<'_>) {
        for (i, column) in self.new_columns.iter().enumerate() {
            if self.needs_truncation(i) {
                line.addstr("~ ");
                break;
            }
            line.write_column(self, column, b'|');
            line.addch(b' ');
        }
    }

    /// `graph_width()`: current width of the graph in on-screen characters.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Output an ellipsis to indicate that a portion
    /// of the graph is missing.
    fn output_skip_line(&mut self, line: &mut GraphLine<'_>) {
        line.addstr("...");
        let state = if self.needs_pre_commit_line() { GraphState::PreCommit } else { GraphState::Commit };
        self.update_state(state);
    }

    /// This function formats a row that increases the space around a commit
    /// with multiple parents, to make room for it.  It should only be
    /// called when there are 3 or more parents.
    ///
    /// We need 2 extra rows for every parent over 2.
    fn output_pre_commit_line(&mut self, line: &mut GraphLine<'_>) {
        assert!(self.parents.len() >= 3);

        // expansion_row tracks the current expansion row we are on.
        // It should be in the range [0, num_expansion_rows - 1]
        assert!((0..self.num_expansion_rows()).contains(&self.expansion_row));

        // Output the row
        let mut seen_this = false;
        for (i, col) in self.columns.iter().enumerate() {
            if Some(col.commit) == self.commit {
                seen_this = true;
                line.write_column(self, col, b'|');
                line.addchars(b' ', self.expansion_row as usize);
            } else if seen_this && self.needs_truncation(i) {
                line.addstr("~ ");
                break;
            } else if seen_this && self.expansion_row == 0 {
                // This is the first line of the pre-commit output.
                // If the previous commit was a merge commit and
                // ended in the PostMerge state, all branch
                // lines after prev_commit_index were
                // printed as "\" on the previous line.  Continue
                // to print them as "\" on this line.  Otherwise,
                // print the branch lines as "|".
                let after_merge = self.prev_state == GraphState::PostMerge && self.prev_commit_index < i;
                line.write_column(self, col, if after_merge { b'\\' } else { b'|' });
            } else {
                line.write_column(self, col, if seen_this { b'\\' } else { b'|' });
            }
            line.addch(b' ');
        }

        // Increment expansion_row,
        // and move to state Commit if necessary
        self.expansion_row += 1;
        if !self.needs_pre_commit_line() {
            self.update_state(GraphState::Commit);
        }
    }

    /// Draw the horizontal dashes of an octopus merge.
    fn draw_octopus_merge(&self, line: &mut GraphLine<'_>) {
        // The parents of a merge commit can be arbitrarily reordered as they
        // are mapped onto display columns, for example this is a valid merge:
        //
        //	| | *---.
        //	| | |\ \ \
        //	| | |/ / /
        //	| |/| | /
        //	| |_|_|/
        //	|/| | |
        //	3 1 0 2
        //
        // The numbers denote which parent of the merge each visual column
        // corresponds to; we can't assume that the parents will initially
        // display in the order given by new_columns.
        //
        // To find the right color for each dash, we need to consult the
        // mapping array, starting from the column 2 places to the right of the
        // merge commit, and use that to find out which logical column each
        // edge will collapse to.
        //
        // Commits are rendered once all edges have collapsed to their correct
        // logcial column, so commit_index gives us the right visual offset for
        // the merge commit.
        let dashed_parents = usize::try_from(self.num_dashed_parents()).unwrap_or(0);
        for i in 0..dashed_parents {
            let j = self.mapping[(self.commit_index + i + 2) * 2];
            let col = &self.new_columns[j as usize];

            line.write_column(self, col, b'-');

            // Commit is at commit_index, each iteration move one lane to
            // the right from the commit.
            if self.needs_truncation(self.commit_index + 1 + i) {
                line.addstr("~ ");
                break;
            }

            line.write_column(self, col, if i == dashed_parents - 1 { b'.' } else { b'-' });
        }
    }

    /// Output the row containing this commit
    fn output_commit_line(&mut self, line: &mut GraphLine<'_>) {
        // Iterate up to and including the number of columns,
        // since the current commit may not be in any of the existing
        // columns.  (This happens when the current commit doesn't have any
        // children that we have already processed.)
        let mut seen_this = false;
        for i in 0..=self.columns.len() {
            let col = self.columns.get(i).copied();
            if col.is_none() && seen_this {
                break;
            }

            let Some(col) = col.filter(|col| Some(col.commit) != self.commit) else {
                seen_this = true;
                if self.is_visual_root && !self.no_indent {
                    // Each visual column is 2 characters wide.
                    // Omit the indentation for the first visual
                    // root in cascade mode.
                    //
                    // Have a max of 4 columns when cascading, after
                    // that wrap it and repeat.
                    let padding = ((self.visual_root_depth - usize::from(self.visual_root_cascade)) % 4) * 2;
                    line.addchars(b' ', padding);
                    self.width += padding;
                }
                line.addstr(self.commit_char);

                if self.needs_truncation(i) {
                    line.addch(b' ');
                    break;
                }

                if self.parents.len() > 2 {
                    self.draw_octopus_merge(line);
                }
                line.addch(b' ');
                continue;
            };

            if self.needs_truncation(i) {
                line.addstr("~ ");
                break;
            }
            let c = if seen_this && self.edges_added > 1 {
                b'\\'
            } else if seen_this && self.edges_added == 1 {
                // This is either a right-skewed 2-way merge
                // commit, or a left-skewed 3-way merge.
                // There is no PreCommit stage for such
                // merges, so this is the first line of output
                // for this commit.  Check to see what the previous
                // line of output was.
                //
                // If it was PostMerge, the branch line
                // coming into this commit may have been '\',
                // and not '|' or '/'.  If so, output the branch
                // line as '\' on this line, instead of '|'.  This
                // makes the output look nicer.
                let after_merge =
                    self.prev_state == GraphState::PostMerge && self.prev_edges_added > 0 && self.prev_commit_index < i;
                if after_merge { b'\\' } else { b'|' }
            } else if self.prev_state == GraphState::Collapsing
                && self.old_mapping[2 * i + 1] == i as i32
                && self.mapping[2 * i] < i as i32
            {
                b'/'
            } else {
                b'|'
            };
            line.write_column(self, &col, c);
            line.addch(b' ');
        }

        // Update the state
        //
        // If the commit is a merge and the first parent is in a visible lane,
        // then the PostMerge is needed to draw the merge lane.
        //
        // If the commit is over the truncation limit, but the first parent is on
        // a visible lane, then we still need the merge lane but truncated.
        //
        // If both commit and first parent are over the truncation limit, then
        // there's no need to draw the merge lane because it would work as a
        // padding lane.
        let first_parent_visible = || {
            // -1, which is visible, if it has no column in C.
            self.find_new_column_by_commit(self.parents[0]).is_none_or(|lane| !self.needs_truncation(lane))
        };
        if self.parents.len() > 1 && (!self.needs_truncation(self.commit_index) || first_parent_visible()) {
            self.update_state(GraphState::PostMerge);
        } else {
            self.finish_or_collapse();
        }
    }

    /// Output the post-merge row
    fn output_post_merge_line(&mut self, line: &mut GraphLine<'_>) {
        const MERGE_CHARS: [u8; 3] = *b"/|\\";
        let mut seen_this = false;
        let mut parent_col: Option<Column> = None;
        let num_columns = self.columns.len();

        'columns: for i in 0..=num_columns {
            let col = self.columns.get(i).copied();
            if col.is_none() && seen_this {
                break;
            }

            let Some(col) = col.filter(|col| Some(col.commit) != self.commit) else {
                // Since the current commit is a merge find
                // the columns for the parent commits in
                // new_columns and use those to format the
                // edges.
                let mut idx = self.merge_layout as usize;
                seen_this = true;

                let last = self.parents.len() - 1;
                for (j, &parent) in self.parents.iter().enumerate() {
                    let par_column = self.find_new_column_by_commit(parent).expect("parents have columns");
                    line.write_column(self, &self.new_columns[par_column], MERGE_CHARS[idx]);

                    // j counts parents, it needs to be halved to be
                    // comparable with i. Don't truncate if there are
                    // no more lanes to print (end of the lane)
                    if self.needs_truncation(j / 2 + i) && j / 2 + i <= num_columns {
                        if !(j + i * 2).is_multiple_of(2) {
                            line.addch(b' ');
                        }
                        line.addstr("~ ");
                        break 'columns;
                    }

                    if idx == 2 {
                        // Check if the next lane needs truncation
                        // to avoid having the padding doubled
                        if self.needs_truncation(j.div_ceil(2) + i) && j < last {
                            line.addstr("~ ");
                            break 'columns;
                        } else if self.edges_added > 0 || j < last {
                            line.addch(b' ');
                        }
                    } else {
                        idx += 1;
                    }
                }
                if self.edges_added == 0 {
                    line.addch(b' ');
                }
                continue;
            };

            if self.needs_truncation(i) {
                line.addstr("~ ");
                break;
            } else if seen_this {
                line.write_column(self, &col, if self.edges_added > 0 { b'\\' } else { b'|' });
                // If it's between two lanes and next would be truncated,
                // don't add space padding.
                if !self.needs_truncation(i + 1) {
                    line.addch(b' ');
                }
            } else {
                line.write_column(self, &col, b'|');
                if self.merge_layout != 0 || i + 1 != self.commit_index {
                    match &parent_col {
                        Some(parent_col) => line.write_column(self, parent_col, b'_'),
                        None => line.addch(b' '),
                    }
                }
            }

            if col.commit == self.parents[0] {
                parent_col = Some(col);
            }
        }

        // Update the state
        self.finish_or_collapse();
    }

    fn output_collapsing_line(&mut self, line: &mut GraphLine<'_>) {
        // The edge that moves horizontally and its target.
        let mut horizontal: Option<(usize, usize)> = None;

        // Swap the mapping and old_mapping arrays
        std::mem::swap(&mut self.mapping, &mut self.old_mapping);

        // Clear out the mapping array
        self.mapping[..self.mapping_size].fill(-1);

        for i in 0..self.mapping_size {
            let old_target = self.old_mapping[i];
            let Ok(target) = usize::try_from(old_target) else { continue };

            // Since update_columns() always inserts the leftmost
            // column first, each branch's target location should
            // always be either its current location or to the left of
            // its current location.
            //
            // We never have to move branches to the right.  This makes
            // the graph much more legible, since whenever branches
            // cross, only one is moving directions.
            assert!(target * 2 <= i);

            let edge = if target * 2 == i {
                // This column is already in the
                // correct place
                assert!(self.mapping[i] == -1);
                self.mapping[i] = old_target;
                continue;
            } else if self.mapping[i - 1] < 0 {
                // Nothing is to the left.
                // Move to the left by one
                self.mapping[i - 1] = old_target;
                i
            } else if self.mapping[i - 1] == old_target {
                // There is a branch line to our left
                // already, and it is our target.  We
                // combine with this line, since we share
                // the same parent commit.
                //
                // We don't have to add anything to the
                // output or mapping, since the
                // existing branch line has already taken
                // care of it.
                continue;
            } else {
                // There is a branch line to our left,
                // but it isn't our target.  We need to
                // cross over it.
                //
                // The space just to the left of this
                // branch should always be empty.
                assert!(self.mapping[i - 1] > old_target);
                assert!(self.mapping[i - 2] < 0);
                self.mapping[i - 2] = old_target;
                i - 1
            };
            // If there isn't already an edge moving horizontally
            // select this one, which prevents any other edges from moving
            // horizontally.
            if horizontal.is_none() {
                horizontal = Some((edge, target));
                // The variable target is the index of the graph
                // column, and therefore target*2+3 is the
                // actual screen column of the first horizontal
                // line.
                for j in (target * 2 + 3..i.saturating_sub(2)).step_by(2) {
                    self.mapping[j] = old_target;
                }
            }
        }

        // Copy the current mapping array into old_mapping
        self.old_mapping[..self.mapping_size].copy_from_slice(&self.mapping[..self.mapping_size]);

        // The new mapping may be 1 smaller than the old mapping
        if self.mapping[self.mapping_size - 1] < 0 {
            self.mapping_size -= 1;
        }

        // Output out a line based on the new mapping info
        let mut used_horizontal = false;
        let mut truncated = false;
        for i in 0..self.mapping_size {
            if !truncated && self.needs_truncation(i / 2) {
                line.addstr("~ ");
                truncated = true;
            }

            let Ok(target) = usize::try_from(self.mapping[i]) else {
                if !truncated {
                    line.addch(b' ');
                }
                continue;
            };
            let c = if target * 2 == i {
                b'|'
            } else if horizontal.is_some_and(|(edge, to)| target == to && i + 1 != edge) {
                // Set the mappings for all but the
                // first segment to -1 so that they
                // won't continue into the next line.
                if i != target * 2 + 3 {
                    self.mapping[i] = -1;
                }
                used_horizontal = true;
                b'_'
            } else {
                if used_horizontal && horizontal.is_some_and(|(edge, _)| i < edge) {
                    self.mapping[i] = -1;
                }
                b'/'
            };
            if !truncated {
                line.write_column(self, &self.new_columns[target], c);
            }
        }

        // If the mapping indicates that all of the branch lines
        // are already in the correct positions, we are done.
        // Otherwise, we need to collapse some branch lines together.
        if self.is_mapping_correct() {
            self.update_state(GraphState::Padding);
        }
    }

    /// This function adds a row before a visual root, to connect the
    /// branch to the indented commit. It must only be called on a
    /// visual root.
    fn output_pre_root_line(&mut self, line: &mut GraphLine<'_>) {
        if !self.is_visual_root {
            BUG!("commit must be a visual root to call pre_root_line");
        }

        for col in &self.columns {
            if Some(col.commit) == self.commit {
                line.addch(b' ');
                line.write_column(self, col, b'\\');
            } else {
                line.write_column(self, col, b'|');
            }
            line.addch(b' ');
        }

        self.update_state(GraphState::Commit);
    }

    /// `graph_next_line()`: formats the next graph line, without a newline.
    ///
    /// Returns whether the line includes the current commit, which is the case
    /// exactly once for each update.
    pub fn next_line(&mut self, sb: &mut Vec<u8>) -> bool {
        // We could conceivable be called without a commit
        // if our caller has a bug, and invokes next_line()
        // immediately after init(), without first calling
        // update().  Return without outputting anything in this
        // case.
        if self.commit.is_none() {
            return true;
        }

        let mut line = GraphLine { buf: sb, width: 0 };
        let state = self.state;
        match state {
            GraphState::Padding => self.output_padding_line(&mut line),
            GraphState::Skip => self.output_skip_line(&mut line),
            GraphState::PreCommit => self.output_pre_commit_line(&mut line),
            GraphState::PreRoot => self.output_pre_root_line(&mut line),
            GraphState::Commit => self.output_commit_line(&mut line),
            GraphState::PostMerge => self.output_post_merge_line(&mut line),
            GraphState::Collapsing => self.output_collapsing_line(&mut line),
        }
        self.pad_horizontally(&mut line);
        state == GraphState::Commit
    }

    /// `graph_padding_line()`: outputs a padding line in the graph.
    /// This is similar to next_line().  However, it is guaranteed to
    /// never print the current commit line.  Instead, if the commit line is
    /// next, it will simply output a line of vertical padding, extending the
    /// branch lines downwards, but leaving them otherwise unchanged.
    fn padding_line(&mut self, sb: &mut Vec<u8>) {
        if self.state != GraphState::Commit {
            self.next_line(sb);
            return;
        }

        let mut line = GraphLine { buf: sb, width: 0 };
        for (i, col) in self.columns.iter().enumerate() {
            if self.needs_truncation(i) {
                line.addstr("~ ");
                break;
            }

            line.write_column(self, col, b'|');

            let wide = Some(col.commit) == self.commit && self.parents.len() > 2;
            line.addchars(b' ', if wide { (self.parents.len() - 2) * 2 } else { 1 });
        }
        self.pad_horizontally(&mut line);

        // Update prev_state since we have output a padding line
        self.prev_state = GraphState::Padding;
    }

    /// `graph_is_commit_finished()`
    pub fn is_commit_finished(&self) -> bool {
        self.state == GraphState::Padding
    }
}

/// `graph_show_*()`: printing to the output of the diff. Without a graph, only the
/// prefix of the diff options is printed.
impl RevInfo {
    fn graph_line_prefix(&self) -> Vec<u8> {
        self.diffopt.line_prefix.clone().unwrap_or_default()
    }

    fn graph_write(&self, msg: &[u8]) {
        self.diffopt.out().write(msg);
    }

    /// `graph_show_commit()`: prints the graph up to and including the line
    /// containing this commit, without a newline on the last line.
    pub fn graph_show_commit(&self) {
        let mut msgbuf = self.graph_line_prefix();
        if let Some(graph) = &self.graph {
            let mut graph = graph.borrow_mut();
            // When showing a diff of a merge against each of its parents, we
            // are called once for each parent without update() having been
            // called.  In this case, simply output a single padding line.
            if graph.is_commit_finished() {
                msgbuf.extend_from_slice(&self.graph_line_prefix());
                graph.padding_line(&mut msgbuf);
            } else {
                while !graph.next_line(&mut msgbuf) {
                    msgbuf.push(b'\n');
                    msgbuf.extend_from_slice(&self.graph_line_prefix());
                    if graph.is_commit_finished() {
                        break;
                    }
                }
            }
        }
        self.graph_write(&msgbuf);
    }

    /// `graph_show_oneline()`: prints one line of the graph without a newline.
    pub fn graph_show_oneline(&self) {
        let mut msgbuf = self.graph_line_prefix();
        if let Some(graph) = &self.graph {
            graph.borrow_mut().next_line(&mut msgbuf);
        }
        self.graph_write(&msgbuf);
    }

    /// `graph_show_padding()`: prints one line of vertical graph padding without
    /// a newline.
    pub fn graph_show_padding(&self) {
        let mut msgbuf = self.graph_line_prefix();
        if let Some(graph) = &self.graph {
            graph.borrow_mut().padding_line(&mut msgbuf);
        }
        self.graph_write(&msgbuf);
    }

    /// `graph_show_remainder()`: prints the rest of the graph for this commit,
    /// without a newline on the last line. Returns whether there was something
    /// to print.
    pub fn graph_show_remainder(&self) -> bool {
        let mut msgbuf = self.graph_line_prefix();
        let mut shown = false;
        if let Some(graph) = &self.graph {
            let mut graph = graph.borrow_mut();
            while !graph.is_commit_finished() {
                if shown {
                    msgbuf.push(b'\n');
                    msgbuf.extend_from_slice(&self.graph_line_prefix());
                }
                graph.next_line(&mut msgbuf);
                shown = true;
            }
        }
        self.graph_write(&msgbuf);
        shown
    }

    /// `graph_show_strbuf()`: all lines but the first will be prefixed with the
    /// graph output. There is no graph line after the final newline.
    fn graph_show_strbuf(&self, sb: &[u8]) {
        for (i, line) in sb.split_inclusive(|&c| c == b'\n').enumerate() {
            if i > 0 {
                self.graph_show_oneline();
            }
            self.graph_write(line);
        }
    }

    /// `graph_show_commit_msg()`: prints a commit message and the remainder of
    /// the graph.
    ///
    /// If the message ends with a newline, the output will end with a newline.
    /// If the message is missing a terminating newline (including if it is
    /// empty), the output will also be missing a terminating newline.
    pub fn graph_show_commit_msg(&self, sb: &[u8]) {
        // Show the commit message
        self.graph_show_strbuf(sb);

        let Some(graph) = &self.graph else { return };
        let newline_terminated = sb.ends_with(b"\n");

        // If there is more output needed for this commit, show it now
        if !graph.borrow().is_commit_finished() {
            // If sb doesn't have a terminating newline, print one now,
            // so we can start the remainder of the graph output on a
            // new line.
            if !newline_terminated {
                self.graph_write(b"\n");
            }

            self.graph_show_remainder();

            // If sb ends with a newline, our output should too.
            if newline_terminated {
                self.graph_write(b"\n");
            }
        }
    }
}
