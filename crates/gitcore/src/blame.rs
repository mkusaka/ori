//! Finding the commits that lines of a file come from. Ported from blame.c.

mod fuzzy;

use crate::alloc::CommitRef;
use crate::bloom::{BloomFilterSettings, BloomKey, get_bloom_filter};
use crate::commit::{
    GENERATION_NUMBER_INFINITY, compare_commits_by_commit_date, list_append, list_free, list_from, list_iter,
    lookup_commit_reference, lookup_commit_reference_gently, set_commit_buffer,
};
use crate::commit_graph::{commit_graph_generation, get_bloom_filter_settings};
use crate::commit_slab::CommitSlab;
use crate::convert::convert_to_git;
use crate::ctype::isalnum;
use crate::date::{TIME_MAX, time_now};
use crate::diff::{
    DIFF_DETECT_RENAME, DIFF_FORMAT_NO_OUTPUT, DiffOptions, diff_flush, diff_setup_done, diffcore_std, textconv_object,
};
use crate::diff_lib::do_diff_cache;
use crate::diffcore::FileData;
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::ident::{WantIdent, fmt_ident};
use crate::object::{ObjectType, S_IFINVALID, canon_mode, create_ce_mode, s_isgitlink};
use crate::oidset::OidSet;
use crate::pathspec::{PATHSPEC_ALL_MAGIC, PATHSPEC_LITERAL, PATHSPEC_LITERAL_PATH, parse_pathspec};
use crate::prio_queue::PrioQueue;
use crate::read_cache::{ADD_CACHE_OK_TO_ADD, ADD_CACHE_OK_TO_REPLACE};
use crate::refs::{RESOLVE_REF_READING, get_main_ref_store};
use crate::repository::{Repository, git_path_merge_head, the_repository};
use crate::revision::{RevInfo, UNINTERESTING, mark_parents_uninteresting};
use crate::setup::setup_work_tree;
use crate::strbuf;
use crate::tag::deref_tag;
use crate::trace2;
use crate::tree_diff::diff_tree_oid;
use crate::tree_walk::get_tree_entry;
use crate::usage::{b, errno};
use crate::wrapper::{lstat, open, stat};
use crate::xdiff::{XdEmitConf, XpParam};
use crate::xdiff_interface::xdi_diff_hunks;
use fuzzy::{BlameLineTracker, Fingerprint, guess_line_blames, line_fingerprints};
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

pub const PICKAXE_BLAME_MOVE: u32 = 0o1;
pub const PICKAXE_BLAME_COPY: u32 = 0o2;
pub const PICKAXE_BLAME_COPY_HARDER: u32 = 0o4;
pub const PICKAXE_BLAME_COPY_HARDEST: u32 = 0o10;

const BLAME_DEFAULT_MOVE_SCORE: u32 = 20;
const BLAME_DEFAULT_COPY_SCORE: u32 = 40;

/// `struct blame_origin`: one blob in a commit that is being suspected
pub struct BlameOrigin {
    /// Origins are refcounted and usually we keep the blob contents to be
    /// reused.
    pub refcnt: i32,
    /// Record preceding blame record for this blob
    pub previous: Option<OriginId>,
    pub commit: CommitRef,
    /// Blame entries that may be attributed to
    /// this origin's commit or to parent commits.  When a commit
    /// is being processed, all suspects will be moved, either by
    /// assigning them to an origin in a different commit, or by
    /// shipping them to the scoreboard's ent list because they
    /// cannot be attributed to a different commit.
    pub suspects: Vec<BlameEntry>,
    file: Option<Rc<FileData>>,
    fingerprints: Option<Vec<Fingerprint>>,
    blob_oid: ObjectId,
    mode: u32,
    /// guilty gets set when shipping any suspects to the final
    /// blame list instead of other commits
    pub guilty: bool,
    pub path: Rc<[u8]>,
}

/// The index of an origin in the scoreboard.
pub type OriginId = usize;

/// `struct blame_entry`: each group of lines is described by a blame_entry; it
/// can be split as we pass blame to the parents.  They are arranged in lists
/// kept as `suspects' of some unprocessed origin, or entered (when the
/// blame origin has been finalized) into the scoreboard structure.
/// While the scoreboard structure is only sorted at the end of
/// processing (according to final image line number), the lists
/// attached to an origin are sorted by the target line number.
#[derive(Clone, Copy, Debug)]
pub struct BlameEntry {
    /// the first line of this group in the final image;
    /// internally all line numbers are 0 based.
    pub lno: i32,
    /// how many lines this group has
    pub num_lines: i32,
    /// the commit that introduced this group into the final image
    pub suspect: OriginId,
    /// the line number of the first line of this group in the
    /// suspect's file; internally all line numbers are 0 based.
    pub s_lno: i32,
    /// how significant this entry is -- cached to avoid
    /// scanning the lines over and over.
    pub score: u32,
    pub ignored: bool,
    pub unblamable: bool,
}

impl BlameEntry {
    /// Splits a blame entry into two entries at 'len' lines.  The original
    /// consists of len lines, i.e. [e.lno, e.lno + len), and the second part,
    /// which is returned, consists of the remainder: [e.lno + len, e.lno +
    /// e.num_lines).  The caller needs to sort out the reference counting for the
    /// new entry's suspect.
    fn split_at(&mut self, len: i32) -> BlameEntry {
        let rest = BlameEntry {
            lno: self.lno + len,
            s_lno: self.s_lno + len,
            num_lines: self.num_lines - len,
            score: 0,
            ..*self
        };
        self.num_lines = len;
        self.score = 0;
        rest
    }
}

/// An entry that is split into the lines before a chunk, those to be blamed on the
/// parent, and those after it.
type Split = [Option<BlameEntry>; 3];

/// The origin in the parent that a split passes blame to.
fn blamed_origin(split: &Option<Split>) -> Option<OriginId> {
    split.as_ref()?[1].map(|middle| middle.suspect)
}

/// The lists of entries of a target while its blame is passed to a parent.
struct ChunkLists {
    parent: OriginId,
    target: OriginId,
    /// The entries of the target that are not dealt with yet.
    src: VecDeque<BlameEntry>,
    /// The entries that the parent is blamed for.
    dst: Vec<BlameEntry>,
    /// The entries that stay with the target.
    kept: Vec<BlameEntry>,
}

impl ChunkLists {
    fn prepend(&mut self, entries: Vec<BlameEntry>) {
        for e in entries.into_iter().rev() {
            self.src.push_front(e);
        }
    }
}

struct Chunk {
    tlno: i32,
    offset: i32,
    same: i32,
    parent_len: i32,
    ignore_diffs: bool,
}

/// What `pass_blame()` found in the parents.
#[derive(Default)]
struct PassLists {
    scapegoats: Vec<Option<OriginId>>,
    /// Unsorted blames for origins in the parents.
    blamed: Vec<BlameEntry>,
    /// Entries that are not worth to look for moves and copies.
    toosmall: Vec<BlameEntry>,
}

/// Changed-path Bloom filter keys. These can help prevent
/// computing diffs against first parents, but we need to
/// expand the list as code is moved or files are renamed.
struct BlameBloomData {
    settings: BloomFilterSettings,
    keys: Vec<BloomKey>,
    count_queries: i64,
    count_no: i64,
}

impl BlameBloomData {
    fn add_key(&mut self, path: &[u8]) {
        self.keys.push(BloomKey::new(path, &self.settings));
    }
}

/// `struct blame_scoreboard`: the current state of the blame assignment.
pub struct BlameScoreboard {
    /// the final commit (i.e. where we started digging from)
    pub final_commit: Option<CommitRef>,
    /// Priority queue for commits with unassigned blame records
    commits: PrioQueue<'static, CommitRef>,
    pub repo: &'static Repository,
    pub revs: RevInfo,
    pub path: Vec<u8>,

    /// The contents in the final image.
    /// Used by many functions to obtain contents of the nth line,
    /// indexed with scoreboard.lineno[blame_entry.lno].
    pub final_buf: Rc<FileData>,

    /// list of blames
    pub ent: Vec<BlameEntry>,

    pub ignore_list: OidSet,

    /// look-up a line in the final buffer
    pub num_lines: i32,
    lineno: Vec<usize>,

    // stats
    pub num_read_blob: i32,
    pub num_get_patch: i32,
    pub num_commits: i32,

    // blame for a blame_entry with score lower than these thresholds
    // is not passed to the parent using move/copy logic.
    pub move_score: u32,
    pub copy_score: u32,

    /// use this file's contents as the final image
    pub contents_from: Option<Vec<u8>>,

    // flags
    pub reverse: bool,
    pub show_root: bool,
    pub xdl_opts: u64,
    pub no_whole_file_rename: bool,

    bloom_data: Option<BlameBloomData>,

    origins: Vec<BlameOrigin>,
    /// The origins of each commit.  The presence in this list does not count
    /// towards the origin's reference count.
    blame_suspects: CommitSlab<Vec<OriginId>>,
}

fn append_parent(
    r: &'static Repository,
    tail: &'static Cell<crate::commit::CommitList>,
    oid: &ObjectId,
) -> &'static Cell<crate::commit::CommitList> {
    let Some(parent) = lookup_commit_reference(r, oid) else { die!("no such commit {}", oid) };
    list_append(parent, tail)
}

fn append_merge_parents(r: &'static Repository, mut tail: &'static Cell<crate::commit::CommitList>) {
    let path = git_path_merge_head(r);
    let merge_head = open(path, libc::O_RDONLY, 0);
    if merge_head < 0 {
        if errno() == libc::ENOENT {
            return;
        }
        die!("cannot open '{}' for reading", b(path));
    }

    let mut line = Vec::new();
    while strbuf::getwholeline_fd(&mut line, merge_head, b'\n') {
        let Some(oid) = get_oid_hex(&line, r.hash_algo()) else {
            die!("unknown line in '{}': {}", b(path), b(&line));
        };
        tail = append_parent(r, tail, &oid);
    }
    crate::wrapper::close(merge_head);
}

fn verify_working_tree_path(r: &'static Repository, work_tree: CommitRef, path: &[u8]) {
    for parent in list_iter(work_tree.parents()) {
        if let Some((blob_oid, _)) = get_tree_entry(r, &parent.object.oid, path)
            && r.objects().object_type(&blob_oid) == Some(ObjectType::Blob)
        {
            return;
        }
    }

    let index = r.index();
    match index.name_pos(path) {
        Ok(_) => {}                                                        // path is in the index
        Err(pos) if pos < index.nr() && index.ce(pos).name() == path => {} // path is in the index, unmerged
        Err(_) => die!("no such path '{}' in HEAD", b(path)),
    }
}

/// Runs a diff and returns the hunks: start and length in the first, and in the
/// second file.
fn diff_hunks(file_a: &[u8], file_b: &[u8], xdl_opts: u64) -> Option<Vec<[i32; 4]>> {
    let xpp = XpParam { flags: xdl_opts, ..XpParam::default() };
    let mut hunks = Vec::new();
    xdi_diff_hunks(file_a, file_b, &xpp, &XdEmitConf::default(), &mut |start_a, count_a, start_b, count_b| {
        hunks.push([start_a, count_a, start_b, count_b].map(|n| n as i32));
        0
    })
    .ok()?;
    Some(hunks)
}

/// The offset of each line, and that of the end.
fn find_line_starts(buf: &[u8]) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(buf.iter().enumerate().filter(|(_, c)| **c == b'\n').map(|(i, _)| i + 1));
    if *starts.last().expect("not empty") != buf.len() {
        starts.push(buf.len());
    }
    starts
}

/// Any merge of blames happens on lists of blames that arrived via
/// different parents in a single suspect.  In this case, we want to
/// sort according to the suspect line numbers as opposed to the final
/// image line numbers.
fn blame_merge(list1: Vec<BlameEntry>, list2: Vec<BlameEntry>) -> Vec<BlameEntry> {
    let mut out = Vec::with_capacity(list1.len() + list2.len());
    let (mut p1, mut p2) = (list1.into_iter().peekable(), list2.into_iter().peekable());
    while let (Some(e1), Some(e2)) = (p1.peek(), p2.peek()) {
        let first = e1.s_lno <= e2.s_lno;
        out.extend(if first { p1.next() } else { p2.next() });
    }
    out.extend(p1);
    out.extend(p2);
    out
}

/// The options to compare a tree with that of a parent.
fn diff_options(r: &'static Repository) -> DiffOptions {
    let mut diff_opts = DiffOptions::new(r);
    diff_opts.flags.recursive = true;
    diff_opts.output_format = DIFF_FORMAT_NO_OUTPUT;
    diff_opts
}

/// Queues the differences between the parent and the commit, which may stand for
/// the index.
fn diff_with_parent(parent: CommitRef, commit: CommitRef, diff_opts: &mut DiffOptions) {
    let r = diff_opts.repo;
    let parent_tree = parent.tree_oid(r);
    if commit.object.oid.is_null() {
        do_diff_cache(&parent_tree.unwrap_or_else(|| r.null_oid()), diff_opts);
    } else {
        diff_tree_oid(parent_tree.as_ref(), commit.tree_oid(r).as_ref(), b"", diff_opts);
    }
}

impl BlameScoreboard {
    /// `init_scoreboard()`
    pub fn new(repo: &'static Repository, revs: RevInfo, path: Vec<u8>) -> BlameScoreboard {
        BlameScoreboard {
            final_commit: None,
            commits: PrioQueue::new_lifo(),
            repo,
            revs,
            path,
            final_buf: Rc::new(FileData::Empty),
            ent: Vec::new(),
            ignore_list: OidSet::default(),
            num_lines: 0,
            lineno: Vec::new(),
            num_read_blob: 0,
            num_get_patch: 0,
            num_commits: 0,
            move_score: BLAME_DEFAULT_MOVE_SCORE,
            copy_score: BLAME_DEFAULT_COPY_SCORE,
            contents_from: None,
            reverse: false,
            show_root: false,
            xdl_opts: 0,
            no_whole_file_rename: false,
            bloom_data: None,
            origins: Vec::new(),
            blame_suspects: CommitSlab::new(),
        }
    }

    pub fn origin(&self, o: OriginId) -> &BlameOrigin {
        &self.origins[o]
    }

    /// `get_blame_suspects()`: the origins of a commit that are in use.
    pub fn blame_suspects(&self, commit: CommitRef) -> &[OriginId] {
        self.blame_suspects.peek(commit).map_or(&[], Vec::as_slice)
    }

    fn incref(&mut self, o: OriginId) -> OriginId {
        self.origins[o].refcnt += 1;
        o
    }

    /// `blame_origin_decref()`
    pub fn origin_decref(&mut self, o: OriginId) {
        let origin = &mut self.origins[o];
        origin.refcnt -= 1;
        if origin.refcnt > 0 {
            return;
        }
        origin.file = None;
        let (commit, previous) = (origin.commit, origin.previous.take());
        if let Some(previous) = previous {
            self.origin_decref(previous);
        }
        self.blame_suspects.at(commit).retain(|&p| p != o);
    }

    /// Given a commit and a path in it, create a new origin structure.
    /// The callers that add blame to the scoreboard should use
    /// [`Self::get_origin`] to obtain shared, refcounted copy instead of calling
    /// this function directly.
    fn make_origin(&mut self, commit: CommitRef, path: &[u8]) -> OriginId {
        let o = self.origins.len();
        self.origins.push(BlameOrigin {
            refcnt: 1,
            previous: None,
            commit,
            suspects: Vec::new(),
            file: None,
            fingerprints: None,
            blob_oid: self.repo.null_oid(),
            mode: 0,
            guilty: false,
            path: path.into(),
        });
        self.blame_suspects.at(commit).insert(0, o);
        o
    }

    /// Locate an existing origin or create a new one.
    /// This moves the origin to front position in the list of the commit.
    fn get_origin(&mut self, commit: CommitRef, path: &[u8]) -> OriginId {
        let suspects = self.blame_suspects.at(commit);
        if let Some(pos) = suspects.iter().position(|&o| *self.origins[o].path == *path) {
            // bump to front
            suspects[..=pos].rotate_right(1);
            let o = suspects[0];
            return self.incref(o);
        }
        self.make_origin(commit, path)
    }

    /// Prepare a dummy commit that represents the work tree (or staged) item.
    /// Note that annotating work tree item never works in the reverse.
    fn fake_working_tree_commit(&mut self, oid: &ObjectId) -> CommitRef {
        let r = self.repo;
        let path = self.path.clone();
        let contents_from = self.contents_from.clone();

        r.read_index();
        let commit = r.parsed_objects.alloc_commit_node(&r.null_oid());
        commit.object.set_parsed(true);
        commit.set_date(time_now() as u64);
        // Commits are never freed.
        let head: &'static Cell<_> = Box::leak(Box::default());
        append_merge_parents(r, append_parent(r, head, oid));
        commit.set_parents(head.get());
        verify_working_tree_path(r, commit, &path);

        let origin = self.make_origin(commit, &path);

        let (name, email): (&[u8], &[u8]) = match contents_from {
            Some(_) => (b"External file (--contents)", b"external.file"),
            None => (b"Not Committed Yet", b"not.committed.yet"),
        };
        let ident = fmt_ident(Some(name), Some(email), WantIdent::Blank, None, 0);
        let mut msg = b"tree 0000000000000000000000000000000000000000\n".to_vec();
        for parent in list_iter(commit.parents()) {
            addf!(&mut msg, "parent {}\n", parent.object.oid);
        }
        addf!(
            &mut msg,
            "author {}\ncommitter {}\n\nVersion of {} from {}\n",
            b(&ident),
            b(&ident),
            b(&path),
            match contents_from.as_deref() {
                None => b(&path),
                Some(b"-") => b(b"standard input"),
                Some(from) => b(from),
            }
        );
        set_commit_buffer(commit, Some(Rc::new(msg)));

        let mut mode = 0;
        let buf = if contents_from.as_deref() != Some(b"-") {
            let (read_from, st) = match &contents_from {
                Some(from) => {
                    let Some(st) = stat(from) else { die_errno!("Cannot stat '{}'", b(from)) };
                    (from, st)
                }
                None => {
                    let Some(st) = lstat(&path) else { die_errno!("Cannot lstat '{}'", b(&path)) };
                    (&path, st)
                }
            };
            mode = canon_mode(st.st_mode.into());
            match st.st_mode & libc::S_IFMT {
                libc::S_IFREG => {
                    let converted = self
                        .revs
                        .diffopt
                        .flags
                        .allow_textconv
                        .then(|| textconv_object(r, read_from, mode, &r.null_oid(), false))
                        .flatten();
                    converted.unwrap_or_else(|| {
                        let mut buf = Vec::new();
                        if strbuf::read_file(&mut buf, read_from) as i64 != st.st_size {
                            die_errno!("cannot open or read '{}'", b(read_from));
                        }
                        Rc::new(FileData::Owned(buf))
                    })
                }
                libc::S_IFLNK => match strbuf::readlink(read_from) {
                    Some(target) => Rc::new(FileData::Owned(target)),
                    None => die_errno!(raw "cannot readlink '{}'", b(read_from)),
                },
                _ => die!("unsupported file type {}", b(read_from)),
            }
        } else {
            // Reading from stdin
            let mut buf = Vec::new();
            if strbuf::read(&mut buf, 0, 0) < 0 {
                die_errno!("failed to read from stdin");
            }
            Rc::new(FileData::Owned(buf))
        };
        let buf = match convert_to_git(Some(&r.index()), &path, &buf, 0) {
            Some(converted) => Rc::new(FileData::Owned(converted)),
            None => buf,
        };
        let blob_oid = r.objects().pretend_object(&buf, ObjectType::Blob);
        self.origins[origin].file = Some(buf);
        self.origins[origin].blob_oid = blob_oid;

        // Read the current index, replace the path entry with
        // the blob without mucking with its mode or type
        // bits; we are not going to write this index out -- we just
        // want to run "diff-index --cached".
        r.index().discard();
        r.read_index();
        let index = r.index();

        if mode == 0 {
            mode = match index.name_pos(&path) {
                Ok(pos) => index.ce(pos).mode(),
                // Let's not bother reading from HEAD tree
                Err(_) => 0o100644,
            };
        }
        let ce = index.make_empty_entry(&path);
        ce.set_oid(&blob_oid);
        ce.set_mode(create_ce_mode(mode));
        index.add_entry(ce, ADD_CACHE_OK_TO_ADD | ADD_CACHE_OK_TO_REPLACE);

        index.cache_tree_invalidate_path(&path);

        commit
    }

    /// Given an origin, prepare the contents to be used by the
    /// diff machinery
    fn fill_origin_blob(&mut self, o: OriginId, fill_fingerprints: bool) -> Rc<FileData> {
        let origin = &self.origins[o];
        let file = match &origin.file {
            Some(file) => file.clone(),
            None => {
                self.num_read_blob += 1;
                let (path, blob_oid, mode) = (origin.path.clone(), origin.blob_oid, origin.mode);
                let Some(file) = self.read_blob(&path, mode, &blob_oid) else {
                    die!("Cannot read blob {} for path {}", blob_oid, b(&path));
                };
                self.origins[o].file = Some(file.clone());
                file
            }
        };
        if fill_fingerprints {
            self.origins[o].fingerprints.get_or_insert_with(|| line_fingerprints(&file, &find_line_starts(&file)));
        }
        file
    }

    fn read_blob(&self, path: &[u8], mode: u32, oid: &ObjectId) -> Option<Rc<FileData>> {
        if self.revs.diffopt.flags.allow_textconv
            && let Some(converted) = textconv_object(self.repo, path, mode, oid, true)
        {
            return Some(converted);
        }
        let (_, buf) = the_repository().objects().read_object(oid)?;
        Some(Rc::new(FileData::Owned(buf)))
    }

    fn drop_origin_blob(&mut self, o: OriginId) {
        self.origins[o].file = None;
        self.origins[o].fingerprints = None;
    }

    /// `blame_sort_final()`
    pub fn sort_final(&mut self) {
        self.ent.sort_by_key(|e| e.lno);
    }

    /// `blame_coalesce()`: if two blame entries that are next to each other came
    /// from contiguous lines in the same origin (i.e. <commit, path> pair),
    /// merge them together.
    pub fn coalesce(&mut self) {
        let mut merged: Vec<BlameEntry> = Vec::with_capacity(self.ent.len());
        for next in std::mem::take(&mut self.ent) {
            match merged.last_mut() {
                Some(ent)
                    if ent.suspect == next.suspect
                        && ent.s_lno + ent.num_lines == next.s_lno
                        && ent.lno + ent.num_lines == next.lno
                        && ent.ignored == next.ignored
                        && ent.unblamable == next.unblamable =>
                {
                    ent.num_lines += next.num_lines;
                    ent.score = 0;
                    self.origin_decref(next.suspect);
                }
                _ => merged.push(next),
            }
        }
        self.ent = merged;
    }

    /// Merge the given sorted list of blames into a preexisting origin.
    /// If there were no previous blames to that commit, it is entered into
    /// the commit priority queue of the score board.
    fn queue_blames(&mut self, porigin: OriginId, sorted: Vec<BlameEntry>) {
        if !self.origins[porigin].suspects.is_empty() {
            let suspects = std::mem::take(&mut self.origins[porigin].suspects);
            self.origins[porigin].suspects = blame_merge(suspects, sorted);
            return;
        }
        let commit = self.origins[porigin].commit;
        let queued = self.blame_suspects(commit).iter().any(|&o| !self.origins[o].suspects.is_empty());
        self.origins[porigin].suspects = sorted;
        if !queued {
            self.commits.put(commit);
        }
    }

    /// Fill the blob of an origin if it hasn't, so that later
    /// call to [`Self::fill_origin_blob`] can use it to locate the data.
    /// It is also used to pass the blame for the entire file to
    /// the parent to detect the case where a child's blob is identical to
    /// that of its parent's.
    ///
    /// This also fills the mode for corresponding tree path.
    fn fill_blob_and_mode(&mut self, o: OriginId) -> bool {
        let r = self.repo;
        let origin = &mut self.origins[o];
        if !origin.blob_oid.is_null() {
            return true;
        }
        match get_tree_entry(r, &origin.commit.object.oid, &origin.path) {
            Some((oid, mode)) if r.objects().object_type(&oid) == Some(ObjectType::Blob) => {
                (origin.blob_oid, origin.mode) = (oid, mode);
                true
            }
            _ => {
                (origin.blob_oid, origin.mode) = (r.null_oid(), S_IFINVALID);
                false
            }
        }
    }

    fn maybe_changed_path(&mut self, commit: CommitRef) -> bool {
        let Some(bd) = &mut self.bloom_data else { return true };
        if commit_graph_generation(commit) == GENERATION_NUMBER_INFINITY {
            return true;
        }
        let Some(filter) = get_bloom_filter(self.repo, commit) else { return true };

        bd.count_queries += 1;
        if bd.keys.iter().any(|key| filter.contains(key) != Some(false)) {
            return true;
        }
        bd.count_no += 1;
        false
    }

    /// We have an origin -- check if the same path exists in the
    /// parent and return an origin structure to represent it.
    fn find_origin(&mut self, parent: CommitRef, o: OriginId) -> Option<OriginId> {
        let (commit, path) = (self.origins[o].commit, self.origins[o].path.clone());
        // First check any existing origins
        if let Some(&porigin) = self.blame_suspects(parent).iter().find(|&&p| self.origins[p].path == path) {
            // The same path between origin and its parent
            // without renaming -- the most common case.
            return Some(self.incref(porigin));
        }

        // See if the origin->path is different between parent
        // and origin first.  Most of the time they are the
        // same and diff-tree is fairly efficient about this.
        let mut diff_opts = diff_options(self.repo);
        diff_opts.detect_rename = 0;
        diff_opts.pathspec =
            parse_pathspec(PATHSPEC_ALL_MAGIC & !PATHSPEC_LITERAL, PATHSPEC_LITERAL_PATH, Some(b""), &[&path]);
        diff_setup_done(&mut diff_opts);

        let is_first_parent = commit.parents().is_some_and(|first| first.item.get().object.oid == parent.object.oid);
        if commit.object.oid.is_null() || !is_first_parent || self.maybe_changed_path(commit) {
            diff_with_parent(parent, commit, &mut diff_opts);
        }
        diffcore_std(&mut diff_opts);

        let porigin = if diff_opts.queue.is_empty() {
            // The path is the same as parent
            Some((self.origins[o].blob_oid, self.origins[o].mode))
        } else {
            // Since origin->path is a pathspec, if the parent
            // commit had it as a directory, we will see a whole
            // bunch of deletion of files in the directory that we
            // do not care about.
            let p = diff_opts
                .queue
                .iter()
                .find(|p| p.one.path() == path)
                .or(diff_opts.queue.last())
                .expect("the queue is not empty");
            match p.status.get() {
                b'M' => Some((p.one.oid.get(), p.one.mode.get())),
                // Did not exist in parent, or type changed
                b'A' | b'T' => None,
                status => die!("internal error in blame::find_origin ({})", char::from(status)),
            }
        };
        diff_flush(&mut diff_opts);
        porigin.map(|(oid, mode)| self.parent_origin(parent, &path, oid, mode))
    }

    fn parent_origin(&mut self, parent: CommitRef, path: &[u8], blob_oid: ObjectId, mode: u32) -> OriginId {
        let porigin = self.get_origin(parent, path);
        (self.origins[porigin].blob_oid, self.origins[porigin].mode) = (blob_oid, mode);
        porigin
    }

    /// We have an origin -- find the path that corresponds to it in its
    /// parent and return an origin structure to represent it.
    fn find_rename(&mut self, parent: CommitRef, o: OriginId) -> Option<OriginId> {
        let (commit, path) = (self.origins[o].commit, self.origins[o].path.clone());

        let mut diff_opts = diff_options(self.repo);
        diff_opts.detect_rename = DIFF_DETECT_RENAME;
        diff_opts.single_follow = Some(path.to_vec());
        diff_setup_done(&mut diff_opts);

        diff_with_parent(parent, commit, &mut diff_opts);
        diffcore_std(&mut diff_opts);

        let renamed = diff_opts
            .queue
            .iter()
            .find(|p| matches!(p.status.get(), b'R' | b'C') && p.two.path() == path)
            .map(|p| p.one.clone());
        diff_flush(&mut diff_opts);

        let one = renamed?;
        if let Some(bd) = &mut self.bloom_data {
            bd.add_key(&one.path());
        }
        Some(self.parent_origin(parent, &one.path(), one.oid.get(), one.mode.get()))
    }

    /// `blame_nth_line()`: where a line begins in the final image.
    pub fn nth_line(&self, lno: i32) -> usize {
        self.lineno[lno as usize]
    }

    fn entry_text(&self, e: &BlameEntry) -> std::ops::Range<usize> {
        self.nth_line(e.lno)..self.nth_line(e.lno + e.num_lines)
    }

    /// It is known that lines between tlno to same came from parent, and e
    /// has an overlap with that range.  it also is known that parent's
    /// line plno corresponds to e's line tlno.
    ///
    /// ```text
    ///                <---- e ----->
    ///                   <------>
    ///                   <------------>
    ///             <------------>
    ///             <------------------>
    /// ```
    ///
    /// Split e into potentially three parts; before this chunk, the chunk
    /// to be blamed for the parent, and after that portion.
    ///
    /// The references are counted once the split is kept. Returns `None` if there
    /// is nothing to blame the parent for.
    fn split_overlap(e: &BlameEntry, tlno: i32, plno: i32, same: i32, parent: OriginId) -> Option<Split> {
        let mut split = [None; 3];
        let part = BlameEntry { score: 0, ..*e };
        let mut middle = BlameEntry { suspect: parent, ..part };

        if e.s_lno < tlno {
            // there is a pre-chunk part not blamed on parent
            split[0] = Some(BlameEntry { num_lines: tlno - e.s_lno, ..part });
            middle.lno = e.lno + tlno - e.s_lno;
            middle.s_lno = plno;
        } else {
            middle.s_lno = plno + (e.s_lno - tlno);
        }

        let mut chunk_end_lno = e.lno + e.num_lines;
        if same < e.s_lno + e.num_lines {
            // there is a post-chunk part not blamed on parent
            chunk_end_lno = e.lno + (same - e.s_lno);
            split[2] =
                Some(BlameEntry { lno: chunk_end_lno, s_lno: same, num_lines: e.s_lno + e.num_lines - same, ..part });
        }
        middle.num_lines = chunk_end_lno - middle.lno;

        // if it turns out there is nothing to blame the parent for,
        // forget about the splitting.
        if middle.num_lines < 1 {
            return None;
        }
        split[1] = Some(middle);
        Some(split)
    }

    /// [`Self::split_overlap`] divided an existing blame e into up to three parts
    /// in split.  Any assigned blame is moved to queue to
    /// reflect the split.
    fn split_blame(
        &mut self,
        blamed: &mut Vec<BlameEntry>,
        unblamed: &mut Vec<BlameEntry>,
        split: &Split,
        e: &BlameEntry,
    ) {
        for part in split.iter().flatten() {
            self.incref(part.suspect);
        }
        self.origin_decref(e.suspect);
        unblamed.extend(split[0]);
        unblamed.extend(split[2]);
        blamed.extend(split[1]);
    }

    /// This decides which parts of a blame entry go to the parent (added to the
    /// ignoredp list) and which stay with the target (added to the diffp list).  The
    /// actual decision was made in a separate heuristic function, and those answers
    /// for the lines in 'e' are in line_blames.
    ///
    /// Note that the blame entries on the ignoredp list are not necessarily sorted
    /// with respect to the parent's line numbers yet.
    fn ignore_blame_entry(
        &mut self,
        mut e: BlameEntry,
        parent: OriginId,
        diffp: &mut Vec<BlameEntry>,
        ignoredp: &mut Vec<BlameEntry>,
        line_blames: &[BlameLineTracker],
    ) {
        // We carve new entries off the front of e.  Each entry comes from a
        // contiguous chunk of lines: adjacent lines from the same origin
        // (either the parent or the target).
        let target = e.suspect;
        for lines in line_blames[..e.num_lines as usize].chunk_by(|a, b| a.is_adjacent_to(*b)) {
            let len = lines.len() as i32;
            let rest = (len < e.num_lines).then(|| e.split_at(len));
            if rest.is_some() {
                self.incref(target);
            }
            if lines[0].is_parent {
                e.ignored = true;
                self.origin_decref(target);
                e.suspect = self.incref(parent);
                e.s_lno = lines[0].s_lno;
                ignoredp.push(e);
            } else {
                e.unblamable = true;
                // e->s_lno is already in the target's address space.
                diffp.push(e);
            }
            let Some(rest) = rest else { break };
            e = rest;
        }
    }

    /// Process one hunk from the patch between the current suspect for
    /// blame_entry e and its parent.  This first blames any unfinished
    /// entries before the chunk (which is where target and parent start
    /// differing) on the parent, and then splits blame entries at the
    /// start and at the end of the difference region.  Since use of -M and
    /// -C options may lead to overlapping/duplicate source line number
    /// ranges, all we can rely on from sorting/merging is the order of the
    /// first suspect line number.
    ///
    /// * tlno: line number in the target where this chunk begins
    /// * same: line number in the target where this chunk ends
    /// * offset: add to tlno to get the chunk starting point in the parent
    /// * parent_len: number of lines in the parent chunk
    fn blame_chunk(&mut self, lists: &mut ChunkLists, chunk: &Chunk) {
        let &Chunk { tlno, offset, same, parent_len, ignore_diffs } = chunk;
        let (parent, target) = (lists.parent, lists.target);

        let mut second_halves = Vec::new();
        while let Some(mut e) = lists.src.pop_front_if(|e| e.s_lno < tlno) {
            // current record starts before differing portion.  If
            // it reaches into it, we need to split it up and
            // examine the second part separately.
            if e.s_lno + e.num_lines > tlno {
                // Move second half to a new record
                second_halves.push(e.split_at(tlno - e.s_lno));
            } else {
                self.origin_decref(e.suspect);
            }
            // Pass blame for everything before the differing
            // chunk to the parent
            e.suspect = self.incref(parent);
            e.s_lno += offset;
            lists.dst.push(e);
        }
        // As we don't know how much of a common stretch after this
        // diff will occur, the currently blamed parts are all that we
        // can assign to the parent for now.

        // Prepend the split off portions: everything after e starts
        // after the blameable portion.
        lists.prepend(second_halves);

        // Now retain records on the target while parts are different
        // from the parent.
        let line_blames = if ignore_diffs && same > tlno {
            let mut fingerprints = self.origins[parent].fingerprints.take().expect("filled before");
            let target = self.origins[target].fingerprints.as_ref().expect("filled before");
            let blames = guess_line_blames(&mut fingerprints, target, tlno, offset, same, parent_len);
            self.origins[parent].fingerprints = Some(fingerprints);
            blames
        } else {
            Vec::new()
        };

        let mut second_halves = Vec::new();
        let mut ignored = Vec::new();
        while let Some(mut e) = lists.src.pop_front_if(|e| e.s_lno < same) {
            // If current record extends into sameness, need to split.
            if e.s_lno + e.num_lines > same {
                // Move second half to a new record to be
                // processed by later chunks
                second_halves.push(e.split_at(same - e.s_lno));
                self.incref(e.suspect);
            }
            if ignore_diffs {
                let line_blames = &line_blames[(e.s_lno - tlno) as usize..];
                self.ignore_blame_entry(e, parent, &mut lists.kept, &mut ignored, line_blames);
            } else {
                lists.kept.push(e);
            }
        }
        // Note ignored is not sorted yet, and thus neither is dst.
        // That list must be sorted before we queue_blames().  We defer
        // sorting until after all diff hunks are processed, so that
        // guess_line_blames() can pick *any* line in the parent.  The
        // slight drawback is that we end up sorting all blame entries
        // passed to the parent, including those that are unrelated to
        // changes made by the ignored commit.
        lists.dst.extend(ignored);
        lists.prepend(second_halves);
    }

    /// We are looking at the origin 'target' and aiming to pass blame
    /// for the lines it is suspected to its parent.  Run diff to find
    /// which lines came from parent and pass blame for them.
    fn pass_blame_to_parent(&mut self, target: OriginId, parent: OriginId, ignore_diffs: bool) {
        if self.origins[target].suspects.is_empty() {
            return; // nothing remains for this target
        }

        let file_p = self.fill_origin_blob(parent, ignore_diffs);
        let file_o = self.fill_origin_blob(target, ignore_diffs);
        self.num_get_patch += 1;

        let Some(hunks) = diff_hunks(&file_p, &file_o, self.xdl_opts) else {
            die!(
                "unable to generate diff ({} -> {})",
                self.origins[parent].commit.object.oid,
                self.origins[target].commit.object.oid
            );
        };

        let mut lists = ChunkLists {
            parent,
            target,
            src: std::mem::take(&mut self.origins[target].suspects).into(),
            dst: Vec::new(),
            kept: Vec::new(),
        };
        let mut offset = 0;
        for [start_a, count_a, start_b, count_b] in hunks {
            if start_a - start_b != offset {
                die!("internal error in blame::blame_chunk_cb");
            }
            let same = start_b + count_b;
            self.blame_chunk(&mut lists, &Chunk { tlno: start_b, offset, same, parent_len: count_a, ignore_diffs });
            offset = start_a + count_a - same;
        }
        // The rest are the same as the parent
        let rest = Chunk { tlno: i32::MAX, offset, same: i32::MAX, parent_len: 0, ignore_diffs: false };
        self.blame_chunk(&mut lists, &rest);
        self.origins[target].suspects = lists.kept;
        if ignore_diffs {
            lists.dst.sort_by_key(|e| e.s_lno);
        }
        self.queue_blames(parent, lists.dst);
    }

    /// `blame_entry_score()`
    ///
    /// The lines in blame_entry after splitting blames many times can become
    /// very small and trivial, and at some point it becomes pointless to
    /// blame the parents.  E.g. "\t\t}\n\t}\n\n" appears everywhere in any
    /// ordinary C program, and it is not worth to say it was copied from
    /// totally unrelated file in the parent.
    ///
    /// Compute how trivial the lines in the blame_entry are.
    pub fn entry_score(&self, e: &mut BlameEntry) -> u32 {
        if e.score == 0 {
            let text = &self.final_buf[self.entry_text(e)];
            e.score = 1 + text.iter().filter(|c| isalnum(**c)).count() as u32;
        }
        e.score
    }

    /// Maintain best_so_far the best split so
    /// far, by comparing potential and best_so_far and copying potential into
    /// best_so_far as needed.  Returns whether it did.
    fn copy_split_if_better(&self, best_so_far: &mut Option<Split>, potential: Option<Split>) -> bool {
        let Some(mut potential) = potential else { return false };
        if let Some([_, Some(best), _]) = best_so_far
            && let Some(middle) = &mut potential[1]
            && self.entry_score(middle) < self.entry_score(best)
        {
            return false;
        }
        *best_so_far = Some(potential);
        true
    }

    /// Find the lines from parent that are the same as ent so that
    /// we can pass blames to it.  file_p has the blob contents for
    /// the parent.
    fn find_copy_in_blob(&self, ent: &BlameEntry, parent: OriginId, file_p: &[u8]) -> Option<Split> {
        // file_o is a part of final image we are annotating.
        // file_p partially may match that image.
        let file_o = &self.final_buf[self.entry_text(ent)];
        let Some(hunks) = diff_hunks(file_p, file_o, self.xdl_opts) else {
            die!("unable to generate diff ({})", self.origins[parent].commit.object.oid);
        };

        // We are looking at a part of the final image represented by
        // ent (tlno and same are offset by ent->s_lno).
        // tlno is where we are looking at in the final image.
        // up to (but not including) same match preimage.
        // plno is where we are looking at in the preimage.
        //
        // <-------------- final image ---------------------->
        //       <------ent------>
        //         ^tlno ^same
        //    <---------preimage----->
        //         ^plno
        //
        // All line numbers are 0-based.
        let (mut plno, mut tlno) = (0, 0);
        let mut split = None;
        let mut handle_split = |tlno: i32, plno: i32, same: i32| {
            if tlno < ent.num_lines && tlno < same {
                let potential = Self::split_overlap(ent, tlno + ent.s_lno, plno, same + ent.s_lno, parent);
                self.copy_split_if_better(&mut split, potential);
            }
        };
        for [start_a, count_a, start_b, count_b] in hunks {
            handle_split(tlno, plno, start_b);
            plno = start_a + count_a;
            tlno = start_b + count_b;
        }
        // remainder, if any, all match the preimage
        handle_split(tlno, plno, ent.num_lines);
        split
    }

    /// Move all blame entries from list source that have a score smaller
    /// than score_min to the end of list small.
    fn filter_small(&self, small: &mut Vec<BlameEntry>, source: &mut Vec<BlameEntry>, score_min: u32) {
        source.retain_mut(|e| {
            let is_small = self.entry_score(e) <= score_min;
            if is_small {
                small.push(*e);
            }
            !is_small
        });
    }

    /// See if lines currently target is suspected for can be attributed to
    /// parent.
    fn find_move_in_parent(&mut self, lists: &mut PassLists, target: OriginId, parent: OriginId) {
        let mut unblamed = std::mem::take(&mut self.origins[target].suspects);
        if unblamed.is_empty() {
            return; // nothing remains for this target
        }

        let file_p = self.fill_origin_blob(parent, false);

        // At each iteration, unblamed has a list of
        // entries that have not yet been tested for blame.  leftover
        // contains the list of entries that have been tested
        // without being assignable to the parent.
        let mut leftover = Vec::new();
        let mut small = Vec::new();
        while !unblamed.is_empty() {
            for e in std::mem::take(&mut unblamed) {
                let mut split = self.find_copy_in_blob(&e, parent, &file_p);
                self.assign_split(&mut lists.blamed, &mut unblamed, &mut leftover, &mut split, e, self.move_score);
            }
            self.filter_small(&mut small, &mut unblamed, self.move_score);
        }
        lists.toosmall.splice(..0, small);
        self.origins[target].suspects = leftover;
    }

    /// Splits the entry if the part to be blamed on the parent is worth it.
    fn assign_split(
        &mut self,
        blamed: &mut Vec<BlameEntry>,
        unblamed: &mut Vec<BlameEntry>,
        leftover: &mut Vec<BlameEntry>,
        split: &mut Option<Split>,
        e: BlameEntry,
        min_score: u32,
    ) {
        if let Some(split) = split
            && let Some(middle) = &mut split[1]
            && min_score < self.entry_score(middle)
        {
            self.split_blame(blamed, unblamed, split, &e);
        } else {
            leftover.push(e);
        }
    }

    /// For lines target is suspected for, see if we can find code movement
    /// across file boundary from the parent commit.  porigin is the path
    /// in the parent we already tried.
    fn find_copy_in_parent(
        &mut self,
        lists: &mut PassLists,
        target: OriginId,
        parent: CommitRef,
        porigin: Option<OriginId>,
        opt: u32,
    ) {
        let mut unblamed = std::mem::take(&mut self.origins[target].suspects);
        if unblamed.is_empty() {
            return; // nothing remains for this target
        }

        let mut diff_opts = diff_options(self.repo);
        diff_setup_done(&mut diff_opts);

        // Try "find copies harder" on new path if requested;
        // we do not want to use diffcore_rename() actually to
        // match things up; find_copies_harder is set only to
        // force diff_tree_oid() to feed all filepairs to diff_queue,
        // and this code needs to be after diff_setup_done(), which
        // usually makes find-copies-harder imply copy detection.
        let porigin_path = porigin.map(|p| self.origins[p].path.clone());
        if opt & PICKAXE_BLAME_COPY_HARDEST != 0
            || opt & PICKAXE_BLAME_COPY_HARDER != 0 && porigin_path.as_ref() != Some(&self.origins[target].path)
        {
            diff_opts.flags.find_copies_harder = true;
        }

        diff_with_parent(parent, self.origins[target].commit, &mut diff_opts);

        if !diff_opts.flags.find_copies_harder {
            diffcore_std(&mut diff_opts);
        }

        let mut leftover = Vec::new();
        let mut small = Vec::new();
        while !unblamed.is_empty() {
            let mut blame_list: Vec<(BlameEntry, Option<Split>)> =
                std::mem::take(&mut unblamed).into_iter().map(|e| (e, None)).collect();

            for p in &diff_opts.queue {
                // does not exist in parent, a git link, or
                // find_move already dealt with this path
                let path = p.one.path();
                if !p.one.valid() || s_isgitlink(p.one.mode.get()) || porigin_path.as_ref() == Some(&path) {
                    continue;
                }

                let norigin = self.parent_origin(parent, &path, p.one.oid.get(), p.one.mode.get());
                let file_p = self.fill_origin_blob(norigin, false);

                for (ent, split) in &mut blame_list {
                    let previous = blamed_origin(split);
                    let potential = self.find_copy_in_blob(ent, norigin, &file_p);
                    if self.copy_split_if_better(split, potential) {
                        self.incref(norigin);
                        if let Some(previous) = previous {
                            self.origin_decref(previous);
                        }
                    }
                }
                self.origin_decref(norigin);
            }

            for (ent, mut split) in blame_list {
                self.assign_split(&mut lists.blamed, &mut unblamed, &mut leftover, &mut split, ent, self.copy_score);
                if let Some(norigin) = blamed_origin(&split) {
                    self.origin_decref(norigin);
                }
            }
            self.filter_small(&mut small, &mut unblamed, self.copy_score);
        }
        lists.toosmall.splice(..0, small);
        self.origins[target].suspects = leftover;
        diff_flush(&mut diff_opts);
    }

    /// The blobs of origin and porigin exactly match, so everything
    /// origin is suspected for can be blamed on the parent.
    fn pass_whole_blame(&mut self, origin: OriginId, porigin: OriginId) {
        if self.origins[porigin].file.is_none() {
            // Steal its file
            self.origins[porigin].file = self.origins[origin].file.take();
        }
        let mut suspects = std::mem::take(&mut self.origins[origin].suspects);
        for e in &mut suspects {
            self.incref(porigin);
            self.origin_decref(e.suspect);
            e.suspect = porigin;
        }
        self.queue_blames(porigin, suspects);
    }

    /// We pass blame from the current commit to its parents.  We keep saying
    /// "parent" (and "porigin"), but what we mean is to find scapegoat to
    /// exonerate ourselves.
    fn scapegoats(&self, commit: CommitRef) -> Vec<CommitRef> {
        if self.reverse {
            let children = self.revs.children.as_ref().and_then(|children| children.get(&commit));
            return list_iter(children.copied().flatten()).collect();
        }
        if self.revs.first_parent_only
            && let Some(first) = commit.parents()
        {
            list_free(first.next.take());
        }
        list_iter(commit.parents()).collect()
    }

    /// Distribute collected unsorted blames to the respected sorted lists
    /// in the various origins.
    fn distribute_blame(&mut self, mut blamed: Vec<BlameEntry>) {
        // to allow for collating suspects, we sort according to the
        // respective origin as the primary sorting criterion.
        // The actual relation is pretty unimportant as long as it
        // establishes a total order.
        blamed.sort_by_key(|e| (e.suspect, e.s_lno));
        for suspects in blamed.chunk_by(|a, b| a.suspect == b.suspect) {
            self.queue_blames(suspects[0].suspect, suspects.to_vec());
        }
    }

    fn pass_blame(&mut self, origin: OriginId, opt: u32) {
        let mut lists = PassLists::default();
        self.find_scapegoats(&mut lists, origin, opt);

        self.distribute_blame(lists.blamed);
        // prepend toosmall to origin->suspects
        //
        // There is no point in sorting: this ends up on a big
        // unsorted list in the caller anyway.
        self.origins[origin].suspects.splice(..0, lists.toosmall);
        for porigin in lists.scapegoats.into_iter().flatten() {
            if self.origins[porigin].suspects.is_empty() {
                self.drop_origin_blob(porigin);
            }
            self.origin_decref(porigin);
        }
        self.drop_origin_blob(origin);
    }

    /// `pass_blame()` without the distribution of the results. Returns as soon as
    /// nothing remains for the origin.
    fn find_scapegoats(&mut self, lists: &mut PassLists, origin: OriginId, opt: u32) {
        let commit = self.origins[origin].commit;
        let parents = self.scapegoats(commit);
        if parents.is_empty() {
            return;
        }
        lists.scapegoats.resize(parents.len(), None);

        // The first pass looks for unrenamed path to optimize for
        // common cases, then we look for renames in the second pass.
        for find in [Self::find_origin, Self::find_rename].into_iter().take(2 - usize::from(self.no_whole_file_rename))
        {
            for (i, &p) in parents.iter().enumerate() {
                if lists.scapegoats[i].is_some() || p.parse(the_repository()) != 0 {
                    continue;
                }
                let Some(porigin) = find(self, p, origin) else { continue };
                let blob_oid = self.origins[porigin].blob_oid;
                if blob_oid == self.origins[origin].blob_oid {
                    self.pass_whole_blame(origin, porigin);
                    self.origin_decref(porigin);
                    return;
                }
                if lists.scapegoats[..i].iter().flatten().any(|&other| self.origins[other].blob_oid == blob_oid) {
                    self.origin_decref(porigin);
                } else {
                    lists.scapegoats[i] = Some(porigin);
                }
            }
        }

        let scapegoats = lists.scapegoats.clone();
        let nothing_remains = |sb: &Self| sb.origins[origin].suspects.is_empty();

        self.num_commits += 1;
        for &porigin in scapegoats.iter().flatten() {
            if self.origins[origin].previous.is_none() {
                self.origins[origin].previous = Some(self.incref(porigin));
            }
            self.pass_blame_to_parent(origin, porigin, false);
            if nothing_remains(self) {
                return;
            }
        }

        // Pass remaining suspects for ignored commits to their parents.
        if self.ignore_list.contains(&commit.object.oid) {
            for &porigin in scapegoats.iter().flatten() {
                self.pass_blame_to_parent(origin, porigin, true);
                // Preemptively drop porigin so we can refresh the
                // fingerprints if we use the parent again, which can
                // occur if you ignore back-to-back commits.
                self.drop_origin_blob(porigin);
                if nothing_remains(self) {
                    return;
                }
            }
        }

        // Optionally find moves in parents' files.
        if opt & PICKAXE_BLAME_MOVE != 0 {
            self.set_small_aside(lists, origin, self.move_score);
            for &porigin in scapegoats.iter().flatten() {
                if nothing_remains(self) {
                    break;
                }
                self.find_move_in_parent(lists, origin, porigin);
            }
        }

        // Optionally find copies from parents' files.
        if opt & PICKAXE_BLAME_COPY != 0 {
            if self.copy_score > self.move_score {
                self.set_small_aside(lists, origin, self.copy_score);
            } else if self.copy_score < self.move_score {
                let suspects = std::mem::take(&mut self.origins[origin].suspects);
                self.origins[origin].suspects = blame_merge(suspects, std::mem::take(&mut lists.toosmall));
                self.set_small_aside(lists, origin, self.copy_score);
            }

            for (&parent, &porigin) in parents.iter().zip(&scapegoats) {
                if nothing_remains(self) {
                    return;
                }
                self.find_copy_in_parent(lists, origin, parent, porigin, opt);
            }
        }
    }

    /// Moves the insignificant suspects of an origin to the list of them.
    fn set_small_aside(&mut self, lists: &mut PassLists, origin: OriginId, score_min: u32) {
        let mut suspects = std::mem::take(&mut self.origins[origin].suspects);
        let mut small = Vec::new();
        self.filter_small(&mut small, &mut suspects, score_min);
        lists.toosmall.splice(..0, small);
        self.origins[origin].suspects = suspects;
    }

    /// `assign_blame()`: the main loop -- while we have blobs with lines whose true
    /// origin is still unknown, pick one blob, and allow its lines to pass blames
    /// to its parents.
    pub fn assign_blame(&mut self, opt: u32, found_guilty_entry: &mut dyn FnMut(&BlameScoreboard, &BlameEntry)) {
        while let Some(commit) = self.commits.get() {
            // find suspects to break down
            while let Some(&suspect) =
                self.blame_suspects(commit).iter().find(|&&o| !self.origins[o].suspects.is_empty())
            {
                // We will use this suspect later in the loop,
                // so hold onto it in the meantime.
                self.incref(suspect);
                commit.parse(the_repository());
                if self.reverse
                    || !commit.object.has(UNINTERESTING)
                        && !(self.revs.max_age != TIME_MAX && commit.date() < self.revs.max_age)
                {
                    self.pass_blame(suspect, opt);
                } else {
                    commit.object.set_flags(UNINTERESTING);
                    if commit.object.parsed() {
                        mark_parents_uninteresting(self.revs.exclude_first_parent_only, commit);
                    }
                }
                // treat root commit as boundary
                if commit.parents().is_none() && !self.show_root {
                    commit.object.set_flags(UNINTERESTING);
                }

                // Take responsibility for the remaining entries
                let entries = std::mem::take(&mut self.origins[suspect].suspects);
                if !entries.is_empty() {
                    self.origins[suspect].guilty = true;
                    for ent in &entries {
                        found_guilty_entry(self, ent);
                    }
                    self.ent.extend(entries);
                }
                self.origin_decref(suspect);
            }
        }
    }

    fn find_single_final(&self) -> Option<(CommitRef, Vec<u8>)> {
        let mut found: Option<(CommitRef, Vec<u8>)> = None;
        for entry in self.revs.pending.iter().filter(|entry| !entry.item.has(UNINTERESTING)) {
            let name = entry.name.as_deref().unwrap_or_default();
            let Some(commit) = deref_tag(self.repo, Some(entry.item), None).and_then(|obj| obj.as_commit()) else {
                die!("Non commit {}?", b(name));
            };
            if let Some((_, other)) = &found {
                die!("More than one commit to dig from {} and {}?", b(name), b(other));
            }
            found = Some((commit, name.to_vec()));
        }
        found
    }

    /// DWIM "git blame --reverse ONE -- PATH" as
    /// "git blame --reverse ONE..HEAD -- PATH" but only do so
    /// when it makes sense.
    fn dwim_reverse_initial(&mut self) -> Option<(CommitRef, Vec<u8>)> {
        let [entry] = &self.revs.pending[..] else { return None };
        let name = entry.name.clone().unwrap_or_default();

        // Is that sole rev a committish?
        let commit = deref_tag(self.repo, Some(entry.item), None)?.as_commit()?;

        // Do we have HEAD?
        let head = get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING).ok()?;
        let head_commit = lookup_commit_reference_gently(self.repo, &head.oid, true)?;

        // Turn "ONE" into "ONE..HEAD" then
        commit.object.set_flags(UNINTERESTING);
        self.revs.add_pending_object(Some(head_commit.obj()), b"HEAD");
        Some((commit, name))
    }

    fn find_single_initial(&mut self) -> (CommitRef, Vec<u8>) {
        // There must be one and only one negative commit, and it must be
        // the boundary.
        let mut found: Option<(CommitRef, Vec<u8>)> = None;
        for entry in self.revs.pending.iter().filter(|entry| entry.item.has(UNINTERESTING)) {
            let name = entry.name.as_deref().unwrap_or_default();
            let Some(commit) = deref_tag(self.repo, Some(entry.item), None).and_then(|obj| obj.as_commit()) else {
                die!("Non commit {}?", b(name));
            };
            if let Some((_, other)) = &found {
                die!("More than one commit to dig up from, {} and {}?", b(name), b(other));
            }
            found = Some((commit, name.to_vec()));
        }
        found.or_else(|| self.dwim_reverse_initial()).unwrap_or_else(|| die!("No commit to dig up from?"))
    }

    /// `setup_scoreboard()`: returns the origin that all lines are suspected to
    /// come from.
    pub fn setup(&mut self) -> OriginId {
        if self.reverse && self.contents_from.is_some() {
            die!("--contents and --reverse do not blend well.");
        }

        let found = if self.reverse {
            self.commits =
                PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_commit_date(*a, *b).reverse());
            Some(self.find_single_initial())
        } else {
            self.commits = PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_commit_date(*a, *b));
            self.find_single_final()
        };
        let (mut final_commit, final_commit_name) = found.unzip();

        if self.reverse && self.revs.first_parent_only {
            self.revs.children = None;
        }

        if self.contents_from.is_some() || final_commit.is_none() {
            // Build a fake commit at the top of the history, when
            // (1) "git blame [^A] --path", i.e. with no positive end
            //     of the history range, in which case we build such
            //     a fake commit on top of the HEAD to blame in-tree
            //     modifications.
            // (2) "git blame --contents=file [A] -- path", with or
            //     without positive end of the history range but with
            //     --contents, in which case we pretend that there is
            //     a fake commit on top of the positive end (defaulting to
            //     HEAD) that has the given contents in the path.
            let parent_oid = match final_commit {
                Some(commit) => commit.object.oid,
                None => match get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING) {
                    Ok(head) => head.oid,
                    Err(_) => die!("no such ref: HEAD"),
                },
            };

            if self.contents_from.is_none() {
                setup_work_tree(the_repository());
            }

            let fake = self.fake_working_tree_commit(&parent_oid);
            self.revs.add_pending_object(Some(fake.obj()), b":");
            final_commit = Some(fake);
        }
        let final_commit = final_commit.expect("made if there was none");
        self.final_commit = Some(final_commit);

        let latest_commit = (self.reverse && self.revs.first_parent_only).then(|| match self.find_single_final() {
            Some((commit, _)) => commit,
            None => die!("--reverse and --first-parent together require specified latest commit"),
        });

        // If we have bottom, this will mark the ancestors of the
        // bottom commits we would reach while traversing as
        // uninteresting.
        if !self.revs.prepare_walk() {
            die!("revision walk setup failed");
        }

        if let Some(mut c) = latest_commit {
            let mut children = HashMap::new();
            while c != final_commit
                && let Some(parent) = c.parents()
            {
                let parent = parent.item.get();
                if children.insert(parent, list_from([c])).is_some() {
                    BUG!("not unique item in first-parent chain");
                }
                c = parent;
            }
            self.revs.children = Some(children);

            if c != final_commit {
                die!("--reverse --first-parent together require range along first-parent chain");
            }
        }

        let o;
        if final_commit.object.oid.is_null() {
            o = self.blame_suspects(final_commit)[0];
            self.final_buf = self.origins[o].file.clone().expect("a fake commit has contents");
        } else {
            let path = self.path.clone();
            o = self.get_origin(final_commit, &path);
            if !self.fill_blob_and_mode(o) {
                die!("no such path {} in {}", b(&path), b(&final_commit_name.unwrap_or_default()));
            }
            let (mode, blob_oid) = (self.origins[o].mode, self.origins[o].blob_oid);
            self.final_buf = self
                .read_blob(&path, mode, &blob_oid)
                .unwrap_or_else(|| die!("cannot read blob {} for path {}", blob_oid, b(&path)));
        }
        self.num_read_blob += 1;
        self.lineno = find_line_starts(&self.final_buf);
        self.num_lines = self.lineno.len() as i32 - 1;
        o
    }

    /// Suspects an origin of a sorted list of line ranges in the final image.
    pub fn suspect_ranges(&mut self, o: OriginId, ranges: impl IntoIterator<Item = (i32, i32)>) {
        for (start, end) in ranges {
            // `blame_entry_prepend()`
            let suspect = self.incref(o);
            self.origins[o].suspects.push(BlameEntry {
                lno: start,
                num_lines: end - start,
                suspect,
                s_lno: start,
                score: 0,
                ignored: false,
                unblamable: false,
            });
        }
        let commit = self.origins[o].commit;
        self.commits.put(commit);
        self.origin_decref(o);
    }

    /// `setup_blame_bloom_data()`
    pub fn setup_bloom_data(&mut self) {
        let Some(settings) = get_bloom_filter_settings(self.repo) else { return };
        let mut bd = BlameBloomData { settings, keys: Vec::new(), count_queries: 0, count_no: 0 };
        bd.add_key(&self.path);
        self.bloom_data = Some(bd);
    }

    /// `cleanup_scoreboard()`
    pub fn cleanup(&mut self) {
        if let Some(bd) = self.bloom_data.take() {
            trace2::data_intmax("blame", Some(self.repo), "bloom/queries", bd.count_queries);
            trace2::data_intmax("blame", Some(self.repo), "bloom/response-no", bd.count_no);
        }
    }
}
