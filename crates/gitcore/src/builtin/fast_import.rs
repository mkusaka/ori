//! `git fast-import`. Ported from builtin/fast-import.c.
//!
//! The process works on one leaked [`FastImport`], which holds what are static
//! variables upstream: dying writes a crash report and the pack from any place.
//! Hence no field may be borrowed mutably where something can die, except for
//! the pack while it is being written.

use crate::abspath::{is_absolute_path, prefix_filename};
use crate::builtin::fast_export::MarkLine;
use crate::commit::{add_header_signature, find_commit_subject, lookup_commit_reference_gently, verify_commit_buffer};
use crate::commit_reach::repo_in_merge_bases;
use crate::config::{git_die_config, repo_config};
use crate::cstdlib::c_str;
use crate::csum_file::{Hashfile, HashfileCheckpoint};
use crate::date::{DateModeType, datestamp, parse_date, show_date, time_now};
use crate::diff_delta::diff_delta;
use crate::environment::{FSYNC_COMPONENT_PACK, fspatheq, git_default_config};
use crate::git_zlib::{GitZstream, Z_BUF_ERROR, Z_FINISH, Z_OK, Z_STREAM_END, deflate_buffer};
use crate::gpg_interface::{
    PayloadType, SIGN_BUFFER_USE_DEFAULT_KEY, SignMode, SignatureCheck, parse_sign_mode, parse_signed_buffer,
    sign_buffer, valid_signature_format,
};
use crate::hash::{HashCtx, ObjectId};
use crate::hex::{get_oid_hex, get_oid_hex_any};
use crate::lockfile::LockFile;
use crate::object::{ObjectType, S_IFDIR, S_IFGITLINK, S_IFLNK, S_IFREG, parse_mode, s_isdir, s_isgitlink};
use crate::object_file::{finalize_object_file, format_object_header};
use crate::object_name::repo_get_oid;
use crate::oidmap::OidMap;
use crate::oidset::KhOidMap;
use crate::pack_write::{
    MAX_PACK_OBJECT_HEADER, PackIdxEntry, PackIdxOption, encode_in_pack_object_header, encode_ofs_delta,
    fixup_pack_header_footer, write_idx_file, write_pack_header,
};
use crate::packfile::{PackedGit, clear_delta_base_cache, odb_pack_name, pack_report, repo_packs};
use crate::packfile_list::packfile_list_find_oid;
use crate::parse::{git_parse_ulong, strtoumax};
use crate::parse_options::*;
use crate::path::{repo_git_path, safe_create_file_with_leading_directories, safe_create_leading_directories};
use crate::qsort::qsort_by;
use crate::quote::{quote_c_style, unquote_c_style};
use crate::read_cache::verify_path;
use crate::refs::{REFNAME_ALLOW_ONELEVEL, RefValue, check_refname_format, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, run_command};
use crate::stdio::{Stream, exit, stdin, stdout};
use crate::strbuf;
use crate::string_list::StringList;
use crate::tree::base_name_compare;
use crate::usage::{b, die_message_builtin, errno, set_c_format, set_die_routine, set_errno};
use crate::wrapper::{close, fopen_read, fopen_write, unlink_or_warn, write_in_full, writev_in_full, xfopen_write};
use crate::write_or_die::write_or_die;
use std::cell::{Cell, OnceCell, RefCell, RefMut};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const FAST_IMPORT_USAGE: &[&str] = &["git fast-import [<options>]"];

const MAX_PACK_ID: u32 = (1 << 16) - 1;
const MAX_DEPTH: u64 = (1 << 13) - 1;

/// We abuse the setuid bit on directories to mean "do not delta".
const NO_DELTA: u16 = 0o4000;

const OBJECT_ENTRY_ALLOC: usize = 5000;
const TREE_ENTRY_ALLOC: usize = 1000;
const BRANCH_TABLE_SZ: usize = 1039;
const CMD_SAVE: usize = 100;
const MARKS_PER_SET: usize = 1024;

/// `struct object_entry`: referred to by its number.
#[derive(Clone, Copy)]
struct ObjectEntry {
    idx: PackIdxEntry,
    ty: ObjectType,
    pack_id: u32,
    depth: u32,
}

type ObjectNr = u32;

/// `struct mark_set`: `sets` are used if the shift is not zero, else `marked`.
struct MarkSet<T> {
    sets: Vec<Option<Box<MarkSet<T>>>>,
    marked: Vec<Option<T>>,
    shift: u32,
}

impl<T: Copy> MarkSet<T> {
    fn new(shift: u32) -> MarkSet<T> {
        let (sets, marked) = if shift == 0 { (0, MARKS_PER_SET) } else { (MARKS_PER_SET, 0) };
        MarkSet { sets: std::iter::repeat_with(|| None).take(sets).collect(), marked: vec![None; marked], shift }
    }

    /// `insert_mark()`: whether the mark is new.
    fn insert(&mut self, mut idnum: u64, object: T) -> bool {
        while idnum >> self.shift >= MARKS_PER_SET as u64 {
            let old = std::mem::replace(self, MarkSet::new(self.shift + 10));
            self.sets[0] = Some(Box::new(old));
        }
        let mut s = self;
        while s.shift != 0 {
            let i = idnum >> s.shift;
            idnum -= i << s.shift;
            let shift = s.shift - 10;
            s = s.sets[i as usize].get_or_insert_with(|| Box::new(MarkSet::new(shift)));
        }
        s.marked[idnum as usize].replace(object).is_none()
    }

    fn find(&self, mut idnum: u64) -> Option<T> {
        if idnum >> self.shift >= MARKS_PER_SET as u64 {
            return None;
        }
        let mut s = self;
        while s.shift != 0 {
            let i = idnum >> s.shift;
            idnum -= i << s.shift;
            s = s.sets[i as usize].as_ref()?;
        }
        s.marked[idnum as usize]
    }

    /// `find_mark()`
    fn find_or_die(&self, idnum: u64) -> T {
        self.find(idnum).unwrap_or_else(|| die!("mark :{} not declared", idnum))
    }

    /// `for_each_mark()`
    fn for_each(&self, base: u64, callback: &mut dyn FnMut(u64, T)) {
        for (k, set) in (0..).zip(&self.sets) {
            if let Some(set) = set {
                set.for_each(base + (k << self.shift), callback);
            }
        }
        for (k, object) in (0..).zip(&self.marked) {
            if let Some(object) = object {
                callback(base + k, *object);
            }
        }
    }
}

/// `struct last_object`
struct LastObject {
    data: RefCell<Vec<u8>>,
    offset: Cell<i64>,
    depth: Cell<u32>,
    /// The caller does not need the data afterwards.
    no_swap: bool,
}

impl LastObject {
    fn new(no_swap: bool) -> LastObject {
        LastObject { data: RefCell::default(), offset: Cell::new(0), depth: Cell::new(0), no_swap }
    }

    fn reset(&self) {
        *self.data.borrow_mut() = Vec::new();
        self.offset.set(0);
        self.depth.set(0);
    }
}

/// `struct tree_entry`. Version 0 is what the last commit has, version 1 the
/// one in preparation; the name of the latter is null if it has to be computed.
struct TreeEntry {
    tree: RefCell<Option<Rc<TreeContent>>>,
    name: Rc<[u8]>,
    mode: [Cell<u16>; 2],
    oid: [Cell<ObjectId>; 2],
}

/// `struct tree_content`
struct TreeContent {
    delta_depth: Cell<u32>,
    entries: RefCell<Vec<Rc<TreeEntry>>>,
}

thread_local! {
    /// The number of tree entries that exist, and its maximum.
    static TREE_ENTRIES: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

impl TreeEntry {
    /// `new_tree_entry()`: without a mode and object names.
    fn new(name: Rc<[u8]>, null_oid: ObjectId) -> TreeEntry {
        let (live, max) = TREE_ENTRIES.get();
        TREE_ENTRIES.set((live + 1, max.max(live + 1)));
        TreeEntry {
            tree: RefCell::new(None),
            name,
            mode: [Cell::new(0), Cell::new(0)],
            oid: [Cell::new(null_oid), Cell::new(null_oid)],
        }
    }

    fn content(&self) -> Option<Rc<TreeContent>> {
        self.tree.borrow().clone()
    }

    fn set_content(&self, tree: Option<Rc<TreeContent>>) {
        let old = self.tree.replace(tree);
        drop(old);
    }

    fn is_dir(&self, version: usize) -> bool {
        s_isdir(self.mode[version].get().into())
    }

    fn clear_oid(&self, version: usize) {
        let null_oid = self.oid[version].get().algo().null_oid();
        self.oid[version].set(null_oid);
    }

    /// Takes over everything but the name and the tree.
    fn copy_versions(&self, from: &TreeEntry) {
        for v in 0..2 {
            self.mode[v].set(from.mode[v].get());
            self.oid[v].set(from.oid[v].get());
        }
    }

    /// The tree below, if it differs from what version 1 names.
    fn dup_modified_tree(&self) -> Option<Rc<TreeContent>> {
        if self.oid[1].get().is_null() { self.content().map(|tree| tree.dup()) } else { None }
    }
}

impl Drop for TreeEntry {
    fn drop(&mut self) {
        let _ = TREE_ENTRIES.try_with(|n| n.set((n.get().0 - 1, n.get().1)));
    }
}

impl TreeContent {
    /// `new_tree_content()`
    fn new() -> Rc<TreeContent> {
        Rc::new(TreeContent { delta_depth: Cell::new(0), entries: RefCell::default() })
    }

    /// `dup_tree_content()`
    fn dup(&self) -> Rc<TreeContent> {
        let dup_entry = |a: &Rc<TreeEntry>| {
            let b = TreeEntry::new(a.name.clone(), a.oid[0].get());
            b.copy_versions(a);
            b.set_content(a.dup_modified_tree());
            Rc::new(b)
        };
        Rc::new(TreeContent {
            delta_depth: self.delta_depth.clone(),
            entries: RefCell::new(self.entries.borrow().iter().map(dup_entry).collect()),
        })
    }

    /// The entry of a path component.
    fn lookup(&self, name: &[u8]) -> Option<Rc<TreeEntry>> {
        self.entries.borrow().iter().find(|e| e.name.len() == name.len() && fspatheq(name, &e.name)).cloned()
    }

    fn get(&self, i: usize) -> Option<Rc<TreeEntry>> {
        self.entries.borrow().get(i).cloned()
    }

    /// `mktree()`: the tree object for a version. Sorts the entries.
    fn mktree(&self, v: usize) -> Vec<u8> {
        let mut entries = self.entries.borrow_mut();
        qsort_by(&mut entries, |a, b| {
            base_name_compare(&a.name, a.mode[v].get().into(), &b.name, b.mode[v].get().into())
        });
        let mut out = Vec::with_capacity(entries.iter().map(|e| e.name.len() + 34).sum());
        for e in entries.iter().filter(|e| e.mode[v].get() != 0) {
            addf!(out, "{:o} {}\0", e.mode[v].get() & !NO_DELTA, b(&e.name));
            out.extend_from_slice(e.oid[v].get().raw());
        }
        out
    }
}

/// Splits off the first component of a path. The rest is `None` if there is no
/// slash.
fn split_path(p: &[u8]) -> (&[u8], Option<&[u8]>) {
    match p.iter().position(|&c| c == b'/') {
        Some(i) => (&p[..i], Some(&p[i + 1..])),
        None => (p, None),
    }
}

/// `struct branch`; branches live until exit.
struct Branch {
    name: Vec<u8>,
    branch_tree: TreeEntry,
    last_commit: Cell<u64>,
    num_notes: Cell<u64>,
    active: Cell<bool>,
    delete: Cell<bool>,
    pack_id: Cell<u32>,
    oid: Cell<ObjectId>,
}

impl Branch {
    fn new(name: &[u8], null_oid: ObjectId) -> Branch {
        Branch {
            name: name.to_vec(),
            branch_tree: TreeEntry::new(Rc::default(), null_oid),
            last_commit: Cell::new(0),
            num_notes: Cell::new(0),
            active: Cell::new(false),
            delete: Cell::new(false),
            pack_id: Cell::new(MAX_PACK_ID),
            oid: Cell::new(null_oid),
        }
    }
}

/// `struct tag`
struct Tag {
    name: Vec<u8>,
    pack_id: Cell<u32>,
    oid: Cell<ObjectId>,
}

/// `whenspec_type`
#[derive(Clone, Copy)]
enum WhenspecType {
    Raw,
    RawPermissive,
    Rfc2822,
    Now,
}

/// `struct signature_data`; the format is not needed after validating it.
struct SignatureData {
    hash_algo: Vec<u8>,
    data: Vec<u8>,
}

type Counts = [Cell<u64>; 8];

fn count(counts: &Counts, ty: ObjectType) {
    let n = &counts[ty as usize];
    n.set(n.get() + 1);
}

/// The static variables of upstream's file and `struct fast_import_state`.
struct FastImport {
    r: &'static Repository,
    null_oid: ObjectId,

    // Configured limits on output
    max_depth: Cell<u64>,
    max_packsize: Cell<u64>,
    unpack_limit: Cell<i32>,
    force_update: Cell<bool>,

    // Stats and misc. counters
    alloc_count: Cell<usize>,
    marks_set_count: Cell<u64>,
    object_count_by_type: Counts,
    duplicate_count_by_type: Counts,
    delta_count_by_type: Counts,
    delta_count_attempts_by_type: Counts,
    object_count: Cell<u32>,
    branch_count: Cell<u64>,
    branch_load_count: Cell<u64>,
    failure: Cell<bool>,
    pack_edges: RefCell<Option<Stream>>,
    show_stats: Cell<bool>,
    quiet: Cell<bool>,
    signed_tag_mode: Cell<SignMode>,
    signed_commit_mode: Cell<SignMode>,
    signed_commit_keyid: RefCell<Option<Vec<u8>>>,
    signed_tag_keyid: RefCell<Option<Vec<u8>>>,

    /// The bytes that are allocated for the life of the process.
    pool_alloc: Cell<usize>,
    atom_table: RefCell<HashSet<Rc<[u8]>>>,

    // The .pack file being generated
    pack_idx_opts: RefCell<PackIdxOption>,
    pack_id: Cell<u32>,
    pack_file: RefCell<Option<Hashfile>>,
    pack_data: Cell<Option<&'static PackedGit>>,
    all_packs: RefCell<Vec<&'static PackedGit>>,
    pack_size: Cell<i64>,

    /// Objects we've written, in blocks.
    blocks: RefCell<Vec<Vec<ObjectEntry>>>,
    object_table: RefCell<OidMap<ObjectNr>>,
    marks: RefCell<MarkSet<ObjectNr>>,
    export_marks_file: RefCell<Option<Vec<u8>>>,
    import_marks_file: RefCell<Option<Vec<u8>>>,
    import_marks_file_from_stream: Cell<bool>,
    import_marks_file_ignore_missing: Cell<bool>,
    import_marks_file_done: Cell<bool>,
    relative_marks_paths: Cell<bool>,

    last_blob: LastObject,

    // Branch data
    max_active_branches: Cell<u64>,
    /// The last one of a bucket is the newest, which comes first.
    branch_table: RefCell<Vec<Vec<&'static Branch>>>,
    /// The one that was loaded last comes first.
    active_branches: RefCell<Vec<&'static Branch>>,
    tags: RefCell<Vec<Rc<Tag>>>,

    // Input stream parsing
    whenspec: Cell<WhenspecType>,
    command_buf: RefCell<Rc<Vec<u8>>>,
    unread_command_buf: Cell<bool>,
    stdin_eof: Cell<bool>,
    cmd_hist: RefCell<VecDeque<Rc<Vec<u8>>>>,
    next_mark: Cell<u64>,
    require_explicit_termination: Cell<bool>,

    // Submodule marks
    sub_marks_from: RefCell<StringList<MarkSet<ObjectId>>>,
    sub_marks_to: RefCell<StringList<MarkSet<ObjectId>>>,
    sub_oid_map: RefCell<KhOidMap<ObjectId>>,

    /// Where to write output of cat-blob commands
    cat_blob_fd: Cell<i32>,

    zombie: Cell<bool>,
    running: Cell<bool>,

    args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    seen_data_command: Cell<bool>,
    allow_unsafe_features: Cell<bool>,
    options: OnceCell<Vec<Opt<'static>>>,
}

thread_local! {
    static STATE: Cell<Option<&'static FastImport>> = const { Cell::new(None) };
}

static CHECKPOINT_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn checkpoint_signal(_signo: libc::c_int) {
    CHECKPOINT_REQUESTED.store(true, Relaxed);
}

fn set_checkpoint_signal() {
    // SAFETY: the zeroed sigaction is completed before use, and the handler
    // only stores to an atomic.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = checkpoint_signal as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGUSR1, &sa, std::ptr::null_mut());
    }
}

fn die_nicely(msg: &[u8]) -> ! {
    die_message_builtin(msg);
    if let Some(s) = STATE.get()
        && !s.zombie.replace(true)
    {
        s.write_crash_report(&msg[..msg.len().min(2 * libc::PATH_MAX as usize - 1)]);
        s.end_packfile();
        s.unkeep_all_packs();
        s.dump_marks();
    }
    exit(128)
}

fn hc_str(s: &[u8]) -> usize {
    s.iter().fold(0u32, |r, &c| r.wrapping_mul(31).wrapping_add(c as libc::c_char as u32)) as usize
}

/// `strcspn(s, "<>")`
fn until_angle(s: &[u8]) -> usize {
    s.iter().position(|c| matches!(c, b'<' | b'>')).unwrap_or(s.len())
}

fn skip_optional_lf() {
    let mut input = stdin();
    if let Some(c) = input.getc()
        && c != b'\n'
    {
        input.ungetc(c);
    }
}

fn convert_num_notes_to_fanout(mut num_notes: u64) -> u8 {
    let mut fanout = 0;
    while num_notes >> 8 != 0 {
        num_notes >>= 8;
        fanout += 1;
    }
    fanout
}

fn construct_path_with_fanout(hex: &[u8], fanout: u8) -> Vec<u8> {
    let fanout = usize::from(fanout);
    if fanout >= hex.len() / 2 {
        die!("too large fanout ({})", fanout);
    }
    let mut path = Vec::with_capacity(hex.len() + fanout);
    for pair in hex[..2 * fanout].chunks(2) {
        path.extend_from_slice(pair);
        path.push(b'/');
    }
    path.extend_from_slice(&hex[2 * fanout..]);
    path
}

/// `validate_raw_date()`
fn validate_raw_date(src: &[u8], result: &mut Vec<u8>, strict: bool) -> bool {
    set_errno(0);
    // NEEDSWORK: perhaps check for reasonable values? For example, we
    //            could error on values representing times more than a
    //            day in the future.
    let (_, len) = strtoumax(src, 10);
    if errno() != 0 || len == 0 {
        return false;
    }
    let [b' ', b'-' | b'+', zone @ ..] = &src[len..] else { return false };
    // NEEDSWORK: check for brokenness other than num > 1400, such as
    //            (num % 100) >= 60, or ((num % 100) % 15) != 0 ?
    let (num, len) = strtoumax(zone, 10);
    if errno() != 0 || len == 0 || len != zone.len() || (strict && 1400 < num) {
        return false;
    }
    result.extend_from_slice(src);
    true
}

fn warn_invalid_signature(check: &SignatureCheck, msg: &[u8], mode: SignMode) {
    let unknown = tr!("unknown");
    let signer = check.signer.as_deref().unwrap_or(&unknown.0);
    let (subject, subject_len) = find_commit_subject(msg);
    let (subject, signer) = (b(&subject[..subject_len.min(100)]), b(signer));
    match mode {
        SignMode::StripIfInvalid => match subject_len {
            101.. => warning!("stripping invalid signature for commit '{subject}...'\n  allegedly by {signer}"),
            1.. => warning!("stripping invalid signature for commit '{subject}'\n  allegedly by {signer}"),
            0 => warning!("stripping invalid signature for commit\n  allegedly by {signer}"),
        },
        SignMode::SignIfInvalid => match subject_len {
            101.. => warning!("replacing invalid signature for commit '{subject}...'\n  allegedly by {signer}"),
            1.. => warning!("replacing invalid signature for commit '{subject}'\n  allegedly by {signer}"),
            0 => warning!("replacing invalid signature for commit\n  allegedly by {signer}"),
        },
        _ => BUG!("unsupported signing mode"),
    }
}

fn add_gpgsig_to_commit(commit_data: &mut Vec<u8>, header: &str, sig: Option<&SignatureData>) {
    let Some(sig) = sig else { return };
    commit_data.extend_from_slice(header.as_bytes());
    for &c in c_str(&sig.data) {
        commit_data.push(c);
        if c == b'\n' {
            commit_data.push(b' ');
        }
    }
    commit_data.push(b'\n');
}

fn finalize_commit_buffer(
    new_data: &mut Vec<u8>,
    sig_sha1: Option<&SignatureData>,
    sig_sha256: Option<&SignatureData>,
    msg: &[u8],
) {
    add_gpgsig_to_commit(new_data, "gpgsig ", sig_sha1);
    add_gpgsig_to_commit(new_data, "gpgsig-sha256 ", sig_sha256);
    new_data.push(b'\n');
    new_data.extend_from_slice(msg);
}

fn ulong_arg(option: &str, arg: &[u8]) -> u64 {
    let (value, len) = strtoumax(arg, 0);
    if arg.contains(&b'-') || len == 0 || len != arg.len() {
        die!("{}: argument must be a non-negative integer", option);
    }
    value
}

fn read_mark_file(f: &mut Stream, mut inserter: impl FnMut(u64, ObjectId)) {
    while let Some(line) = MarkLine::read(f) {
        let Some(oid) = get_oid_hex_any(line.hex()) else { line.corrupt() };
        inserter(line.mark, oid);
    }
}

impl FastImport {
    /// The current line of the input. The text ends at the first NUL.
    fn command(&self) -> Rc<Vec<u8>> {
        self.command_buf.borrow().clone()
    }

    /// The text of the current line for messages.
    fn text(&self) -> Vec<u8> {
        c_str(&self.command()).to_vec()
    }

    fn account(&self, size: usize) {
        self.pool_alloc.set(self.pool_alloc.get() + size);
    }

    /// All branches in the order of the table.
    fn branches(&self) -> Vec<&'static Branch> {
        self.branch_table.borrow().iter().flat_map(|bucket| bucket.iter().rev().copied()).collect()
    }

    fn write_crash_report(&self, err: &[u8]) {
        // SAFETY: plain queries.
        let (pid, ppid) = unsafe { (libc::getpid(), libc::getppid()) };
        let loc = repo_git_path(self.r, format!("fast_import_crash_{pid}"));
        let Some(mut rpt) = fopen_write(&loc, libc::O_TRUNC) else {
            error_errno!("can't write crash report {}", b(&loc));
            return;
        };
        eprintf!(_("fast-import: dumping crash report to {}\n"), b(&loc));

        let date = show_date(time_now() as u64, 0, &DateModeType::Iso8601.into());
        rpt.printf(format_args!("fast-import crash report:\n"));
        rpt.printf(format_args!("    fast-import process: {}\n", pid));
        rpt.printf(format_args!("    parent process     : {}\n", ppid));
        rpt.printf(format_args!("    at {}\n\nfatal: {}\n\n", b(&date), b(err)));

        rpt.write(b"Most Recent Commands Before Crash\n---------------------------------\n");
        let cmd_hist = self.cmd_hist.borrow();
        for (i, rc) in cmd_hist.iter().enumerate() {
            let mark = if i + 1 == cmd_hist.len() { "* " } else { "  " };
            rpt.printf(format_args!("{}{}\n", mark, b(c_str(rc))));
        }

        rpt.write(b"\nActive Branch LRU\n-----------------\n");
        let active_branches = self.active_branches.borrow();
        rpt.printf(format_args!(
            "    active_branches = {} cur, {} max\n",
            active_branches.len(),
            self.max_active_branches.get()
        ));
        rpt.write(b"\n  pos  clock name\n  ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~\n");
        for (i, branch) in active_branches.iter().enumerate() {
            rpt.printf(format_args!("  {:2}) {:6} {}\n", i + 1, branch.last_commit.get(), b(&branch.name)));
        }

        rpt.write(b"\nInactive Branches\n-----------------\n");
        for branch in self.branches() {
            let root = &branch.branch_tree;
            rpt.printf(format_args!("{}:\n  status      :", b(&branch.name)));
            for (flag, name) in [
                (branch.active.get(), " active"),
                (root.content().is_some(), " loaded"),
                (root.oid[1].get().is_null(), " dirty"),
            ] {
                if flag {
                    rpt.write(name.as_bytes());
                }
            }
            rpt.printf(format_args!("\n  tip commit  : {}\n", branch.oid.get()));
            rpt.printf(format_args!("  old tree    : {}\n", root.oid[0].get()));
            rpt.printf(format_args!("  cur tree    : {}\n", root.oid[1].get()));
            rpt.printf(format_args!("  commit clock: {}\n  last pack   : ", branch.last_commit.get()));
            if branch.pack_id.get() < MAX_PACK_ID {
                rpt.printf(format_args!("{}", branch.pack_id.get()));
            }
            rpt.write(b"\n\n");
        }

        let tags = self.tags.borrow();
        if !tags.is_empty() {
            rpt.write(b"\nAnnotated Tags\n--------------\n");
            for tg in tags.iter() {
                rpt.printf(format_args!("{} {}\n", tg.oid.get(), b(&tg.name)));
            }
        }

        rpt.write(b"\nMarks\n-----\n");
        match &*self.export_marks_file.borrow() {
            Some(file) => rpt.printf(format_args!("  exported to {}\n", b(file))),
            None => self.dump_marks_to(&mut rpt),
        }

        rpt.write(b"\n-------------------\nEND OF CRASH REPORT\n");
        rpt.close();
    }

    /// `for_each_mark(marks, 0, dump_marks_fn, f)`
    fn dump_marks_to(&self, f: &mut Stream) {
        self.marks.borrow().for_each(0, &mut |mark, object| {
            f.printf(format_args!(":{} {}\n", mark, self.object(object).idx.oid));
        });
    }

    fn object(&self, nr: ObjectNr) -> ObjectEntry {
        let nr = nr as usize;
        self.blocks.borrow()[nr / OBJECT_ENTRY_ALLOC][nr % OBJECT_ENTRY_ALLOC]
    }

    fn update_object(&self, nr: ObjectNr, update: impl FnOnce(&mut ObjectEntry)) {
        let nr = nr as usize;
        update(&mut self.blocks.borrow_mut()[nr / OBJECT_ENTRY_ALLOC][nr % OBJECT_ENTRY_ALLOC]);
    }

    /// `alloc_objects()`
    fn alloc_objects(&self) {
        self.blocks.borrow_mut().push(Vec::with_capacity(OBJECT_ENTRY_ALLOC));
        self.alloc_count.set(self.alloc_count.get() + OBJECT_ENTRY_ALLOC);
    }

    /// `new_object()`
    fn new_object(&self, oid: &ObjectId) -> ObjectNr {
        if self.blocks.borrow().last().is_none_or(|block| block.len() == OBJECT_ENTRY_ALLOC) {
            self.alloc_objects();
        }
        let mut blocks = self.blocks.borrow_mut();
        let full = (blocks.len() - 1) * OBJECT_ENTRY_ALLOC;
        let block = blocks.last_mut().expect("just added");
        let idx = PackIdxEntry { oid: *oid, crc32: 0, offset: 0 };
        block.push(ObjectEntry { idx, ty: ObjectType::None, pack_id: 0, depth: 0 });
        (full + block.len() - 1) as ObjectNr
    }

    fn find_object(&self, oid: &ObjectId) -> Option<ObjectNr> {
        self.object_table.borrow().get(oid).copied()
    }

    fn insert_object(&self, oid: &ObjectId) -> ObjectNr {
        self.find_object(oid).unwrap_or_else(|| {
            let nr = self.new_object(oid);
            self.object_table.borrow_mut().put(*oid, nr);
            nr
        })
    }

    /// Records an object that is not in a pack of this process.
    fn insert_existing_object(&self, oid: &ObjectId, ty: ObjectType) -> ObjectNr {
        let e = self.insert_object(oid);
        self.mark_existing(e, ty);
        e
    }

    fn mark_existing(&self, e: ObjectNr, ty: ObjectType) {
        self.update_object(e, |e| {
            e.ty = ty;
            e.pack_id = MAX_PACK_ID;
            e.idx.offset = 1; // just not zero!
        });
    }

    fn invalidate_pack_id(&self, id: u32) {
        for e in self.blocks.borrow_mut().iter_mut().flatten() {
            if e.pack_id == id {
                e.pack_id = MAX_PACK_ID;
            }
        }
        for branch in self.branches() {
            if branch.pack_id.get() == id {
                branch.pack_id.set(MAX_PACK_ID);
            }
        }
        for t in self.tags.borrow().iter() {
            if t.pack_id.get() == id {
                t.pack_id.set(MAX_PACK_ID);
            }
        }
    }

    fn insert_mark(&self, idnum: u64, oe: ObjectNr) {
        if self.marks.borrow_mut().insert(idnum, oe) {
            self.marks_set_count.set(self.marks_set_count.get() + 1);
        }
    }

    fn find_mark(&self, idnum: u64) -> ObjectNr {
        self.marks.borrow().find_or_die(idnum)
    }

    /// `to_atom()`: upstream keeps the length in 16 bits.
    fn to_atom(&self, s: &[u8]) -> Rc<[u8]> {
        let s = &s[..usize::from(s.len() as u16)];
        let mut table = self.atom_table.borrow_mut();
        if let Some(c) = table.get(s) {
            return c.clone();
        }
        let c: Rc<[u8]> = s.into();
        table.insert(c.clone());
        self.account(s.len());
        c
    }

    fn lookup_branch(&self, name: &[u8]) -> Option<&'static Branch> {
        self.branch_table.borrow()[hc_str(name) % BRANCH_TABLE_SZ].iter().find(|branch| branch.name == name).copied()
    }

    fn new_branch(&self, name: &[u8]) -> &'static Branch {
        if self.lookup_branch(name).is_some() {
            die!("invalid attempt to create duplicate branch: {}", b(name));
        }
        if !check_refname_format(name, REFNAME_ALLOW_ONELEVEL) {
            die!("branch name doesn't conform to Git standards: {}", b(name));
        }

        let branch: &'static Branch = Box::leak(Box::new(Branch::new(name, self.null_oid)));
        branch.branch_tree.mode[0].set(S_IFDIR as u16);
        branch.branch_tree.mode[1].set(S_IFDIR as u16);
        self.account(size_of::<Branch>() + name.len());
        self.branch_table.borrow_mut()[hc_str(name) % BRANCH_TABLE_SZ].push(branch);
        self.branch_count.set(self.branch_count.get() + 1);
        branch
    }

    fn start_packfile(&self) {
        let (pack_fd, name) = self.r.objects().mkstemp("pack/tmp_pack_XXXXXX");
        let mut pack_file = Hashfile::new(self.r.hash_algo(), pack_fd, &name);
        let p: &'static PackedGit = Box::leak(Box::new(PackedGit::alloc(self.r, name)));
        p.pack_fd.set(pack_fd);
        p.do_not_close.set(true);

        self.pack_data.set(Some(p));
        self.pack_size.set(write_pack_header(&mut pack_file, 0));
        *self.pack_file.borrow_mut() = Some(pack_file);
        self.object_count.set(0);

        let mut all_packs = self.all_packs.borrow_mut();
        all_packs.truncate(self.pack_id.get() as usize);
        all_packs.push(p);
    }

    /// `create_index()`: returns the name of the temporary file.
    fn create_index(&self, pack_data: &PackedGit) -> Vec<u8> {
        // Build the table of object IDs.
        let pack_id = self.pack_id.get();
        let blocks = self.blocks.borrow();
        let mut idx: Vec<&PackIdxEntry> =
            blocks.iter().flatten().filter(|e| e.pack_id == pack_id).map(|e| &e.idx).collect();
        if idx.len() != self.object_count.get() as usize {
            die!("internal consistency error creating the index");
        }
        write_idx_file(self.r, None, &mut idx, &self.pack_idx_opts.borrow(), &pack_data.hash.get())
    }

    /// `keep_pack()`: returns the name of the index.
    fn keep_pack(&self, pack_data: &PackedGit, curr_index_name: &[u8]) -> Vec<u8> {
        let hash = pack_data.hash.get();
        let keep_fd = safe_create_file_with_leading_directories(self.r, &odb_pack_name(self.r, &hash, "keep"));
        if keep_fd < 0 {
            die_errno!("cannot create keep file");
        }
        write_or_die(keep_fd, b"fast-import");
        if close(keep_fd) != 0 {
            die_errno!("failed to write keep file");
        }

        if finalize_object_file(self.r, &pack_data.pack_name, &odb_pack_name(self.r, &hash, "pack"), 0) != 0 {
            die!("cannot store pack file");
        }
        let name = odb_pack_name(self.r, &hash, "idx");
        if finalize_object_file(self.r, curr_index_name, &name, 0) != 0 {
            die!("cannot store index file");
        }
        name
    }

    fn unkeep_all_packs(&self) {
        for p in self.all_packs.borrow().iter().take(self.pack_id.get() as usize) {
            unlink_or_warn(&odb_pack_name(p.repo, &p.hash.get(), "keep"));
        }
    }

    /// `loosen_small_pack()`: whether it succeeded.
    fn loosen_small_pack(&self, p: &PackedGit) -> bool {
        // SAFETY: a plain system call.
        if unsafe { libc::lseek(p.pack_fd.get(), 0, libc::SEEK_SET) } < 0 {
            die_errno!("failed seeking to start of '{}'", b(&p.pack_name));
        }
        let mut unpack =
            ChildProcess { in_: p.pack_fd.get(), git_cmd: true, stdout_to_stderr: true, ..Default::default() };
        unpack.args.push(b"unpack-objects".to_vec());
        if !self.show_stats.get() {
            unpack.args.push(b"-q".to_vec());
        }
        run_command(&mut unpack) == 0
    }

    fn end_packfile(&self) {
        let Some(pack_data) = self.pack_data.get() else { return };
        if self.running.replace(true) {
            return;
        }

        clear_delta_base_cache();
        if !self.finish_pack(pack_data) {
            close(pack_data.pack_fd.get());
            unlink_or_warn(&pack_data.pack_name);
        }
        self.pack_data.set(None);
        self.running.set(false);

        // We can't carry a delta across packfiles.
        self.last_blob.reset();
    }

    /// Stores the pack with its index; false if there is no need for it.
    fn finish_pack(&self, pack_data: &PackedGit) -> bool {
        let object_count = self.object_count.get();
        if object_count == 0 {
            return false;
        }
        pack_data.close_pack_windows();
        let Some(pack_file) = self.pack_file.take() else { BUG!("there is no pack file") };
        let (cur_pack_oid, _) = pack_file.finalize(FSYNC_COMPONENT_PACK, 0);
        let (hash, _) = fixup_pack_header_footer(
            self.r.hash_algo(),
            pack_data.pack_fd.get(),
            &pack_data.pack_name,
            object_count,
            Some((&cur_pack_oid, self.pack_size.get())),
        );
        pack_data.hash.set(hash);

        let pack_id = self.pack_id.get();
        if i64::from(object_count) <= i64::from(self.unpack_limit.get()) && self.loosen_small_pack(pack_data) {
            self.invalidate_pack_id(pack_id);
            return false;
        }

        close(pack_data.pack_fd.get());
        let idx_name = self.keep_pack(pack_data, &self.create_index(pack_data));

        // Register the packfile with core git's machinery.
        let store = self.r.objects().source().files().primary().packed;
        let Some(new_p) = store.load_pack(&idx_name, true) else {
            die!("core Git rejected index {}", b(&idx_name));
        };
        self.all_packs.borrow_mut()[pack_id as usize] = new_p;

        // Print the boundary
        if let Some(pack_edges) = self.pack_edges.borrow_mut().as_mut() {
            pack_edges.printf(format_args!("{}:", b(&new_p.pack_name)));
            for branch in self.branches() {
                if branch.pack_id.get() == pack_id {
                    pack_edges.printf(format_args!(" {}", branch.oid.get()));
                }
            }
            for t in self.tags.borrow().iter() {
                if t.pack_id.get() == pack_id {
                    pack_edges.printf(format_args!(" {}", t.oid.get()));
                }
            }
            pack_edges.write(b"\n");
            pack_edges.flush();
        }

        self.pack_id.set(pack_id + 1);
        true
    }

    fn cycle_packfile(&self) {
        self.end_packfile();
        self.start_packfile();
    }

    fn pack_file(&self) -> RefMut<'_, Hashfile> {
        RefMut::map(self.pack_file.borrow_mut(), |f| f.as_mut().unwrap_or_else(|| BUG!("no pack is being written")))
    }

    /// Writes to the pack and advances its size.
    fn write_pack(&self, data: &[u8]) {
        let result = self.pack_file().try_write(data);
        result.unwrap_or_else(|e| e.die());
        self.pack_size.set(self.pack_size.get() + data.len() as i64);
    }

    fn flush_pack(&self) {
        let result = self.pack_file().try_flush();
        result.unwrap_or_else(|e| e.die());
    }

    /// Whether the pack would become too large. This includes the additional
    /// space required in order to write an object into the current pack: the
    /// hash lengths at the end of the pack, plus the length of one object ID.
    fn needs_new_pack(&self, len: u64) -> bool {
        let pack_size = self.pack_size.get() as u64;
        let size = pack_size.wrapping_add(self.r.hash_algo().rawsz() as u64 * 3).wrapping_add(len);
        let max_packsize = self.max_packsize.get();
        (max_packsize != 0 && size > max_packsize) || size < pack_size
    }

    /// Whether the object that was entered into the table exists already.
    fn is_duplicate(&self, e: ObjectNr, oid: &ObjectId, ty: ObjectType) -> bool {
        if self.object(e).idx.offset == 0 {
            if packfile_list_find_oid(&repo_packs(self.r), oid).is_none() {
                return false;
            }
            self.mark_existing(e, ty);
        }
        count(&self.duplicate_count_by_type, ty);
        true
    }

    /// `store_object()`: returns the name, and whether the object was a
    /// duplicate. Otherwise `last` gets the data in exchange for its own.
    fn store_object(
        &self,
        ty: ObjectType,
        dat: &mut Vec<u8>,
        last: Option<&LastObject>,
        mark: u64,
    ) -> (ObjectId, bool) {
        let rawsz = self.r.hash_algo().rawsz();
        let level = self.r.cfg().pack_compression_level.get();
        let mut c = HashCtx::new(self.r.hash_algo());
        c.update(format_object_header(ty, dat.len()));
        c.update(&dat[..]);
        let oid = c.finish();

        let e = self.insert_object(&oid);
        if mark != 0 {
            self.insert_mark(mark, e);
        }
        if self.is_duplicate(e, &oid, ty) {
            return (oid, true);
        }

        let mut delta = None;
        if let Some(last) = last
            && !last.data.borrow().is_empty()
            && u64::from(last.depth.get()) < self.max_depth.get()
            && dat.len() > rawsz
        {
            count(&self.delta_count_attempts_by_type, ty);
            delta = diff_delta(&last.data.borrow(), dat, dat.len() - rawsz);
        }
        let mut out = deflate_buffer(delta.as_deref().unwrap_or(dat), level);

        // Determine if we should auto-checkpoint.
        if self.needs_new_pack(out.len() as u64) {
            // This new object needs to *not* have the current pack_id.
            self.update_object(e, |e| e.pack_id = self.pack_id.get() + 1);
            self.cycle_packfile();

            // We cannot carry a delta into the new pack.
            if delta.take().is_some() {
                out = deflate_buffer(dat, level);
            }
        }

        let offset = self.pack_size.get();
        self.object_count.set(self.object_count.get() + 1);
        count(&self.object_count_by_type, ty);

        self.pack_file().crc32_begin();

        let mut hdr = [0; MAX_PACK_OBJECT_HEADER];
        let mut depth = 0;
        if let (Some(delta), Some(last)) = (&delta, last) {
            count(&self.delta_count_by_type, ty);
            depth = last.depth.get() + 1;

            let hdrlen = encode_in_pack_object_header(&mut hdr, ObjectType::OfsDelta as i32, delta.len() as u64);
            self.write_pack(&hdr[..hdrlen]);

            self.write_pack(encode_ofs_delta(offset - last.offset.get(), &mut hdr));
        } else {
            let hdrlen = encode_in_pack_object_header(&mut hdr, ty as i32, dat.len() as u64);
            self.write_pack(&hdr[..hdrlen]);
        }
        self.write_pack(&out);

        let crc32 = self.pack_file().crc32_end();
        self.update_object(e, |e| {
            e.ty = ty;
            e.pack_id = self.pack_id.get();
            e.depth = depth;
            e.idx.offset = offset;
            e.idx.crc32 = crc32;
        });

        if let Some(last) = last {
            if !last.no_swap {
                std::mem::swap(&mut *last.data.borrow_mut(), dat);
            }
            last.offset.set(offset);
            last.depth.set(depth);
        }
        (oid, false)
    }

    fn truncate_pack(&self, checkpoint: &HashfileCheckpoint) {
        if !self.pack_file().truncate(checkpoint) {
            die_errno!("cannot truncate pack to skip duplicate");
        }
        self.pack_size.set(checkpoint.offset as i64);
    }

    fn stream_blob(&self, mut len: u64, mark: u64) -> ObjectId {
        const BUF_SZ: usize = 64 * 1024;
        // Determine if we should auto-checkpoint.
        if self.needs_new_pack(len) {
            self.cycle_packfile();
        }

        self.flush_pack();
        let checkpoint = self.pack_file().checkpoint();
        let mut c = HashCtx::new(self.r.hash_algo());
        c.update(format_object_header(ObjectType::Blob, len as usize));

        self.pack_file().crc32_begin();

        let mut s = GitZstream::deflate_init(self.r.cfg().pack_compression_level.get());
        let (mut in_buf, mut out_buf) = (vec![0; BUF_SZ], vec![0; BUF_SZ]);
        let mut input = 0..0;
        let mut used = encode_in_pack_object_header(&mut out_buf, ObjectType::Blob as i32, len);
        loop {
            if 0 < len && input.is_empty() {
                let cnt = len.min(BUF_SZ as u64) as usize;
                let n = stdin().read(&mut in_buf[..cnt]);
                if n == 0 && stdin().eof() {
                    set_c_format("EOF in data (%ju bytes remaining)");
                    die!("EOF in data ({} bytes remaining)", len);
                }
                c.update(&in_buf[..n]);
                input = 0..n;
                len -= n as u64;
            }

            let flush = if len != 0 { 0 } else { Z_FINISH };
            let io = s.deflate(&in_buf[input.clone()], &mut out_buf[used..], flush);
            input.start += io.consumed;
            used += io.produced;

            if used == BUF_SZ || io.status == Z_STREAM_END {
                self.write_pack(&out_buf[..used]);
                used = 0;
            }

            match io.status {
                Z_OK | Z_BUF_ERROR => {}
                Z_STREAM_END => break,
                status => die!("unexpected deflate failure: {}", status),
            }
        }
        s.deflate_end();
        let oid = c.finish();

        let e = self.insert_object(&oid);
        if mark != 0 {
            self.insert_mark(mark, e);
        }
        if self.is_duplicate(e, &oid, ObjectType::Blob) {
            self.truncate_pack(&checkpoint);
            return oid;
        }

        let crc32 = self.pack_file().crc32_end();
        self.update_object(e, |e| {
            e.depth = 0;
            e.ty = ObjectType::Blob;
            e.pack_id = self.pack_id.get();
            e.idx.offset = checkpoint.offset as i64;
            e.idx.crc32 = crc32;
        });
        self.object_count.set(self.object_count.get() + 1);
        count(&self.object_count_by_type, ObjectType::Blob);
        oid
    }

    /// `gfi_unpack_entry()`: all calls must be guarded by `find_object()` or
    /// `find_mark()` to ensure the entry passed was written by this process
    /// instance.  We unpack the entry by the offset, avoiding the need for the
    /// corresponding .idx file.
    ///
    /// The pack id must not be `MAX_PACK_ID`.  Such an entry is usually from
    /// `find_mark()`, where the mark was reloaded from an existing marks file and
    /// is referencing an object that this fast-import process instance did not
    /// write out to a packfile.  Callers must test for this condition and read
    /// from the object database instead.
    fn gfi_unpack_entry(&self, oe: &ObjectEntry) -> Option<Vec<u8>> {
        let p = self.all_packs.borrow()[oe.pack_id as usize];
        let size = self.pack_size.get() + self.r.hash_algo().rawsz() as i64;
        if self.pack_data.get().is_some_and(|current| std::ptr::eq(p, current)) && p.pack_size.get() < size {
            // The object is stored in the packfile we are writing to
            // and we have modified it since the last time we scanned
            // back to read a previously written object.  If an old
            // window covered the end of the pack its
            // data is stale and is not valid.  Closing all windows
            // and updating the packfile length ensures we can read
            // the newly written data.
            p.close_pack_windows();
            self.flush_pack();

            // We have to offer rawsz bytes additional on the end of
            // the packfile as the core unpacker code assumes the
            // footer is present at the file end and must promise
            // at least rawsz bytes within any window it maps.  But
            // we don't actually create the footer here.
            p.pack_size.set(size);
        }
        p.unpack_entry(oe.idx.offset).map(|(_, data)| data)
    }

    fn load_tree(&self, root: &TreeEntry) {
        let oid = root.oid[1].get();
        let t = TreeContent::new();
        root.set_content(Some(t.clone()));
        if oid.is_null() {
            return;
        }

        let myoe = self.find_object(&oid).map(|e| self.object(e)).filter(|e| e.pack_id != MAX_PACK_ID);
        let buf = match myoe {
            Some(myoe) => {
                if myoe.ty != ObjectType::Tree {
                    die!("not a tree: {}", oid);
                }
                t.delta_depth.set(myoe.depth);
                self.gfi_unpack_entry(&myoe)
            }
            None => self.r.objects().read_object(&oid).filter(|(ty, _)| *ty == ObjectType::Tree).map(|(_, buf)| buf),
        };
        let Some(buf) = buf else { die!("can't load tree {}", oid) };

        let rawsz = self.r.hash_algo().rawsz();
        let mut c = &buf[..];
        while !c.is_empty() {
            let Some((mode, rest)) = parse_mode(c) else { die!("corrupt mode in {}", oid) };
            let name = c_str(rest);
            // Upstream reads beyond the end of a truncated tree.
            let Some(raw) = rest.get(name.len() + 1..name.len() + 1 + rawsz) else { die!("corrupt mode in {}", oid) };
            let e = TreeEntry::new(self.to_atom(name), ObjectId::from_raw(raw, self.r.hash_algo()));
            e.mode[0].set(mode);
            e.mode[1].set(mode);
            t.entries.borrow_mut().push(Rc::new(e));
            c = &rest[name.len() + 1 + rawsz..];
        }
    }

    /// The tree below, which is loaded if necessary.
    fn loaded_tree(&self, root: &TreeEntry) -> Rc<TreeContent> {
        root.content().unwrap_or_else(|| {
            self.load_tree(root);
            root.content().expect("just loaded")
        })
    }

    fn store_tree(&self, root: &TreeEntry) {
        if !root.oid[1].get().is_null() {
            return;
        }

        let t = self.loaded_tree(root);
        let nr = t.entries.borrow().len();
        for i in 0..nr {
            if let Some(e) = t.get(i).filter(|e| e.content().is_some()) {
                self.store_tree(&e);
            }
        }

        let lo = LastObject::new(true);
        if root.mode[0].get() & NO_DELTA == 0
            && root.is_dir(0)
            && let Some(le) = self.find_object(&root.oid[0].get()).map(|le| self.object(le))
            && le.pack_id == self.pack_id.get()
        {
            *lo.data.borrow_mut() = t.mktree(0);
            lo.offset.set(le.idx.offset);
            lo.depth.set(t.delta_depth.get());
        }

        let mut new_tree = t.mktree(1);
        root.oid[1].set(self.store_object(ObjectType::Tree, &mut new_tree, Some(&lo), 0).0);

        t.delta_depth.set(lo.depth.get());
        t.entries.borrow_mut().retain(|e| {
            e.mode[0].set(e.mode[1].get());
            e.oid[0].set(e.oid[1].get());
            e.mode[1].get() != 0
        });
    }

    fn tree_content_replace(&self, root: &TreeEntry, oid: &ObjectId, mode: u16, newtree: Option<Rc<TreeContent>>) {
        if !s_isdir(mode.into()) {
            die!("root cannot be a non-directory");
        }
        root.clear_oid(0);
        root.oid[1].set(*oid);
        root.set_content(newtree);
    }

    /// `tree_content_set()`: whether the tree changed.
    fn tree_content_set(
        &self,
        root: &TreeEntry,
        p: &[u8],
        oid: &ObjectId,
        mode: u16,
        subtree: Option<Rc<TreeContent>>,
    ) -> bool {
        let (name, below) = split_path(p);
        if name.is_empty() {
            die!("empty path component found in input");
        }
        if below.is_none() && !s_isdir(mode.into()) && subtree.is_some() {
            die!("non-directories cannot have subtrees");
        }

        let t = self.loaded_tree(root);
        if let Some(e) = t.lookup(name) {
            let Some(below) = below else {
                if !s_isdir(mode.into()) && e.mode[1].get() == mode && e.oid[1].get() == *oid {
                    return false;
                }
                e.mode[1].set(mode);
                e.oid[1].set(*oid);
                e.set_content(subtree);

                // We need to leave the name in version 0 alone
                // to avoid modifying the preimage tree used
                // when writing out the parent directory.
                // But after replacing the subdir with a
                // completely different one, it's not a good
                // delta base any more, and besides, we've
                // thrown away the tree entries needed to
                // make a delta against it.
                //
                // So let's just explicitly disable deltas
                // for the subtree.
                if e.is_dir(0) {
                    e.mode[0].set(e.mode[0].get() | NO_DELTA);
                }

                root.clear_oid(1);
                return true;
            };
            if !e.is_dir(1) {
                e.set_content(Some(TreeContent::new()));
                e.mode[1].set(S_IFDIR as u16);
            }
            if self.tree_content_set(&e, below, oid, mode, subtree) {
                root.clear_oid(1);
                return true;
            }
            return false;
        }

        let e = Rc::new(TreeEntry::new(self.to_atom(name), self.null_oid));
        t.entries.borrow_mut().push(e.clone());
        if let Some(below) = below {
            e.set_content(Some(TreeContent::new()));
            e.mode[1].set(S_IFDIR as u16);
            self.tree_content_set(&e, below, oid, mode, subtree);
        } else {
            e.set_content(subtree);
            e.mode[1].set(mode);
            e.oid[1].set(*oid);
        }
        root.clear_oid(1);
        true
    }

    /// `tree_content_remove()`: whether there was something to remove, which
    /// `backup_leaf` receives.
    fn tree_content_remove(
        &self,
        root: &TreeEntry,
        p: &[u8],
        mut backup_leaf: Option<&TreeEntry>,
        allow_root: bool,
    ) -> bool {
        let t = self.loaded_tree(root);
        let found;
        let e = if p.is_empty() && allow_root {
            root
        } else {
            let (name, below) = split_path(p);
            let Some(entry) = t.lookup(name) else { return false };
            found = entry;
            if let Some(below) = below {
                if !found.is_dir(1) {
                    // If p names a file in some subdirectory, and a
                    // file or symlink matching the name of the
                    // parent directory of p exists, then p cannot
                    // exist and need not be deleted.
                    return true;
                }
                let subtree = self.loaded_tree(&found);
                if !self.tree_content_remove(&found, below, backup_leaf, false) {
                    return false;
                }
                if subtree.entries.borrow().iter().any(|e| e.mode[1].get() != 0) {
                    root.clear_oid(1);
                    return true;
                }
                backup_leaf = None;
            }
            &*found
        };

        let tree = e.tree.take();
        if let Some(leaf) = backup_leaf {
            leaf.copy_versions(e);
            leaf.set_content(tree);
        }
        e.mode[1].set(0);
        e.clear_oid(1);
        root.clear_oid(1);
        true
    }

    /// `tree_content_get()`: whether the path exists.
    fn tree_content_get(&self, root: &TreeEntry, p: &[u8], leaf: &TreeEntry, allow_root: bool) -> bool {
        let (name, below) = split_path(p);
        if name.is_empty() && !allow_root {
            die!("empty path component found in input");
        }

        let t = self.loaded_tree(root);
        let found;
        let e = if name.is_empty() {
            root
        } else {
            let Some(entry) = t.lookup(name) else { return false };
            found = entry;
            if let Some(below) = below {
                return found.is_dir(1) && {
                    self.loaded_tree(&found);
                    self.tree_content_get(&found, below, leaf, false)
                };
            }
            &*found
        };
        leaf.copy_versions(e);
        leaf.set_content(e.dup_modified_tree());
        true
    }

    /// `update_branch()`: whether it failed.
    fn update_branch(&self, branch: &Branch) -> bool {
        const MSG: &[u8] = b"fast-import";
        let refs = get_main_ref_store(self.r);
        let oid = branch.oid.get();

        if branch.name.strip_prefix(b"refs/replace/").is_some_and(|name| name == oid.to_string().as_bytes()) {
            if !self.quiet.get() {
                warning!("dropping {} since it would point to itself (i.e. to {})", b(&branch.name), oid);
            }
            refs.delete_ref(None, &branch.name, None, 0);
            return false;
        }
        if oid.is_null() {
            if branch.delete.get() {
                refs.delete_ref(None, &branch.name, None, 0);
            }
            return false;
        }
        let old_oid = refs.read_ref(&branch.name).unwrap_or(self.null_oid);
        if !self.force_update.get() && !old_oid.is_null() {
            let old_cmit = lookup_commit_reference_gently(self.r, &old_oid, false);
            let new_cmit = lookup_commit_reference_gently(self.r, &oid, false);
            let (Some(old_cmit), Some(new_cmit)) = (old_cmit, new_cmit) else {
                error!("branch {} is missing commits.", b(&branch.name));
                return true;
            };

            if !repo_in_merge_bases(self.r, old_cmit, new_cmit).unwrap_or_else(|| exit(128)) {
                warning!("not updating {} (new tip {} does not contain {})", b(&branch.name), oid, old_oid);
                return true;
            }
        }
        let mut err = Vec::new();
        let mut transaction = refs.transaction_begin(0);
        let (new, old) = (Some(RefValue::Oid(&oid)), Some(RefValue::Oid(&old_oid)));
        if transaction.update(&branch.name, new, old, 0, Some(MSG), &mut err).is_err()
            || transaction.commit(&mut err).is_err()
        {
            error!("{}", b(&err));
            return true;
        }
        false
    }

    fn dump_branches(&self) {
        for branch in self.branches() {
            if self.update_branch(branch) {
                self.failure.set(true);
            }
        }
    }

    fn dump_tags(&self) {
        let mut err = Vec::new();
        let mut transaction = get_main_ref_store(self.r).transaction_begin(0);
        let tags = self.tags.borrow().clone();
        let queued = tags.iter().try_for_each(|t| {
            let ref_name = [b"refs/tags/", &t.name[..]].concat();
            let oid = t.oid.get();
            transaction.update(&ref_name, Some(RefValue::Oid(&oid)), None, 0, Some(b"fast-import"), &mut err)
        });
        if queued.and_then(|()| transaction.commit(&mut err)).is_err() {
            error!("{}", b(&err));
            self.failure.set(true);
        }
    }

    fn dump_marks(&self) {
        let Some(file) = self.export_marks_file.borrow().clone() else { return };
        if self.import_marks_file.borrow().is_some() && !self.import_marks_file_done.get() {
            return;
        }

        let mut mark_lock = LockFile::default();
        if safe_create_leading_directories(Some(self.r), &file).is_err() {
            error_errno!("unable to create leading directories of {}", b(&file));
        } else if mark_lock.hold(self.r, &file, 0) < 0 {
            error_errno!("unable to write marks file {}", b(&file));
        } else {
            self.dump_marks_to(mark_lock.fdopen());
            if mark_lock.commit() {
                return;
            }
            error_errno!("unable to write file {}", b(&file));
        }
        self.failure.set(true);
    }

    fn insert_object_entry(&self, oid: &ObjectId, mark: u64) {
        let e = self.find_object(oid).unwrap_or_else(|| {
            let Some(ty) = self.r.objects().object_type(oid) else { die!("object not found: {}", oid) };
            self.insert_existing_object(oid, ty)
        });
        self.insert_mark(mark, e);
    }

    fn read_marks(&self) {
        let file = self.import_marks_file.borrow().clone().unwrap_or_default();
        match fopen_read(&file) {
            Some(mut f) => read_mark_file(&mut f, |mark, oid| self.insert_object_entry(&oid, mark)),
            // Marks file does not exist
            None if self.import_marks_file_ignore_missing.get() && errno() == libc::ENOENT => {}
            None => die_errno!("cannot read '{}'", b(&file)),
        }
        self.import_marks_file_done.set(true);
    }

    /// `strbuf_getline_lf(&command_buf, stdin)`: false at the end, where the
    /// line stays as it was if that has been seen before.
    fn getline(&self) -> bool {
        let mut input = stdin();
        if input.eof() {
            return false;
        }
        let mut line = Vec::new();
        let ok = strbuf::getdelim(&mut line, &mut input, b'\n');
        *self.command_buf.borrow_mut() = Rc::new(line);
        ok
    }

    /// `read_next_command()`: false at the end of the input.
    fn read_next_command(&self) -> bool {
        if self.stdin_eof.get() {
            self.unread_command_buf.set(false);
            return false;
        }

        loop {
            if !self.unread_command_buf.replace(false) {
                if !self.getline() {
                    self.stdin_eof.set(true);
                    return false;
                }

                let line = self.command();
                if !self.seen_data_command.get() && !line.starts_with(b"feature ") && !line.starts_with(b"option ") {
                    self.parse_argv();
                }

                let mut cmd_hist = self.cmd_hist.borrow_mut();
                if cmd_hist.len() == CMD_SAVE {
                    cmd_hist.pop_front();
                }
                cmd_hist.push_back(line);
            }
            if self.command().first() != Some(&b'#') {
                return true;
            }
        }
    }

    /// The rest of the current command if it starts with `prefix`.
    fn skip_prefix(&self, prefix: &str) -> Option<Vec<u8>> {
        c_str(&self.command()).strip_prefix(prefix.as_bytes()).map(<[u8]>::to_vec)
    }

    fn parse_mark(&self) {
        let mark = self.skip_prefix("mark :").map(|v| strtoumax(&v, 10).0);
        self.next_mark.set(mark.unwrap_or(0));
        if mark.is_some() {
            self.read_next_command();
        }
    }

    fn parse_original_identifier(&self) {
        if self.skip_prefix("original-oid ").is_some() {
            self.read_next_command();
        }
    }

    /// `parse_data()`: the size is the error if it exceeds a limit that is not
    /// zero; the data is left to be read then.
    fn parse_data(&self, limit: u64) -> Result<Vec<u8>, u64> {
        let mut sb = Vec::new();
        let command = self.command();
        let Some(data) = command.strip_prefix(b"data ") else {
            die!("expected 'data n' command, found: {}", b(&self.text()));
        };

        if let Some(term) = data.strip_prefix(b"<<") {
            loop {
                if !self.getline() {
                    die!("EOF in data (terminator '{}' not found)", b(c_str(term)));
                }
                let line = self.command();
                if term.len() == line.len() && c_str(term) == c_str(&line) {
                    break;
                }
                sb.extend_from_slice(&line);
                sb.push(b'\n');
            }
        } else {
            let (len, _) = strtoumax(data, 10);
            if limit != 0 && limit < len {
                return Err(len);
            }
            let Ok(length) = usize::try_from(len) else { die!("data is too large to use in this context") };

            while sb.len() < length {
                let n = sb.len();
                sb.resize(length.min(n + 1024 * 1024), 0);
                let s = stdin().read(&mut sb[n..]);
                sb.truncate(n + s);
                if s == 0 && stdin().eof() {
                    set_c_format("EOF in data (%lu bytes remaining)");
                    die!("EOF in data ({} bytes remaining)", length - n);
                }
            }
        }

        skip_optional_lf();
        Ok(sb)
    }

    fn parse_all_data(&self) -> Vec<u8> {
        self.parse_data(0).unwrap_or_else(|_| BUG!("there is no limit"))
    }

    /// `parse_ident()` of the current command after its name.
    fn parse_ident(&self, name: &str) -> Option<Vec<u8>> {
        let command = self.command();
        let mut buf = c_str(&command).strip_prefix(name.as_bytes())?;
        // ensure there is a space delimiter even if there is no name
        if buf.first() == Some(&b'<') {
            buf = &c_str(&command)[name.len() - 1..];
        }

        let lt = until_angle(buf);
        if buf.get(lt) != Some(&b'<') {
            die!("missing < in ident string: {}", b(buf));
        }
        if lt != 0 && buf[lt - 1] != b' ' {
            die!("missing space before < in ident string: {}", b(buf));
        }
        let gt = lt + 1 + until_angle(&buf[lt + 1..]);
        if buf.get(gt) != Some(&b'>') {
            die!("missing > in ident string: {}", b(buf));
        }
        if buf.get(gt + 1) != Some(&b' ') {
            die!("missing space after > in ident string: {}", b(buf));
        }
        let (ident, date) = buf.split_at(gt + 2);
        let mut ident = ident.to_vec();

        match self.whenspec.get() {
            whenspec @ (WhenspecType::Raw | WhenspecType::RawPermissive) => {
                if !validate_raw_date(date, &mut ident, matches!(whenspec, WhenspecType::Raw)) {
                    die!("invalid raw date \"{}\" in ident: {}", b(date), b(buf));
                }
            }
            WhenspecType::Rfc2822 => {
                if !parse_date(date, &mut ident) {
                    die!("invalid rfc2822 date \"{}\" in ident: {}", b(date), b(buf));
                }
            }
            WhenspecType::Now => {
                if date != b"now" {
                    die!("date in ident must be 'now': {}", b(buf));
                }
                datestamp(&mut ident);
            }
        }
        self.read_next_command();
        Some(ident)
    }

    fn parse_and_store_blob(&self, mark: u64) -> ObjectId {
        match self.parse_data(self.r.big_file_threshold()) {
            Ok(mut buf) => self.store_object(ObjectType::Blob, &mut buf, Some(&self.last_blob), mark).0,
            Err(len) => {
                self.last_blob.reset();
                let oid = self.stream_blob(len, mark);
                skip_optional_lf();
                oid
            }
        }
    }

    fn parse_new_blob(&self) {
        self.read_next_command();
        self.parse_mark();
        self.parse_original_identifier();
        self.parse_and_store_blob(self.next_mark.get());
    }

    fn unload_one_branch(&self) {
        loop {
            let unloaded = {
                let mut active = self.active_branches.borrow_mut();
                if active.is_empty() || (active.len() as u64) < self.max_active_branches.get() {
                    return;
                }
                let oldest = (0..active.len()).min_by_key(|&i| active[i].last_commit.get()).unwrap_or(0);
                active.remove(oldest)
            };
            unloaded.active.set(false);
            unloaded.branch_tree.set_content(None);
        }
    }

    fn load_branch(&self, branch: &'static Branch) {
        self.load_tree(&branch.branch_tree);
        if !branch.active.replace(true) {
            self.active_branches.borrow_mut().insert(0, branch);
            self.branch_load_count.set(self.branch_load_count.get() + 1);
        }
    }

    /// `do_change_note_fanout()`; `hex_oid` are the digits of the directories
    /// above. With a fanout of 0xff, notes are only counted.
    fn change_note_fanout(
        &self,
        orig_root: &TreeEntry,
        root: &TreeEntry,
        hex_oid: &[u8],
        fullpath: &[u8],
        fanout: u8,
    ) -> u64 {
        let hexsz = self.r.hash_algo().hexsz();
        let mut num_notes = 0;
        self.loaded_tree(root);
        // The renames below may change the tree.
        for i in 0.. {
            let Some(e) = root.content().and_then(|t| t.get(i)) else { break };

            // We're interested in EITHER existing note entries (entries
            // with exactly 40 hex chars in path, not including directory
            // separators), OR directory entries that may contain note
            // entries (with < 40 hex chars in path).
            // Also, each path component in a note entry must be a multiple
            // of 2 chars.
            if e.mode[1].get() == 0 || hex_oid.len() + e.name.len() > hexsz || e.name.len() % 2 != 0 {
                continue;
            }

            // This _may_ be a note entry, or a subdir containing notes
            let hex_oid = [hex_oid, &e.name].concat();
            let fullpath =
                if fullpath.is_empty() { e.name.to_vec() } else { [fullpath, b"/".as_slice(), &e.name].concat() };

            if hex_oid.len() == hexsz && get_oid_hex(&hex_oid, self.r.hash_algo()).is_some() {
                // This is a note entry; in counting mode, there is no rename
                let realpath = (fanout != 0xff).then(|| construct_path_with_fanout(&hex_oid, fanout));
                let Some(realpath) = realpath.filter(|realpath| *realpath != fullpath) else {
                    num_notes += 1;
                    continue;
                };

                // Rename fullpath to realpath
                let leaf = TreeEntry::new(Rc::default(), self.null_oid);
                if !self.tree_content_remove(orig_root, &fullpath, Some(&leaf), false) {
                    die!("failed to remove path {}", b(&fullpath));
                }
                let subtree = leaf.tree.take();
                self.tree_content_set(orig_root, &realpath, &leaf.oid[1].get(), leaf.mode[1].get(), subtree);
            } else if e.is_dir(1) {
                // This is a subdir that may contain note entries
                num_notes += self.change_note_fanout(orig_root, &e, &hex_oid, &fullpath, fanout);
            }
        }
        num_notes
    }

    fn parse_mapped_oid_hex<'a>(&self, hex: &'a [u8]) -> Option<(ObjectId, &'a [u8])> {
        let oid = get_oid_hex_any(hex)?;
        let end = &hex[oid.algo().hexsz()..];
        match self.sub_oid_map.borrow().get(&oid) {
            Some(to) => Some((*to, end)),
            // No such object? If we're using the same algorithm, pass it through.
            None => (oid.algo() == self.r.hash_algo()).then_some((oid, end)),
        }
    }

    /// `parse_mark_ref()`: given a string that starts with `:`, parses a mark
    /// reference:
    ///
    ///   idnum ::= ':' bigint;
    ///
    /// Returns what follows the value.
    fn parse_mark_ref<'a>(&self, p: &'a [u8]) -> (u64, &'a [u8]) {
        let (mark, len) = strtoumax(&p[1..], 10);
        if len == 0 {
            die!("no value after ':' in mark: {}", b(&self.text()));
        }
        (mark, &p[1 + len..])
    }

    /// `parse_mark_ref_eol()`: parses the mark reference, and complains if this
    /// is not the end of the string.
    fn parse_mark_ref_eol(&self, p: &[u8]) -> u64 {
        let (mark, end) = self.parse_mark_ref(p);
        if !end.is_empty() {
            die!("garbage after mark: {}", b(&self.text()));
        }
        mark
    }

    /// `parse_mark_ref_space()`: parses the mark reference, demanding a trailing
    /// space. Returns what follows the space.
    fn parse_mark_ref_space<'a>(&self, p: &'a [u8]) -> (u64, &'a [u8]) {
        let (mark, end) = self.parse_mark_ref(p);
        let Some(end) = end.strip_prefix(b" ") else { die!("missing space after mark: {}", b(&self.text())) };
        (mark, end)
    }

    /// `parse_path()`: the path can either be quoted with escape sequences or
    /// unquoted without escape sequences. Unquoted strings may contain spaces
    /// only if it is the last field; otherwise, it stops parsing at the first
    /// space. Returns what follows as well.
    fn parse_path<'a>(&self, p: &'a [u8], is_last_field: bool, field: &str) -> (Vec<u8>, &'a [u8]) {
        if p.first() == Some(&b'"') {
            let Some((path, end)) = unquote_c_style(p) else { die!("invalid {}: {}", field, b(&self.text())) };
            if path.contains(&0) {
                die!("NUL in {}: {}", field, b(&self.text()));
            }
            return (path, end);
        }
        // Unless we are parsing the last field of a line,
        // SP is the end of this field.
        let len = if is_last_field { p.len() } else { p.iter().position(|&c| c == b' ').unwrap_or(p.len()) };
        (p[..len].to_vec(), &p[len..])
    }

    fn parse_path_eol(&self, p: &[u8], field: &str) -> Vec<u8> {
        let (path, end) = self.parse_path(p, true, field);
        if !end.is_empty() {
            die!("garbage after {}: {}", field, b(&self.text()));
        }
        path
    }

    fn parse_path_space<'a>(&self, p: &'a [u8], field: &str) -> (Vec<u8>, &'a [u8]) {
        let (path, end) = self.parse_path(p, false, field);
        let Some(end) = end.strip_prefix(b" ") else { die!("missing space after {}: {}", field, b(&self.text())) };
        (path, end)
    }

    /// Parses the `<dataref>` of a change: the name of the object, `None` for
    /// inline data, and the entry if there is one, followed by the rest.
    fn parse_dataref<'a>(&self, p: &'a [u8]) -> (Option<ObjectId>, Option<ObjectEntry>, &'a [u8]) {
        if p.first() == Some(&b':') {
            let (mark, p) = self.parse_mark_ref_space(p);
            let oe = self.object(self.find_mark(mark));
            (Some(oe.idx.oid), Some(oe), p)
        } else if let Some(p) = p.strip_prefix(b"inline ") {
            (None, None, p)
        } else {
            let Some((oid, end)) = self.parse_mapped_oid_hex(p) else {
                die!("invalid dataref: {}", b(&self.text()));
            };
            let oe = self.find_object(&oid).map(|oe| self.object(oe));
            let Some(p) = end.strip_prefix(b" ") else { die!("missing space after SHA1: {}", b(&self.text())) };
            (Some(oid), oe, p)
        }
    }

    fn file_change_m(&self, p: &[u8], branch: &Branch) {
        let Some((mut mode, p)) = parse_mode(p) else { die!("corrupt mode: {}", b(&self.text())) };
        match u32::from(mode) {
            0o644 | 0o755 => mode |= S_IFREG as u16,
            0o100644 | 0o100755 | S_IFLNK | S_IFDIR | S_IFGITLINK => {}
            _ => die!("corrupt mode: {}", b(&self.text())),
        }
        let is_dir = s_isdir(mode.into());

        let (dataref, oe, p) = self.parse_dataref(p);
        let path = self.parse_path_eol(p, "path");

        // Git does not track empty, non-toplevel directories.
        if is_dir && dataref.is_some_and(|oid| oid.is_empty_tree()) && !path.is_empty() {
            self.tree_content_remove(&branch.branch_tree, &path, None, false);
            return;
        }

        let oid = if s_isgitlink(mode.into()) {
            let Some(oid) = dataref else { die!("Git links cannot be specified 'inline': {}", b(&self.text())) };
            if let Some(oe) = oe
                && oe.ty != ObjectType::Commit
            {
                die!("not a commit (actually a {}): {}", oe.ty.name(), b(&self.text()));
            }
            // Accept the sha1 without checking; it expected to be in
            // another repository.
            oid
        } else if let Some(oid) = dataref {
            let expected = if is_dir { ObjectType::Tree } else { ObjectType::Blob };
            let Some(ty) = oe.map(|oe| oe.ty).or_else(|| self.r.objects().object_type(&oid)) else {
                die!("{} not found: {}", if is_dir { tr!("tree") } else { tr!("blob") }, b(&self.text()));
            };
            if ty != expected {
                die!("not a {} (actually a {}): {}", expected.name(), ty.name(), b(&self.text()));
            }
            oid
        } else {
            if is_dir {
                die!("directories cannot be specified 'inline': {}", b(&self.text()));
            }
            loop {
                if !self.read_next_command() {
                    // Upstream goes on with an object name that was never set.
                    die!("EOF instead of inline data for path '{}'", b(&path));
                }
                match self.skip_prefix("cat-blob ") {
                    Some(v) => self.parse_cat_blob(&v),
                    None => break self.parse_and_store_blob(0),
                }
            }
        };

        if path.is_empty() {
            self.tree_content_replace(&branch.branch_tree, &oid, mode, None);
            return;
        }

        if !verify_path(&path, mode.into()) {
            die!("invalid path '{}'", b(&path));
        }
        self.tree_content_set(&branch.branch_tree, &path, &oid, mode, None);
    }

    fn file_change_d(&self, p: &[u8], branch: &Branch) {
        let path = self.parse_path_eol(p, "path");
        self.tree_content_remove(&branch.branch_tree, &path, None, true);
    }

    fn file_change_cr(&self, p: &[u8], branch: &Branch, rename: bool) {
        let (source, p) = self.parse_path_space(p, "source");
        let dest = self.parse_path_eol(p, "dest");

        let leaf = TreeEntry::new(Rc::default(), self.null_oid);
        if rename {
            self.tree_content_remove(&branch.branch_tree, &source, Some(&leaf), true);
        } else {
            self.tree_content_get(&branch.branch_tree, &source, &leaf, true);
        }
        let (oid, mode) = (leaf.oid[1].get(), leaf.mode[1].get());
        if mode == 0 {
            die!("path {} not in branch", b(&source));
        }
        if dest.is_empty() {
            // C "path/to/subdir" ""
            self.tree_content_replace(&branch.branch_tree, &oid, mode, leaf.tree.take());
            return;
        }
        if !verify_path(&dest, mode.into()) {
            die!("invalid path '{}'", b(&dest));
        }
        self.tree_content_set(&branch.branch_tree, &dest, &oid, mode, leaf.tree.take());
    }

    /// Dies unless there is such a commit, which is returned.
    fn peel_to_commit(&self, oid: &ObjectId, name: &[u8]) -> ObjectId {
        match self.r.objects().read_object_peeled(oid, ObjectType::Commit) {
            Some((oid, buf)) if buf.len() >= self.r.hash_algo().hexsz() + 6 => oid,
            _ => die!("not a valid commit: {}", b(name)),
        }
    }

    /// The commit that a mark refers to.
    fn find_commit_mark(&self, p: &[u8]) -> ObjectEntry {
        let mark = self.parse_mark_ref_eol(p);
        let oe = self.object(self.find_mark(mark));
        if oe.ty != ObjectType::Commit {
            die!("mark :{} not a commit", mark);
        }
        oe
    }

    fn note_change_n(&self, p: &[u8], branch: &Branch, old_fanout: &mut u8) {
        let root = &branch.branch_tree;
        // When loading a branch, we don't traverse its tree to count the real
        // number of notes (too expensive to do this for all non-note refs).
        // This means that recently loaded notes refs might incorrectly have
        // no notes, and consequently, old_fanout might be wrong.
        //
        // Fix this by traversing the tree and counting the number of notes
        // in that case. If the notes tree is truly empty, the
        // calculation should not take long.
        if branch.num_notes.get() == 0 && *old_fanout == 0 {
            // Invoke change_note_fanout() in "counting mode".
            branch.num_notes.set(self.change_note_fanout(root, root, b"", b"", 0xff));
            *old_fanout = convert_num_notes_to_fanout(branch.num_notes.get());
        }

        // Now parse the notemodify command.
        // <dataref> or 'inline'
        let (dataref, oe, p) = self.parse_dataref(p);

        // <commit-ish>
        let commit_oid = if let Some(s) = self.lookup_branch(p) {
            if s.oid.get().is_null() {
                die!("can't add a note on empty branch.");
            }
            s.oid.get()
        } else if p.first() == Some(&b':') {
            self.find_commit_mark(p).idx.oid
        } else if let Some(oid) = repo_get_oid(self.r, p) {
            self.peel_to_commit(&oid, p)
        } else {
            die!("invalid ref name or SHA1 expression: {}", b(p));
        };

        let oid = match dataref {
            None => {
                self.read_next_command();
                self.parse_and_store_blob(0)
            }
            Some(oid) => {
                if oe.is_some() || !oid.is_null() {
                    let Some(ty) = oe.map(|oe| oe.ty).or_else(|| self.r.objects().object_type(&oid)) else {
                        die!("blob not found: {}", b(&self.text()));
                    };
                    if ty != ObjectType::Blob {
                        die!("not a blob (actually a {}): {}", ty.name(), b(&self.text()));
                    }
                }
                oid
            }
        };

        let hex = commit_oid.to_string();
        let path = construct_path_with_fanout(hex.as_bytes(), *old_fanout);
        if self.tree_content_remove(root, &path, None, false) {
            branch.num_notes.set(branch.num_notes.get().wrapping_sub(1));
        }

        if oid.is_null() {
            return; // nothing to insert
        }

        branch.num_notes.set(branch.num_notes.get().wrapping_add(1));
        let new_fanout = convert_num_notes_to_fanout(branch.num_notes.get());
        let path = construct_path_with_fanout(hex.as_bytes(), new_fanout);
        self.tree_content_set(root, &path, &oid, 0o100644, None);
    }

    fn file_change_deleteall(&self, branch: &Branch) {
        branch.branch_tree.clear_oid(0);
        branch.branch_tree.clear_oid(1);
        self.load_tree(&branch.branch_tree);
        branch.num_notes.set(0);
    }

    fn parse_from_commit(&self, branch: &Branch, buf: Option<Vec<u8>>) {
        let hexsz = self.r.hash_algo().hexsz();
        let Some(buf) = buf.filter(|buf| buf.len() >= hexsz + 6) else {
            die!("not a valid commit: {}", branch.oid.get());
        };
        let Some(oid) = buf.strip_prefix(b"tree ").and_then(|hex| get_oid_hex(hex, self.r.hash_algo())) else {
            die!("the commit {} is corrupt", branch.oid.get());
        };
        branch.branch_tree.oid[1].set(oid);
        branch.branch_tree.oid[0].set(oid);
    }

    fn parse_from_existing(&self, branch: &Branch) {
        let mut oid = branch.oid.get();
        if oid.is_null() {
            branch.branch_tree.clear_oid(0);
            branch.branch_tree.clear_oid(1);
            return;
        }
        let mut e = self.find_object(&oid).map(|e| self.object(e));
        while e.is_some_and(|e| e.ty == ObjectType::Tag) {
            e = self.dereference(e, &mut oid);
        }
        branch.oid.set(oid);

        let buf = match e {
            Some(e) if e.ty == ObjectType::Commit && e.pack_id != MAX_PACK_ID => self.gfi_unpack_entry(&e),
            _ => self.r.objects().read_object_peeled(&oid, ObjectType::Commit).map(|(oid, buf)| {
                branch.oid.set(oid);
                buf
            }),
        };
        self.parse_from_commit(branch, buf);
    }

    fn parse_objectish(&self, branch: &Branch, objectish: &[u8]) {
        let root = &branch.branch_tree;
        let oid = root.oid[1].get();

        if let Some(s) = self.lookup_branch(objectish) {
            if std::ptr::eq(s, branch) {
                die!("can't create a branch from itself: {}", b(&branch.name));
            }
            let t = s.branch_tree.oid[1].get();
            branch.oid.set(s.oid.get());
            root.oid[0].set(t);
            root.oid[1].set(t);
        } else if objectish.first() == Some(&b':') {
            let oe = self.find_commit_mark(objectish);
            if branch.oid.get() != oe.idx.oid {
                branch.oid.set(oe.idx.oid);
                if oe.pack_id != MAX_PACK_ID {
                    self.parse_from_commit(branch, self.gfi_unpack_entry(&oe));
                } else {
                    self.parse_from_existing(branch);
                }
            }
        } else if let Some(oid) = repo_get_oid(self.r, objectish) {
            branch.oid.set(oid);
            self.parse_from_existing(branch);
            if branch.oid.get().is_null() {
                branch.delete.set(true);
            }
        } else {
            die!("invalid ref name or SHA1 expression: {}", b(objectish));
        }

        if oid != root.oid[1].get() {
            root.set_content(None);
        }

        self.read_next_command();
    }

    fn parse_from(&self, branch: &Branch) {
        if let Some(from) = self.skip_prefix("from ") {
            self.parse_objectish(branch, &from);
        }
    }

    fn parse_merge(&self) -> Vec<ObjectId> {
        let mut list = Vec::new();
        while let Some(from) = self.skip_prefix("merge ") {
            list.push(if let Some(s) = self.lookup_branch(&from) {
                s.oid.get()
            } else if from.first() == Some(&b':') {
                self.find_commit_mark(&from).idx.oid
            } else if let Some(oid) = repo_get_oid(self.r, &from) {
                self.peel_to_commit(&oid, &from)
            } else {
                die!("invalid ref name or SHA1 expression: {}", b(&from));
            });
            self.read_next_command();
        }
        list
    }

    fn parse_one_signature(&self, args: &[u8]) -> SignatureData {
        let Some(space) = args.iter().position(|&c| c == b' ') else {
            die!("expected gpgsig format: 'gpgsig <hash-algo> <signature-format>', got 'gpgsig {}'", b(args));
        };
        let (hash_algo, sig_format) = (&args[..space], &args[space + 1..]);

        // Validate hash algorithm
        if hash_algo != b"sha1" && hash_algo != b"sha256" {
            die!("unknown git hash algorithm in gpgsig: '{}'", b(hash_algo));
        }

        // Validate signature format
        if !valid_signature_format(sig_format) {
            die!("invalid signature format in gpgsig: '{}'", b(sig_format));
        }
        if sig_format == b"unknown" {
            warning!("'unknown' signature format in gpgsig");
        }

        // Read signature data
        self.read_next_command();
        SignatureData { hash_algo: hash_algo.to_vec(), data: self.parse_all_data() }
    }

    fn import_one_signature(
        &self,
        sig_sha1: &mut Option<SignatureData>,
        sig_sha256: &mut Option<SignatureData>,
        v: &[u8],
    ) {
        let sig = self.parse_one_signature(v);
        let (stored_sig, hash_type) =
            if sig.hash_algo == b"sha1" { (sig_sha1, "SHA-1") } else { (sig_sha256, "SHA-256") };
        if stored_sig.is_some() {
            warning!("multiple {} signatures found, ignoring additional signature", hash_type);
        } else {
            *stored_sig = Some(sig);
        }
    }

    fn handle_signature_if_invalid(
        &self,
        new_data: &mut Vec<u8>,
        sig_sha1: Option<&SignatureData>,
        sig_sha256: Option<&SignatureData>,
        msg: &[u8],
        mode: SignMode,
    ) {
        // Check signature in a temporary commit buffer
        let mut tmp_buf = new_data.clone();
        finalize_commit_buffer(&mut tmp_buf, sig_sha1, sig_sha256, msg);
        let mut signature_check = SignatureCheck::default();
        if verify_commit_buffer(&tmp_buf, &mut signature_check) {
            *new_data = tmp_buf;
            return;
        }

        if mode == SignMode::AbortIfInvalid {
            die!("aborting due to invalid signature");
        }

        warn_invalid_signature(&signature_check, msg, mode);

        if mode == SignMode::SignIfInvalid {
            // NEEDSWORK: To properly support interoperability mode
            // when signing commit signatures, the commit buffer
            // must be provided in both the repository and
            // compatibility object formats. As currently
            // implemented, only the repository object format is
            // considered meaning compatibility signatures cannot be
            // generated. Thus, attempting to sign commit signatures
            // in interoperability mode is currently unsupported.
            if self.r.compat_hash_algo().is_some() {
                die!("signing commits in interoperability mode is unsupported");
            }

            let mut signature = Vec::new();
            let keyid = self.signed_commit_keyid.borrow().clone();
            let payload = c_str(&signature_check.payload);
            if sign_buffer(payload, &mut signature, keyid.as_deref(), SIGN_BUFFER_USE_DEFAULT_KEY) != 0 {
                die!("failed to sign commit object");
            }
            add_header_signature(new_data, &signature, self.r.hash_algo());
        }

        finalize_commit_buffer(new_data, None, None, msg);
    }

    fn parse_new_commit(&self, arg: &[u8]) {
        let branch = self.lookup_branch(arg).unwrap_or_else(|| self.new_branch(arg));
        let root = &branch.branch_tree;

        self.read_next_command();
        self.parse_mark();
        self.parse_original_identifier();
        let author = self.parse_ident("author ");
        let Some(committer) = self.parse_ident("committer ") else {
            die!("expected committer but didn't get one");
        };

        let (mut sig_sha1, mut sig_sha256) = (None, None);
        let mode = self.signed_commit_mode.get();
        while let Some(v) = self.skip_prefix("gpgsig ") {
            match mode {
                // First, modes that don't need the signature to be parsed
                SignMode::Abort => {
                    die!("encountered signed commit; use --signed-commits=<mode> to handle it")
                }
                SignMode::WarnStrip | SignMode::Strip => {
                    if mode == SignMode::WarnStrip {
                        warning!("stripping a commit signature");
                    }
                    // discard_one_signature()
                    self.read_next_command();
                    self.parse_all_data();
                }

                // Second, modes that parse the signature
                _ => {
                    if mode == SignMode::WarnVerbatim {
                        warning!("importing a commit signature verbatim");
                    }
                    self.import_one_signature(&mut sig_sha1, &mut sig_sha256, &v);
                }
            }
            self.read_next_command();
        }

        let encoding = self.skip_prefix("encoding ");
        if encoding.is_some() {
            self.read_next_command();
        }
        let msg = self.parse_all_data();
        self.read_next_command();
        self.parse_from(branch);
        let merge_list = self.parse_merge();

        // ensure the branch is active/loaded
        if root.content().is_none() || self.max_active_branches.get() == 0 {
            self.unload_one_branch();
            self.load_branch(branch);
        }

        let mut prev_fanout = convert_num_notes_to_fanout(branch.num_notes.get());

        // file_change*
        loop {
            let command = self.command();
            if command.is_empty() {
                break;
            }
            let line = c_str(&command);
            if let Some(v) = line.strip_prefix(b"M ") {
                self.file_change_m(v, branch);
            } else if let Some(v) = line.strip_prefix(b"D ") {
                self.file_change_d(v, branch);
            } else if let Some(v) = line.strip_prefix(b"R ") {
                self.file_change_cr(v, branch, true);
            } else if let Some(v) = line.strip_prefix(b"C ") {
                self.file_change_cr(v, branch, false);
            } else if let Some(v) = line.strip_prefix(b"N ") {
                self.note_change_n(v, branch, &mut prev_fanout);
            } else if line == b"deleteall" {
                self.file_change_deleteall(branch);
            } else if let Some(v) = line.strip_prefix(b"ls ") {
                self.parse_ls(v, Some(branch));
            } else if let Some(v) = line.strip_prefix(b"cat-blob ") {
                self.parse_cat_blob(v);
            } else {
                self.unread_command_buf.set(true);
                break;
            }
            if !self.read_next_command() {
                break;
            }
        }

        let new_fanout = convert_num_notes_to_fanout(branch.num_notes.get());
        if new_fanout != prev_fanout {
            branch.num_notes.set(self.change_note_fanout(root, root, b"", b"", new_fanout));
        }

        // build the tree and the commit
        self.store_tree(root);
        root.oid[0].set(root.oid[1].get());

        let mut new_data = xstrfmt!("tree {}\n", root.oid[1].get());
        let parent = Some(branch.oid.get()).filter(|oid| !oid.is_null());
        for oid in parent.iter().chain(&merge_list) {
            addf!(new_data, "parent {}\n", oid);
        }
        let author = author.as_ref().unwrap_or(&committer);
        addf!(new_data, "author {}\ncommitter {}\n", b(author), b(&committer));
        if let Some(encoding) = encoding {
            addf!(new_data, "encoding {}\n", b(&encoding));
        }

        let (sig_sha1, sig_sha256) = (sig_sha1.as_ref(), sig_sha256.as_ref());
        if matches!(mode, SignMode::StripIfInvalid | SignMode::SignIfInvalid | SignMode::AbortIfInvalid)
            && (sig_sha1.is_some() || sig_sha256.is_some())
        {
            self.handle_signature_if_invalid(&mut new_data, sig_sha1, sig_sha256, &msg, mode);
        } else {
            finalize_commit_buffer(&mut new_data, sig_sha1, sig_sha256, &msg);
        }

        let (oid, duplicate) = self.store_object(ObjectType::Commit, &mut new_data, None, self.next_mark.get());
        branch.oid.set(oid);
        if !duplicate {
            branch.pack_id.set(self.pack_id.get());
        }
        branch.last_commit.set(self.object_count_by_type[ObjectType::Commit as usize].get());
    }

    fn handle_tag_signature_if_invalid(&self, buf: &[u8], msg: &mut Vec<u8>, sig_offset: usize) {
        let mode = self.signed_tag_mode.get();
        let mut sigc = SignatureCheck {
            payload_type: PayloadType::Tag,
            payload: [buf, b"\n", &msg[..sig_offset]].concat(),
            ..Default::default()
        };
        if sigc.check(&msg[sig_offset..]) {
            return;
        }

        if mode == SignMode::AbortIfInvalid {
            die!("aborting due to invalid signature");
        }

        msg.truncate(sig_offset);

        if mode == SignMode::SignIfInvalid {
            let mut signature = Vec::new();
            let keyid = self.signed_tag_keyid.borrow().clone();
            if sign_buffer(&sigc.payload, &mut signature, keyid.as_deref(), SIGN_BUFFER_USE_DEFAULT_KEY) != 0 {
                die!("failed to sign tag object");
            }
            msg.extend_from_slice(&signature);
        }
    }

    fn handle_tag_signature(&self, buf: &[u8], msg: &mut Vec<u8>, name: &[u8]) {
        let sig_offset = parse_signed_buffer(msg);

        // If there is no signature, there is nothing to do.
        if sig_offset >= msg.len() {
            return;
        }

        match self.signed_tag_mode.get() {
            // First, modes that don't change anything: the signature will be
            // put into the imported tag.
            SignMode::WarnVerbatim => warning!("importing a tag signature verbatim for tag '{}'", b(name)),
            SignMode::Verbatim => {}

            // Second, modes that remove the signature
            mode @ (SignMode::WarnStrip | SignMode::Strip) => {
                if mode == SignMode::WarnStrip {
                    warning!("stripping a tag signature for tag '{}'", b(name));
                }
                // Truncate the buffer to remove the signature
                msg.truncate(sig_offset);
            }
            SignMode::AbortIfInvalid | SignMode::SignIfInvalid | SignMode::StripIfInvalid => {
                self.handle_tag_signature_if_invalid(buf, msg, sig_offset);
            }

            // Third, aborting modes
            SignMode::Abort => die!("encountered signed tag; use --signed-tags=<mode> to handle it"),
        }
    }

    fn parse_new_tag(&self, arg: &[u8]) {
        let t = Rc::new(Tag { name: arg.to_vec(), pack_id: Cell::new(0), oid: Cell::new(self.null_oid) });
        self.account(size_of::<Tag>() + arg.len());
        self.tags.borrow_mut().push(t.clone());
        self.read_next_command();
        self.parse_mark();

        // from ...
        let Some(from) = self.skip_prefix("from ") else {
            die!("expected 'from' command, got '{}'", b(&self.text()));
        };
        let (oid, ty) = if let Some(s) = self.lookup_branch(&from) {
            if s.oid.get().is_null() {
                die!("can't tag an empty branch.");
            }
            (s.oid.get(), ObjectType::Commit)
        } else if from.first() == Some(&b':') {
            let oe = self.object(self.find_mark(self.parse_mark_ref_eol(&from)));
            (oe.idx.oid, oe.ty)
        } else if let Some(oid) = repo_get_oid(self.r, &from) {
            let known = self.find_object(&oid).map(|oe| self.object(oe).ty);
            let Some(ty) = known.or_else(|| self.r.objects().object_type(&oid)) else {
                die!("not a valid object: {}", b(&from));
            };
            (oid, ty)
        } else {
            die!("invalid ref name or SHA1 expression: {}", b(&from));
        };
        self.read_next_command();

        // original-oid ...
        self.parse_original_identifier();

        // tagger ...
        let tagger = self.parse_ident("tagger ");

        // tag payload/message
        let mut msg = self.parse_all_data();

        // build the tag object
        let mut new_data = xstrfmt!("object {}\ntype {}\ntag {}\n", oid, ty.name(), b(&t.name));
        if let Some(tagger) = tagger {
            addf!(new_data, "tagger {}\n", b(&tagger));
        }

        self.handle_tag_signature(&new_data, &mut msg, &t.name);

        new_data.push(b'\n');
        new_data.extend_from_slice(&msg);

        let (oid, duplicate) = self.store_object(ObjectType::Tag, &mut new_data, None, self.next_mark.get());
        t.oid.set(oid);
        t.pack_id.set(if duplicate { MAX_PACK_ID } else { self.pack_id.get() });
    }

    fn parse_reset_branch(&self, arg: &[u8]) {
        let branch = match self.lookup_branch(arg) {
            Some(branch) => {
                branch.oid.set(self.null_oid);
                branch.branch_tree.clear_oid(0);
                branch.branch_tree.clear_oid(1);
                branch.branch_tree.set_content(None);
                branch
            }
            None => self.new_branch(arg),
        };
        self.read_next_command();
        self.parse_from(branch);
        if branch.delete.get()
            && let Some(tag_name) = branch.name.strip_prefix(b"refs/tags/")
        {
            // Elsewhere, we call dump_branches() before dump_tags(),
            // and dump_branches() will handle ref deletions first, so
            // in order to make sure the deletion actually takes effect,
            // we need to remove the tag from our list of tags to update.
            //
            // NEEDSWORK: replace list of tags with hashmap for faster
            // deletion?
            let mut tags = self.tags.borrow_mut();
            if let Some(i) = tags.iter().position(|t| t.name == tag_name) {
                tags.remove(i);
            }
        }
        if !self.command().is_empty() {
            self.unread_command_buf.set(true);
        }
    }

    fn cat_blob_write(&self, buf: &[u8]) {
        if !write_in_full(self.cat_blob_fd.get(), buf) {
            die_errno!("write to frontend failed");
        }
    }

    fn cat_blob(&self, oe: Option<ObjectEntry>, oid: &ObjectId) {
        let oe = oe.filter(|oe| oe.pack_id != MAX_PACK_ID);
        let (ty, buf) = match &oe {
            None => match self.r.objects().read_object(oid) {
                Some((ty, buf)) => (ty, Some(buf)),
                None => {
                    // Output based on batch_one_object() from cat-file.c.
                    self.cat_blob_write(&xstrfmt!("{} missing\n", oid));
                    return;
                }
            },
            Some(oe) => (oe.ty, self.gfi_unpack_entry(oe)),
        };

        let Some(buf) = buf else { die!("can't read object {}", oid) };
        if ty != ObjectType::Blob {
            die!("object {} is a {} but a blob was expected.", oid, ty.name());
        }

        // Write the header, the payload and the trailing newline with a
        // single call.
        let line = xstrfmt!("{} {} {}\n", oid, ty.name(), buf.len());
        if !writev_in_full(self.cat_blob_fd.get(), &mut [&line[..], &buf, b"\n"]) {
            die_errno!("write to frontend failed");
        }
        if let Some(oe) = oe
            && oe.pack_id == self.pack_id.get()
        {
            self.last_blob.offset.set(oe.idx.offset);
            *self.last_blob.data.borrow_mut() = buf;
            self.last_blob.depth.set(oe.depth);
        }
    }

    fn parse_get_mark(&self, p: &[u8]) {
        // get-mark SP <object> LF
        if p.first() != Some(&b':') {
            die!("not a mark: {}", b(p));
        }
        let oe = self.object(self.find_mark(self.parse_mark_ref_eol(p)));
        self.cat_blob_write(&xstrfmt!("{}\n", oe.idx.oid));
    }

    fn parse_cat_blob(&self, p: &[u8]) {
        // cat-blob SP <object> LF
        if p.first() == Some(&b':') {
            let oe = self.object(self.find_mark(self.parse_mark_ref_eol(p)));
            self.cat_blob(Some(oe), &oe.idx.oid);
            return;
        }
        let Some((oid, end)) = self.parse_mapped_oid_hex(p) else { die!("invalid dataref: {}", b(&self.text())) };
        if !end.is_empty() {
            die!("garbage after SHA1: {}", b(&self.text()));
        }
        self.cat_blob(self.find_object(&oid).map(|oe| self.object(oe)), &oid);
    }

    /// `dereference()`: peels one layer of a tag or commit. Changes the name to
    /// that of the result, and returns its entry if there is one.
    fn dereference(&self, oe: Option<ObjectEntry>, oid: &mut ObjectId) -> Option<ObjectEntry> {
        let oe = oe.unwrap_or_else(|| {
            let Some(ty) = self.r.objects().object_type(oid) else { die!("object not found: {}", oid) };
            // cache it!
            self.object(self.insert_existing_object(oid, ty))
        });
        let header = match oe.ty {
            ObjectType::Tree => return Some(oe), // easy case.
            ObjectType::Commit => "tree ",
            ObjectType::Tag => "object ",
            _ => die!("not a tree-ish: {}", b(&self.text())),
        };

        let buf = if oe.pack_id != MAX_PACK_ID {
            // in a pack being written
            self.gfi_unpack_entry(&oe)
        } else {
            self.r.objects().read_object(oid).map(|(_, buf)| buf)
        };
        let Some(buf) = buf else { die!("can't load object {}", oid) };

        // Peel one layer.
        match buf.get(header.len()..).and_then(|hex| get_oid_hex(hex, self.r.hash_algo())) {
            Some(peeled) => *oid = peeled,
            None if oe.ty == ObjectType::Tag => die!("invalid SHA1 in tag: {}", b(&self.text())),
            None => die!("invalid SHA1 in commit: {}", b(&self.text())),
        }
        self.find_object(oid).map(|oe| self.object(oe))
    }

    fn build_mark_map(&self) {
        let to = self.sub_marks_to.borrow();
        let mut sub_oid_map = KhOidMap::default();
        for fromp in self.sub_marks_from.borrow().iter() {
            let Some(from) = &fromp.util else {
                die!("missing from marks for submodule '{}'", b(&fromp.string));
            };
            let Some(to) = to.lookup(&fromp.string).and_then(|top| top.util.as_ref()) else {
                die!("missing to marks for submodule '{}'", b(&fromp.string));
            };
            from.for_each(0, &mut |mark, fromoid| {
                let tooid = to.find_or_die(mark);
                // We may have seen this object already.
                sub_oid_map.get_or_insert_with(fromoid, || tooid);
            });
        }
        *self.sub_oid_map.borrow_mut() = sub_oid_map;
    }

    /// `parse_treeish_dataref()`: the name of the tree and what follows.
    fn parse_treeish_dataref<'a>(&self, p: &'a [u8]) -> (ObjectId, &'a [u8]) {
        let (mut oid, mut e, p) = if p.first() == Some(&b':') {
            // <mark>
            let (mark, p) = self.parse_mark_ref_space(p);
            let e = self.object(self.find_mark(mark));
            (e.idx.oid, Some(e), p)
        } else {
            // <sha1>
            let Some((oid, end)) = self.parse_mapped_oid_hex(p) else {
                die!("invalid dataref: {}", b(&self.text()));
            };
            let e = self.find_object(&oid).map(|e| self.object(e));
            let Some(p) = end.strip_prefix(b" ") else { die!("missing space after tree-ish: {}", b(&self.text())) };
            (oid, e, p)
        };

        loop {
            if let Some(e) = e.filter(|e| e.ty == ObjectType::Tree) {
                return (e.idx.oid, p);
            }
            e = self.dereference(e, &mut oid);
        }
    }

    fn print_ls(&self, mode: u16, oid: &ObjectId, path: &[u8]) {
        // See show_tree().
        let ty = ObjectType::from_mode(mode.into());
        let mut line = if mode == 0 {
            // missing SP path LF
            b"missing ".to_vec()
        } else {
            // mode SP type SP object_name TAB path LF
            xstrfmt!("{:06o} {} {}\t", mode & !NO_DELTA, ty.name(), oid)
        };
        quote_c_style(path, &mut line, 0);
        line.push(b'\n');
        self.cat_blob_write(&line);
    }

    fn parse_ls(&self, p: &[u8], branch: Option<&Branch>) {
        let new_root;
        // ls SP (<tree-ish> SP)? <path>
        let (root, p) = if p.first() == Some(&b'"') {
            let Some(branch) = branch else { die!("not in a commit: {}", b(&self.text())) };
            (&branch.branch_tree, p)
        } else {
            let (oid, p) = self.parse_treeish_dataref(p);
            new_root = TreeEntry::new(Rc::default(), self.null_oid);
            new_root.oid[1].set(oid);
            if !oid.is_null() {
                new_root.mode[1].set(S_IFDIR as u16);
            }
            self.load_tree(&new_root);
            (&new_root, p)
        };
        let path = self.parse_path_eol(p, "path");
        let leaf = TreeEntry::new(Rc::default(), self.null_oid);
        self.tree_content_get(root, &path, &leaf, true);
        // A directory in preparation would have a sha1 of zero
        // until it is saved.  Save, for simplicity.
        if leaf.is_dir(1) {
            self.store_tree(&leaf);
        }

        self.print_ls(leaf.mode[1].get(), &leaf.oid[1].get(), &path);
    }

    fn checkpoint(&self) {
        CHECKPOINT_REQUESTED.store(false, Relaxed);
        if self.object_count.get() != 0 {
            self.cycle_packfile();
        }
        self.dump_branches();
        self.dump_tags();
        self.dump_marks();
    }

    fn parse_progress(&self) {
        {
            let mut out = stdout();
            out.write(&self.command());
            out.write(b"\n");
            out.flush();
        }
        skip_optional_lf();
    }

    fn parse_alias(&self) {
        skip_optional_lf();
        self.read_next_command();

        // mark ...
        self.parse_mark();
        if self.next_mark.get() == 0 {
            die!("expected 'mark' command, got {}", b(&self.text()));
        }

        // to ...
        let branch = Branch::new(b"(null)", self.null_oid);
        let Some(base) = self.skip_prefix("to ") else {
            die!("expected 'to' command, got {}", b(&self.text()));
        };
        self.parse_objectish(&branch, &base);
        // Upstream has an assertion as well.
        let e = self.find_object(&branch.oid.get()).expect("the alias refers to an object that was imported");
        self.insert_mark(self.next_mark.get(), e);
    }

    fn make_fast_import_path(&self, path: &[u8]) -> Vec<u8> {
        if !self.relative_marks_paths.get() || is_absolute_path(path) {
            return prefix_filename(self.prefix, path);
        }
        repo_git_path(self.r, [b"info/fast-import/", path].concat())
    }

    fn option_import_marks(&self, marks: &[u8], from_stream: bool, ignore_missing: bool) {
        if self.import_marks_file.borrow().is_some() {
            if from_stream {
                die!("only one import-marks command allowed per stream");
            }

            // read previous mark file
            if !self.import_marks_file_from_stream.get() {
                self.read_marks();
            }
        }

        let file = self.make_fast_import_path(marks);
        *self.import_marks_file.borrow_mut() = Some(file);
        self.import_marks_file_from_stream.set(from_stream);
        self.import_marks_file_ignore_missing.set(ignore_missing);
    }

    fn option_date_format(&self, fmt: &[u8]) {
        self.whenspec.set(match fmt {
            b"raw" => WhenspecType::Raw,
            b"raw-permissive" => WhenspecType::RawPermissive,
            b"rfc2822" => WhenspecType::Rfc2822,
            b"now" => WhenspecType::Now,
            _ => die!("unknown --date-format argument {}", b(fmt)),
        });
    }

    fn option_depth(&self, depth: &[u8]) {
        self.max_depth.set(ulong_arg("--depth", depth));
        if self.max_depth.get() > MAX_DEPTH {
            die!("--depth cannot exceed {}", MAX_DEPTH);
        }
    }

    fn option_active_branches(&self, branches: &[u8]) {
        self.max_active_branches.set(ulong_arg("--active-branches", branches));
    }

    fn option_export_marks(&self, marks: &[u8]) {
        let file = self.make_fast_import_path(marks);
        *self.export_marks_file.borrow_mut() = Some(file);
    }

    fn option_cat_blob_fd(&self, fd: &[u8]) {
        let n = ulong_arg("--cat-blob-fd", fd);
        let Ok(n) = i32::try_from(n) else { die!("--cat-blob-fd cannot exceed {}", i32::MAX) };
        self.cat_blob_fd.set(n);
    }

    fn option_export_pack_edges(&self, edges: &[u8]) {
        let name = prefix_filename(self.prefix, edges);
        if let Some(old) = self.pack_edges.take() {
            old.close();
        }
        let file = xfopen_write(&name, true);
        *self.pack_edges.borrow_mut() = Some(file);
    }

    fn option_rewrite_submodules(&self, arg: &[u8], list: &RefCell<StringList<MarkSet<ObjectId>>>) {
        let Some(colon) = arg.iter().position(|&c| c == b':') else {
            die!("expected format name:filename for submodule rewrite option");
        };
        let mut ms = MarkSet::new(0);

        let f = prefix_filename(self.prefix, &arg[colon + 1..]);
        let Some(mut fp) = fopen_read(&f) else { die_errno!("cannot read '{}'", b(&f)) };
        read_mark_file(&mut fp, |mark, oid| {
            if ms.insert(mark, oid) {
                self.marks_set_count.set(self.marks_set_count.get() + 1);
            }
        });

        list.borrow_mut().insert(&arg[..colon]).util = Some(ms);
    }

    fn option_max_pack_size(&self, arg: &[u8]) {
        let Some(mut v) = git_parse_ulong(arg) else {
            die!("--max-pack-size: argument must be a non-negative integer");
        };
        if v < 8192 {
            warning!("max-pack-size is now in bytes, assuming --max-pack-size={}m", v);
            v *= 1024 * 1024;
        } else if v < 1024 * 1024 {
            warning!("minimum max-pack-size is 1 MiB");
            v = 1024 * 1024;
        }
        self.max_packsize.set(v);
    }

    fn option_big_file_threshold(&self, arg: &[u8]) {
        let Some(v) = git_parse_ulong(arg) else {
            die!("--big-file-threshold: argument must be a non-negative integer");
        };
        self.r.set_big_file_threshold(v);
    }

    fn option_signed_commits(&self, arg: &[u8]) {
        let Some((mode, keyid)) = parse_sign_mode(arg) else {
            usagef!("unknown --signed-commits mode '{}'", b(arg));
        };
        self.signed_commit_mode.set(mode);
        if let Some(keyid) = keyid {
            *self.signed_commit_keyid.borrow_mut() = Some(keyid.to_vec());
        }
    }

    fn option_signed_tags(&self, arg: &[u8]) {
        let Some((mode, keyid)) = parse_sign_mode(arg) else {
            usagef!("unknown --signed-tags mode '{}'", b(arg));
        };
        self.signed_tag_mode.set(mode);
        if let Some(keyid) = keyid {
            *self.signed_tag_keyid.borrow_mut() = Some(keyid.to_vec());
        }
    }

    fn option_quiet(&self) {
        self.show_stats.set(false);
        self.quiet.set(true);
    }

    fn check_unsafe_option(&self, option: &str) {
        if !self.allow_unsafe_features.get() {
            die!("option '{}' forbidden in input without --allow-unsafe-features", option);
        }
    }

    /// `parse_one_option()`: false if it is unknown.
    fn parse_one_option(&self, option: &[u8]) -> bool {
        if let Some(arg) = option.strip_prefix(b"max-pack-size=") {
            self.option_max_pack_size(arg);
        } else if let Some(arg) = option.strip_prefix(b"big-file-threshold=") {
            self.option_big_file_threshold(arg);
        } else if let Some(arg) = option.strip_prefix(b"depth=") {
            self.option_depth(arg);
        } else if let Some(arg) = option.strip_prefix(b"active-branches=") {
            self.option_active_branches(arg);
        } else if let Some(arg) = option.strip_prefix(b"export-pack-edges=") {
            self.check_unsafe_option("export-pack-edges");
            self.option_export_pack_edges(arg);
        } else if let Some(arg) = option.strip_prefix(b"signed-commits=") {
            self.option_signed_commits(arg);
        } else if let Some(arg) = option.strip_prefix(b"signed-tags=") {
            self.option_signed_tags(arg);
        } else {
            match option {
                b"quiet" => self.option_quiet(),
                b"stats" => self.show_stats.set(true),
                b"allow-unsafe-features" => {} // already handled during early option parsing
                _ => return false,
            }
        }
        true
    }

    fn check_unsafe_feature(&self, feature: &[u8]) {
        if !self.allow_unsafe_features.get() {
            die!("feature '{}' forbidden in input without --allow-unsafe-features", b(feature));
        }
    }

    /// `parse_one_feature()`: false if it is unknown.
    fn parse_one_feature(&self, feature: &[u8]) -> bool {
        if let Some(arg) = feature.strip_prefix(b"date-format=") {
            self.option_date_format(arg);
        } else if let Some(arg) = feature.strip_prefix(b"import-marks=") {
            self.check_unsafe_feature(b"import-marks");
            self.option_import_marks(arg, true, false);
        } else if let Some(arg) = feature.strip_prefix(b"import-marks-if-exists=") {
            self.check_unsafe_feature(b"import-marks-if-exists");
            self.option_import_marks(arg, true, true);
        } else if let Some(arg) = feature.strip_prefix(b"export-marks=") {
            self.check_unsafe_feature(feature);
            self.option_export_marks(arg);
        } else if let Some(arg) = feature.strip_prefix(b"rewrite-submodules-to=") {
            self.check_unsafe_feature(b"rewrite-submodules-to");
            self.option_rewrite_submodules(arg, &self.sub_marks_to);
        } else if let Some(arg) = feature.strip_prefix(b"rewrite-submodules-from=") {
            self.check_unsafe_feature(b"rewrite-submodules-from");
            self.option_rewrite_submodules(arg, &self.sub_marks_from);
        } else {
            match feature {
                // Don't die - this feature is supported
                b"alias" | b"get-mark" | b"cat-blob" | b"notes" | b"ls" => {}
                b"relative-marks" => self.relative_marks_paths.set(true),
                b"no-relative-marks" => self.relative_marks_paths.set(false),
                b"done" => self.require_explicit_termination.set(true),
                b"force" => self.force_update.set(true),
                _ => return false,
            }
        }
        true
    }

    fn parse_feature(&self, feature: &[u8]) {
        if self.seen_data_command.get() {
            die!("got feature command '{}' after data command", b(feature));
        }
        if !self.parse_one_feature(feature) {
            die!("this version of fast-import does not support feature {}.", b(feature));
        }
    }

    fn parse_option(&self, option: &[u8]) {
        if self.seen_data_command.get() {
            die!("got option command '{}' after data command", b(option));
        }
        if !self.parse_one_option(option) {
            die!("this version of fast-import does not support option: {}", b(option));
        }
    }

    fn git_pack_config(&self) {
        if let Some(max_depth) = self.r.config_get_ulong("pack.depth") {
            self.max_depth.set(max_depth.min(MAX_DEPTH));
        }
        if let Some(version) = self.r.config_get_int("pack.indexversion") {
            let version = version as u32;
            self.pack_idx_opts.borrow_mut().version = version;
            if version > 2 {
                error!(raw "bad pack.indexVersion={}", version);
                git_die_config(self.r, b"pack.indexversion");
            }
        }
        if let Some(packsizelimit) = self.r.config_get_ulong("pack.packsizelimit") {
            self.max_packsize.set(packsizelimit);
        }

        let limit =
            self.r.config_get_int("fastimport.unpacklimit").or_else(|| self.r.config_get_int("transfer.unpacklimit"));
        if let Some(limit) = limit {
            self.unpack_limit.set(limit);
        }

        repo_config(Some(self.r), &mut git_default_config);
    }

    fn options(&self) -> &[Opt<'static>] {
        self.options.get().unwrap_or_else(|| BUG!("no options"))
    }

    fn parse_argv(&self) {
        let mut args = self.args.clone();
        parse_options(&mut args, self.prefix, self.options(), FAST_IMPORT_USAGE, PARSE_OPT_KEEP_ARGV0);
        if args.len() > 1 {
            usage_with_options(FAST_IMPORT_USAGE, self.options());
        }

        self.seen_data_command.set(true);
        if self.import_marks_file.borrow().is_some() {
            self.read_marks();
        }
        self.build_mark_map();
    }

    /// An option whose argument is passed to a function.
    fn callback(
        &'static self,
        long: &'static str,
        argh: &'static str,
        help: &'static str,
        f: impl Fn(&FastImport, &[u8]) + 'static,
    ) -> Opt<'static> {
        opt_callback(0, long, argh, help, move |_, arg, unset| {
            bug_on_opt_neg(unset);
            f(self, arg.unwrap_or_default());
            0
        })
        .flags(PARSE_OPT_NONEG)
    }

    fn all_options(&'static self) -> Vec<Opt<'static>> {
        let unsafe_help = "allow unsafe mark commands from the stream";
        let relative_help = "are --(import|export)-marks= paths relative to '.git/info/fast-import'?";
        vec![
            opt_group("Common"),
            self.callback("date-format", "fmt", "format of the commit/tag dates", FastImport::option_date_format),
            opt_bool(0, "stats", &self.show_stats, "display some basic statistics (objects, packfiles and memory)")
                .flags(PARSE_OPT_NONEG),
            self.callback("quiet", "", "disable the output shown by --stats", |s, _| s.option_quiet())
                .flags(PARSE_OPT_NOARG),
            opt_bool(0, "force", &self.force_update, "force updating modified existing branches")
                .flags(PARSE_OPT_NONEG),
            opt_bool(0, "done", &self.require_explicit_termination, "require a terminating 'done' command")
                .flags(PARSE_OPT_NONEG),
            self.callback(
                "max-pack-size",
                "n",
                "maximum size of each output pack file",
                FastImport::option_max_pack_size,
            ),
            self.callback(
                "big-file-threshold",
                "n",
                "maximum size of a blob that will be deltified",
                FastImport::option_big_file_threshold,
            ),
            self.callback("depth", "n", "maximum delta depth", FastImport::option_depth),
            self.callback(
                "active-branches",
                "n",
                "maximum number of branches to maintain active",
                FastImport::option_active_branches,
            ),
            opt_group("Marks"),
            self.callback("import-marks", "file", "import marks from <file>", |s, arg| {
                s.option_import_marks(arg, false, false);
            }),
            self.callback("import-marks-if-exists", "file", "import marks from <file> if it exists", |s, arg| {
                s.option_import_marks(arg, false, true);
            }),
            self.callback("export-marks", "file", "dump marks to <file>", FastImport::option_export_marks),
            opt_bool(0, "relative-marks", &self.relative_marks_paths, relative_help),
            opt_group("Submodule rewrite"),
            self.callback(
                "rewrite-submodules-from",
                "name:filename",
                "rewrite object IDs for submodule <name> from <filename>",
                |s, arg| s.option_rewrite_submodules(arg, &s.sub_marks_from),
            ),
            self.callback(
                "rewrite-submodules-to",
                "name:filename",
                "rewrite object IDs for submodule <name> to <filename>",
                |s, arg| s.option_rewrite_submodules(arg, &s.sub_marks_to),
            ),
            opt_group("Signing"),
            self.callback("signed-commits", "mode", "how to handle signed commits", FastImport::option_signed_commits),
            self.callback("signed-tags", "mode", "how to handle signed tags", FastImport::option_signed_tags),
            opt_hidden_group("Advanced"),
            opt_bool(0, "allow-unsafe-features", &self.allow_unsafe_features, unsafe_help)
                .flags(PARSE_OPT_HIDDEN | PARSE_OPT_NONEG | PARSE_OPT_EARLY),
            self.callback(
                "export-pack-edges",
                "file",
                "dump edge commits to <file>",
                FastImport::option_export_pack_edges,
            )
            .flags(PARSE_OPT_HIDDEN),
            self.callback(
                "cat-blob-fd",
                "fd",
                "write some responses to <fd> instead of stdout",
                FastImport::option_cat_blob_fd,
            )
            .flags(PARSE_OPT_HIDDEN),
        ]
    }

    fn print_stats(&self) {
        const LINE: &str = "---------------------------------------------------------------------";
        let total = |counts: &Counts| counts.iter().map(Cell::get).sum::<u64>();
        let (total_count, duplicate_count) = (total(&self.object_count_by_type), total(&self.duplicate_count_by_type));
        eprintf!("{} statistics:\n{}\n", b(&self.args[0]), LINE);
        eprintf!("Alloc'd objects: {:10}\n", self.alloc_count.get());
        eprintf!("Total objects:   {:10} ({:10} duplicates                  )\n", total_count, duplicate_count);
        for (name, ty) in [
            ("blobs  ", ObjectType::Blob),
            ("trees  ", ObjectType::Tree),
            ("commits", ObjectType::Commit),
            ("tags   ", ObjectType::Tag),
        ] {
            let i = ty as usize;
            eprintf!(
                "      {}:   {:10} ({:10} duplicates {:10} deltas of {:10} attempts)\n",
                name,
                self.object_count_by_type[i].get(),
                self.duplicate_count_by_type[i].get(),
                self.delta_count_by_type[i].get(),
                self.delta_count_attempts_by_type[i].get()
            );
        }
        eprintf!("Total branches:  {:10} ({:10} loads     )\n", self.branch_count.get(), self.branch_load_count.get());
        let marks_size = (1u64 << self.marks.borrow().shift).wrapping_mul(MARKS_PER_SET as u64);
        eprintf!("      marks:     {:10} ({:10} unique    )\n", marks_size, self.marks_set_count.get());
        eprintf!("      atoms:     {:10}\n", self.atom_table.borrow().len());

        // These are the sizes of our own structures.
        let tree_entry_allocd = TREE_ENTRIES.get().1.next_multiple_of(TREE_ENTRY_ALLOC) * size_of::<TreeEntry>();
        let pools = tree_entry_allocd + self.pool_alloc.get();
        let objects = self.alloc_count.get() * size_of::<ObjectEntry>();
        eprintf!("Memory total:    {:10} KiB\n", (pools + objects) / 1024);
        eprintf!("       pools:    {:10} KiB\n", pools / 1024);
        eprintf!("     objects:    {:10} KiB\n{}\n", objects / 1024, LINE);
        pack_report(self.r);
        eprintf!("{}\n\n", LINE);
    }
}

pub fn cmd_fast_import(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let s: &'static FastImport = Box::leak(Box::new(FastImport {
        r,
        null_oid: r.null_oid(),
        max_depth: Cell::new(50),
        max_packsize: Cell::new(0),
        unpack_limit: Cell::new(100),
        force_update: Cell::new(false),
        alloc_count: Cell::new(0),
        marks_set_count: Cell::new(0),
        object_count_by_type: Counts::default(),
        duplicate_count_by_type: Counts::default(),
        delta_count_by_type: Counts::default(),
        delta_count_attempts_by_type: Counts::default(),
        object_count: Cell::new(0),
        branch_count: Cell::new(0),
        branch_load_count: Cell::new(0),
        failure: Cell::new(false),
        pack_edges: RefCell::default(),
        show_stats: Cell::new(true),
        quiet: Cell::new(false),
        signed_tag_mode: Cell::new(SignMode::Verbatim),
        signed_commit_mode: Cell::new(SignMode::Verbatim),
        signed_commit_keyid: RefCell::default(),
        signed_tag_keyid: RefCell::default(),
        pool_alloc: Cell::new(0),
        atom_table: RefCell::default(),
        pack_idx_opts: RefCell::default(),
        pack_id: Cell::new(0),
        pack_file: RefCell::default(),
        pack_data: Cell::new(None),
        all_packs: RefCell::default(),
        pack_size: Cell::new(0),
        blocks: RefCell::default(),
        object_table: RefCell::default(),
        marks: RefCell::new(MarkSet::new(0)),
        export_marks_file: RefCell::default(),
        import_marks_file: RefCell::default(),
        import_marks_file_from_stream: Cell::new(false),
        import_marks_file_ignore_missing: Cell::new(false),
        import_marks_file_done: Cell::new(false),
        relative_marks_paths: Cell::new(false),
        last_blob: LastObject::new(false),
        max_active_branches: Cell::new(5),
        branch_table: RefCell::new(vec![Vec::new(); BRANCH_TABLE_SZ]),
        active_branches: RefCell::default(),
        tags: RefCell::default(),
        whenspec: Cell::new(WhenspecType::Raw),
        command_buf: RefCell::default(),
        unread_command_buf: Cell::new(false),
        stdin_eof: Cell::new(false),
        cmd_hist: RefCell::default(),
        next_mark: Cell::new(0),
        require_explicit_termination: Cell::new(false),
        sub_marks_from: RefCell::new(StringList::new()),
        sub_marks_to: RefCell::new(StringList::new()),
        sub_oid_map: RefCell::default(),
        cat_blob_fd: Cell::new(libc::STDOUT_FILENO),
        zombie: Cell::new(false),
        running: Cell::new(false),
        args,
        prefix,
        seen_data_command: Cell::new(false),
        allow_unsafe_features: Cell::new(false),
        options: OnceCell::new(),
    }));
    let options = s.options.get_or_init(|| s.all_options());

    show_usage_with_options_if_asked(&s.args, FAST_IMPORT_USAGE, options);

    s.git_pack_config();
    s.alloc_objects();

    // We don't parse most options until after we've seen the set of
    // "feature" lines at the start of the stream (which allows the command
    // line to override stream data). But we must do an early parse of any
    // command-line options that impact how we interpret the feature lines.
    //
    // The scan uses the same options as parse_options(), so the
    // two agree on which options take a value and on abbreviations. In
    // case of doubt, the scan stops early, so unsafe features are then
    // refused rather than wrongly allowed.
    //
    // EARLY_SCAN_STOP_AT_NON_OPTION is passed even though parse_options()
    // is not called with PARSE_OPT_STOP_AT_NON_OPTION, as any non-option
    // argument makes parse_argv() reject the command line, and the stream
    // should not have been processed with unsafe features by then.
    early_scan_options(&s.args[1..], options, EARLY_SCAN_STOP_AT_NON_OPTION, |option, _, unset, _| {
        if option.long() == b"allow-unsafe-features" {
            s.allow_unsafe_features.set(!unset);
        }
        false
    });

    s.start_packfile();
    STATE.set(Some(s));
    set_die_routine(Some(die_nicely));
    set_checkpoint_signal();
    while s.read_next_command() {
        let command = s.command();
        let line = c_str(&command);
        if line == b"blob" {
            s.parse_new_blob();
        } else if let Some(v) = line.strip_prefix(b"commit ") {
            s.parse_new_commit(v);
        } else if let Some(v) = line.strip_prefix(b"tag ") {
            s.parse_new_tag(v);
        } else if let Some(v) = line.strip_prefix(b"reset ") {
            s.parse_reset_branch(v);
        } else if let Some(v) = line.strip_prefix(b"ls ") {
            s.parse_ls(v, None);
        } else if let Some(v) = line.strip_prefix(b"cat-blob ") {
            s.parse_cat_blob(v);
        } else if let Some(v) = line.strip_prefix(b"get-mark ") {
            s.parse_get_mark(v);
        } else if line == b"checkpoint" {
            CHECKPOINT_REQUESTED.store(true, Relaxed);
            skip_optional_lf();
        } else if line == b"done" {
            break;
        } else if line == b"alias" {
            s.parse_alias();
        } else if line.starts_with(b"progress ") {
            s.parse_progress();
        } else if let Some(v) = line.strip_prefix(b"feature ") {
            s.parse_feature(v);
        } else if let Some(v) = line.strip_prefix(b"option git ") {
            s.parse_option(v);
        } else if !line.starts_with(b"option ") {
            // Non-git options are ignored.
            die!("unsupported command: {}", b(line));
        }

        if CHECKPOINT_REQUESTED.load(Relaxed) {
            s.checkpoint();
        }
    }

    // argv hasn't been parsed yet, do so
    if !s.seen_data_command.get() {
        s.parse_argv();
    }

    if s.require_explicit_termination.get() && stdin().eof() {
        die!("stream ends early");
    }

    s.end_packfile();

    s.dump_branches();
    s.dump_tags();
    s.unkeep_all_packs();
    s.dump_marks();

    if let Some(pack_edges) = s.pack_edges.take() {
        pack_edges.close();
    }

    if s.show_stats.get() {
        s.print_stats();
    }

    i32::from(s.failure.get())
}
