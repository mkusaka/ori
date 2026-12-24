//! `git grep`. Ported from builtin/grep.c.
//!
//! Copyright (c) 2006 Junio C Hamano
//!
//! Worker threads read and search files and objects. The main thread looks for
//! them, and for their attributes; it also converts text. While there are
//! workers, it takes the lock of the object database for all that uses this
//! database, unless the function that it calls does so.

use crate::abspath::{is_dir_sep, prefix_filename_except_for_dash};
use crate::alloc::ObjectRef;
use crate::color::{GitColorbool, git_color_config, git_config_colorbool};
use crate::config::{KeyValueInfo, git_config_bool, git_config_int, repo_config};
use crate::cstdlib::{c_str, strtol};
use crate::dir::{DIR_NO_GITLINKS, DirStruct, fill_directory, match_pathspec, submodule_path_match};
use crate::environment::git_default_config;
use crate::grep::*;
use crate::hash::ObjectId;
use crate::object::{ObjectArray, ObjectArrayEntry, ObjectType, s_isdir, s_isgitlink};
use crate::object_name::{GET_OID_RECORD_PATH, get_oid_with_context};
use crate::odb::{disable_obj_read_lock, enable_obj_read_lock, obj_read_lock, obj_read_unlock};
use crate::oidset::OidSet;
use crate::pager::{git_pager, setup_pager};
use crate::parse_options::*;
use crate::path::relative_path;
use crate::pathspec::{PATHSPEC_MAXDEPTH_VALID, PATHSPEC_PREFER_CWD, Pathspec, parse_pathspec};
use crate::promisor_remote::{promisor_remote_get_direct, repo_has_promisor_remote};
use crate::quote::{quote_c_style, quote_path};
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, run_command};
use crate::setup::{have_repository, setup_git_directory, setup_work_tree, verify_filename, verify_non_filename};
use crate::submodule::is_submodule_active;
use crate::submodule_config::{gitmodules_config_oid, repo_read_gitmodules};
use crate::tag::deref_tag;
use crate::thread_utils::online_cpus;
use crate::tree_walk::{Interesting, TreeDesc, tree_entry_interesting};
use crate::usage::{b, io_strerror};
use crate::wrapper::{fopen_read, s_isreg};
use crate::write_or_die::write_or_die;
use crate::{stdio, strbuf};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

const GREP_USAGE: &[&str] = &["git grep [<options>] [-e] <pattern> [<rev>...] [[--] <path>...]"];

const DEFAULT_PAGER: &[u8] = b"dummy";

enum WorkState {
    Waiting(GrepSource<'static>),
    Running,
    /// The output
    Done(Vec<u8>),
}

/// We use one producer thread and `num_threads` consumer threads. The producer
/// adds sources to `todo` and the consumers pick them from the same queue.
struct Work {
    /// Work items whose results are not written yet, in the order of output. The
    /// first `started` ones have been picked up by a consumer thread.
    todo: VecDeque<WorkState>,
    started: usize,
    /// The number of items that were removed from `todo`
    written: usize,
    /// Has all work been added?
    all_work_added: bool,
    skip_first_line: bool,
}

const TODO_SIZE: usize = 128;

struct Shared {
    work: Mutex<Work>,
    /// Signalled when a new item is added to `todo`.
    cond_add: Condvar,
    /// Signalled when the result from one item is written to stdout.
    cond_write: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add_work(&self, gs: GrepSource<'static>) {
        let mut work = self.lock();
        while work.todo.len() >= TODO_SIZE - 1 {
            work = self.cond_write.wait(work).unwrap_or_else(|e| e.into_inner());
        }
        work.todo.push_back(WorkState::Waiting(gs));
        self.cond_add.notify_one();
    }

    /// The next source and its number; `None` if there will not be any more.
    fn get_work(&self) -> Option<(usize, GrepSource<'static>)> {
        let mut work = self.lock();
        while work.started == work.todo.len() && !work.all_work_added {
            work = self.cond_add.wait(work).unwrap_or_else(|e| e.into_inner());
        }
        let at = work.started;
        let WorkState::Waiting(gs) = std::mem::replace(work.todo.get_mut(at)?, WorkState::Running) else {
            BUG!("work item started twice");
        };
        work.started += 1;
        Some((work.written + at, gs))
    }

    fn work_done(&self, nr: usize, out: Vec<u8>) {
        let mut work = self.lock();
        let at = nr - work.written;
        work.todo[at] = WorkState::Done(out);
        let mut progress = false;
        while matches!(work.todo.front(), Some(WorkState::Done(_))) {
            let Some(WorkState::Done(out)) = work.todo.pop_front() else { break };
            work.started -= 1;
            work.written += 1;
            progress = true;
            let mut p = &out[..];
            if p.is_empty() {
                continue;
            }
            // Skip the leading hunk mark of the first file.
            if work.skip_first_line {
                p = &p[p.iter().position(|&c| c == b'\n').map_or(p.len(), |nl| nl + 1)..];
                work.skip_first_line = false;
            }
            write_or_die(1, p);
        }
        if progress {
            self.cond_write.notify_one();
        }
    }
}

struct Threads {
    shared: Arc<Shared>,
    handles: Vec<JoinHandle<bool>>,
}

impl Threads {
    fn start(opt: &mut GrepParams, num_threads: i32, skip_first_line: bool) -> Threads {
        let work = Work { todo: VecDeque::new(), started: 0, written: 0, all_work_added: false, skip_first_line };
        let shared = Arc::new(Shared { work: Mutex::new(work), cond_add: Condvar::new(), cond_write: Condvar::new() });
        enable_obj_read_lock();
        compile_grep_patterns(opt);
        let start = |_| {
            let (shared, mut opt) = (shared.clone(), opt.clone());
            let run = move || {
                let mut hit = false;
                while let Some((nr, mut gs)) = shared.get_work() {
                    opt.output = Some(Vec::new());
                    hit |= grep_prepared_source(&mut opt, &mut gs);
                    drop(gs);
                    shared.work_done(nr, opt.output.take().unwrap_or_default());
                }
                hit
            };
            std::thread::Builder::new()
                .spawn(run)
                .unwrap_or_else(|err| die!("grep: failed to create thread: {}", io_strerror(&err)))
        };
        let handles = (0..num_threads).map(start).collect();
        Threads { shared, handles }
    }

    fn wait_all(self) -> bool {
        self.shared.lock().all_work_added = true;
        // Wake up all the consumer threads so they can see that there
        // is no more work to do.
        self.shared.cond_add.notify_all();
        let hits = self.handles.into_iter().map(|thread| thread.join().unwrap_or_else(|_| BUG!("thread died")));
        let hit = hits.fold(false, |hit, h| hit | h);
        disable_obj_read_lock();
        hit
    }
}

/// What does not change while searching
struct Grep<'a> {
    prefix: Option<&'a [u8]>,
    recurse_submodules: bool,
    pathspec: Pathspec,
    threads: Option<Threads>,
}

fn grep_cmd_config(
    var: &[u8],
    value: Option<&[u8]>,
    kvi: &KeyValueInfo,
    opt: &mut GrepOpt,
    num_threads: &Cell<i32>,
    recurse_submodules: &Cell<bool>,
) -> i32 {
    let mut st = grep_config(var, value, opt);

    if git_color_config(var, value, git_config_bool) < 0 || git_default_config(var, value, kvi) < 0 {
        st = -1;
    }

    if var == b"grep.threads" {
        num_threads.set(git_config_int(var, value, kvi));
        if num_threads.get() < 0 {
            die!("invalid number of threads specified ({}) for {}", num_threads.get(), b(var));
        }
    }

    if var == b"submodule.recurse" {
        recurse_submodules.set(git_config_bool(var, value));
    }

    st
}

fn read_tree(r: &'static Repository, oid: &ObjectId) -> Option<Vec<u8>> {
    r.objects().read_object(oid).map(|(_, data)| data)
}

impl Grep<'_> {
    fn source_name(&self, opt: &GrepParams, filename: &[u8], tree_name_len: usize) -> Vec<u8> {
        let (tree_name, path) = filename.split_at(tree_name_len);
        let relative_to = self.prefix.filter(|_| opt.relative);
        let mut out = tree_name.to_vec();

        if opt.null_following_name {
            match relative_to {
                Some(prefix) => out.extend_from_slice(&relative_path(path, Some(prefix))),
                None => out.extend_from_slice(path),
            }
        } else if let Some(prefix) = relative_to {
            out.extend_from_slice(&quote_path(path, Some(prefix), 0));
        } else {
            quote_c_style(path, &mut out, 0);
        }
        out
    }

    fn grep(&self, opt: &mut GrepOpt, mut gs: GrepSource<'static>) -> bool {
        let Some(threads) = &self.threads else {
            return grep_source(opt, &mut gs);
        };
        gs.prepare(opt);
        threads.shared.add_work(gs);
        false
    }

    fn grep_oid(
        &self,
        opt: &mut GrepOpt,
        oid: &ObjectId,
        filename: &[u8],
        tree_name_len: usize,
        path: Option<&[u8]>,
    ) -> bool {
        let name = self.source_name(opt, filename, tree_name_len);
        self.grep(opt, GrepSource::oid(&name, path, oid))
    }

    fn grep_file(&self, opt: &mut GrepOpt, filename: &[u8]) -> bool {
        let name = self.source_name(opt, filename, 0);
        self.grep(opt, GrepSource::file(&name, filename))
    }

    /// Searches a submodule in the tree of its commit `oid`, or without one in
    /// its index or work tree.
    fn grep_submodule(
        &self,
        opt: &mut GrepOpt,
        oid: Option<&ObjectId>,
        filename: &[u8],
        path: &[u8],
        cached: bool,
    ) -> bool {
        let superproject = opt.repo;
        if !is_submodule_active(superproject, path) {
            return false;
        }
        // Initializing the repository is not thread-safe either.
        obj_read_lock();
        let subrepo = Repository::submodule_init(superproject, path, Some(&superproject.null_oid()));
        obj_read_unlock();
        let Some(subrepo) = subrepo else { return false };

        // NEEDSWORK: when reading a submodule, the sparsity settings in the
        // superproject are incorrectly forgotten or misused.
        obj_read_lock();
        repo_read_gitmodules(subrepo, false);
        obj_read_unlock();

        // The copy shares nothing but the place of the output.
        let output = opt.output.take();
        let mut subopt = GrepOpt { repo: subrepo, params: opt.params.clone() };
        subopt.output = output;
        let hit = if let Some(oid) = oid {
            let object_type = subrepo.objects().object_type(oid);
            let Some((_, data)) = subrepo.objects().read_object_peeled(oid, ObjectType::Tree) else {
                die!("unable to read tree ({})", oid);
            };
            let mut base = [filename, b"/"].concat();
            let tn_len = base.len();
            let tree = TreeDesc::new(oid.algo(), &data);
            self.grep_tree(&mut subopt, tree, &mut base, tn_len, object_type == Some(ObjectType::Commit))
        } else {
            self.grep_cache(&mut subopt, cached)
        };
        opt.output = subopt.output.take();
        hit
    }

    fn grep_cache(&self, opt: &mut GrepOpt, cached: bool) -> bool {
        let repo = opt.repo;
        let mut hit = false;
        let mut name = repo.submodule_prefix.get().unwrap_or_default().to_vec();
        let name_base_len = name.len();

        repo.read_index();
        let index = repo.index();

        let mut nr = 0;
        while nr < index.nr() {
            let ce = index.ce(nr);
            nr += 1;

            if !cached && ce.skip_worktree() {
                continue;
            }

            name.truncate(name_base_len);
            name.extend_from_slice(ce.name());
            if ce.is_sparse_dir() {
                let oid = ce.oid();
                let Some(data) = read_tree(repo, &oid) else {
                    die!("unable to read tree {}", oid);
                };
                hit |= self.grep_tree(opt, TreeDesc::new(oid.algo(), &data), &mut name, 0, false);
            } else if ce.is_reg() && match_pathspec(Some(&index), &self.pathspec, &name, 0, None, false) != 0 {
                // If CE_VALID is on, we assume worktree file and its
                // cache entry are identical, even if worktree file has
                // been modified, so use cache version instead
                if cached || ce.has(crate::cache_entry::CE_VALID) {
                    if ce.stage() != 0 || ce.intent_to_add() {
                        continue;
                    }
                    hit |= self.grep_oid(opt, &ce.oid(), &name, 0, Some(&name));
                } else {
                    hit |= self.grep_file(opt, &name);
                }
            } else if self.recurse_submodules
                && ce.is_gitlink()
                && submodule_path_match(&index, &self.pathspec, &name, None) != 0
            {
                hit |= self.grep_submodule(opt, None, ce.name(), ce.name(), cached);
            } else {
                continue;
            }

            if ce.stage() != 0 {
                while nr < index.nr() && index.ce(nr).name() == ce.name() {
                    nr += 1;
                }
            }
            if hit && opt.status_only {
                break;
            }
        }
        hit
    }

    fn grep_tree(
        &self,
        opt: &mut GrepOpt,
        mut tree: TreeDesc<'_>,
        base: &mut Vec<u8>,
        tn_len: usize,
        check_attr: bool,
    ) -> bool {
        let repo = opt.repo;
        let mut hit = false;
        let mut matched = Interesting::EntryNot;
        let old_baselen = base.len();
        let mut name = repo.submodule_prefix.get().unwrap_or_default().to_vec();
        let name_base_len = name.len();

        while let Some(entry) = tree.next_entry() {
            if matched != Interesting::AllEntries {
                name.extend_from_slice(&base[tn_len..]);
                matched = tree_entry_interesting(repo, &entry, &mut name, &self.pathspec);
                name.truncate(name_base_len);

                match matched {
                    Interesting::AllEntriesNot => break,
                    Interesting::EntryNot => continue,
                    _ => {}
                }
            }

            base.extend_from_slice(entry.path);

            if s_isreg(entry.mode as libc::mode_t) {
                hit |= self.grep_oid(opt, &entry.oid, base, tn_len, check_attr.then_some(&base[tn_len..]));
            } else if s_isdir(entry.mode) {
                let Some(data) = read_tree(repo, &entry.oid) else {
                    die!("unable to read tree ({})", entry.oid);
                };
                base.push(b'/');
                hit |= self.grep_tree(opt, TreeDesc::new(entry.oid.algo(), &data), base, tn_len, check_attr);
            } else if self.recurse_submodules && s_isgitlink(entry.mode) {
                hit |= self.grep_submodule(opt, Some(&entry.oid), base, &base[tn_len..], true);
            }

            base.truncate(old_baselen);

            if hit && opt.status_only {
                break;
            }
        }
        hit
    }

    fn collect_blob_oids_for_tree(
        &self,
        repo: &'static Repository,
        mut tree: TreeDesc<'_>,
        base: &mut Vec<u8>,
        blob_oids: &mut OidSet,
    ) {
        let old_baselen = base.len();
        let mut matched = Interesting::EntryNot;

        while let Some(entry) = tree.next_entry() {
            if matched != Interesting::AllEntries {
                matched = tree_entry_interesting(repo, &entry, base, &self.pathspec);
                match matched {
                    Interesting::AllEntriesNot => break,
                    Interesting::EntryNot => continue,
                    _ => {}
                }
            }

            // Submodules have their own promisor configuration and would need
            // separate fetches anyway.
            if s_isreg(entry.mode as libc::mode_t) {
                if !repo.objects().has_object(&entry.oid, 0) {
                    blob_oids.insert(entry.oid);
                }
            } else if s_isdir(entry.mode) {
                let Some(data) = read_tree(repo, &entry.oid) else {
                    die!("unable to read tree ({})", entry.oid);
                };
                base.extend_from_slice(entry.path);
                base.push(b'/');
                self.collect_blob_oids_for_tree(repo, TreeDesc::new(entry.oid.algo(), &data), base, blob_oids);
                base.truncate(old_baselen);
            }
        }
    }

    fn prefetch_grep_blobs(&self, repo: &'static Repository, list: &ObjectArray) {
        // Exit if we're not in a partial clone
        if !repo_has_promisor_remote(repo) {
            return;
        }

        // For each tree, gather the blobs in it
        let mut blob_oids = OidSet::default();
        for entry in list {
            let Some(obj) = deref_tag(repo, Some(entry.item), None) else { continue };
            if !matches!(obj.type_(), ObjectType::Commit | ObjectType::Tree) {
                continue;
            }
            if let Some((oid, data)) = repo.objects().read_object_peeled(&obj.oid, ObjectType::Tree) {
                let tree = TreeDesc::new(oid.algo(), &data);
                self.collect_blob_oids_for_tree(repo, tree, &mut Vec::new(), &mut blob_oids);
            }
        }

        // Prefetch the blobs we found
        let to_fetch: Vec<_> = blob_oids.iter().copied().collect();
        promisor_remote_get_direct(repo, &to_fetch);
    }

    fn grep_object(&self, opt: &mut GrepOpt, obj: ObjectRef, entry: &ObjectArrayEntry) -> bool {
        let name = entry.name.as_deref().unwrap_or_default();
        match obj.type_() {
            ObjectType::Blob => self.grep_oid(opt, &obj.oid, name, 0, entry.path.as_deref()),
            ty @ (ObjectType::Commit | ObjectType::Tree) => {
                let Some((_, data)) = opt.repo.objects().read_object_peeled(&obj.oid, ObjectType::Tree) else {
                    die!("unable to read tree ({})", obj.oid);
                };
                let mut base = name.to_vec();
                if !name.is_empty() {
                    base.push(b':');
                }
                let tn_len = base.len();
                let tree = TreeDesc::new(obj.oid.algo(), &data);
                self.grep_tree(opt, tree, &mut base, tn_len, ty == ObjectType::Commit)
            }
            ty => die!("unable to grep from object of type {}", ty.name()),
        }
    }

    fn grep_objects(&self, opt: &mut GrepOpt, list: &ObjectArray) -> bool {
        self.prefetch_grep_blobs(opt.repo, list);

        let mut hit = false;
        for entry in list {
            obj_read_lock();
            let real_obj = deref_tag(opt.repo, Some(entry.item), None);
            obj_read_unlock();
            let Some(real_obj) = real_obj else {
                match &entry.name {
                    Some(name) => die!("invalid object '{}' given.", b(name)),
                    None => die!("invalid object '{}' given.", entry.item.oid),
                }
            };

            // load the gitmodules file for this rev
            if self.recurse_submodules {
                opt.repo.submodule_cache.clear();
                obj_read_lock();
                gitmodules_config_oid(opt.repo, &real_obj.oid);
                obj_read_unlock();
            }
            if self.grep_object(opt, real_obj, entry) {
                hit = true;
                if opt.status_only {
                    break;
                }
            }
        }
        hit
    }

    fn grep_directory(&self, opt: &mut GrepOpt, exc_std: bool, use_index: bool) -> bool {
        let mut dir = DirStruct::new(if use_index { 0 } else { DIR_NO_GITLINKS });
        if exc_std {
            dir.setup_standard_excludes();
        }

        fill_directory(&mut dir, &opt.repo.index(), &self.pathspec);
        let mut hit = false;
        for name in &dir.entries {
            hit |= self.grep_file(opt, name);
            if hit && opt.status_only {
                break;
            }
        }
        hit
    }
}

fn run_pager(prefix: Option<&[u8]>, path_list: &[Vec<u8>]) {
    let mut child = ChildProcess::new();
    child.args(path_list);
    child.dir = prefix.map(<[u8]>::to_vec);
    child.use_shell = true;

    let status = run_command(&mut child);
    if status != 0 {
        stdio::exit(status);
    }
}

fn context_callback(grep_opt: &RefCell<GrepOpt>, opt: &Opt<'_>, arg: Option<&[u8]>, unset: bool) -> i32 {
    let mut value = 0;
    if !unset {
        let arg = arg.unwrap_or_default();
        let (number, used) = strtol(arg);
        if used != arg.len() {
            return error!("switch `{}' expects a numerical value", opt.short_name as char);
        }
        value = number as u32;
    }
    let mut grep_opt = grep_opt.borrow_mut();
    grep_opt.pre_context = value;
    grep_opt.post_context = value;
    0
}

fn file_callback(grep_opt: &RefCell<GrepOpt>, prefix: Option<&[u8]>, arg: &[u8]) -> i32 {
    // An empty name is left as-is.
    let filename = if arg.is_empty() { Vec::new() } else { prefix_filename_except_for_dash(prefix, arg) };

    let mut lno = 0;
    let mut append = |line: &[u8]| {
        // ignore empty line like grep does
        if !line.is_empty() {
            lno += 1;
            append_grep_pat(&mut grep_opt.borrow_mut(), line, Some(arg), lno, GrepPatToken::Pattern);
        }
    };
    let mut line = Vec::new();
    if filename == b"-" {
        while strbuf::getline(&mut line, &mut stdio::stdin()) {
            append(&line);
        }
        return 0;
    }
    let Some(mut patterns) = fopen_read(&filename) else {
        die_errno!("cannot open '{}'", b(arg));
    };
    while strbuf::getline(&mut line, &mut patterns) {
        append(&line);
    }
    0
}

pub fn cmd_grep(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let mut opt = GrepOpt::new(r);
    let num_threads = Cell::new(0);
    let recurse_submodules = Cell::new(false);
    repo_config(Some(r), &mut |var, value, kvi| {
        grep_cmd_config(var, value, kvi, &mut opt, &num_threads, &recurse_submodules)
    });

    let cached = Cell::new(false);
    let untracked = Cell::new(false);
    let opt_exclude = Cell::new(-1);
    let use_index = Cell::new(true);
    let dummy = Cell::new(false);
    let show_in_pager: RefCell<OptString> = RefCell::new(None);
    let want_default_pager = Cell::new(false);

    let cell = RefCell::new(opt);
    macro_rules! field {
        ($name:ident) => {
            Field { owner: &cell, get: |opt: &mut GrepOpt| &mut opt.$name }
        };
    }
    let operator = |text: &'static str, token| {
        let cell = &cell;
        move |_: &Opt<'_>, arg: Option<&[u8]>, unset: bool| {
            bug_on_opt_neg(unset);
            bug_on_opt_arg(arg);
            append_grep_pattern(&mut cell.borrow_mut(), text.as_bytes(), b"command line", 0, token);
            0
        }
    };
    let parse_color = |arg: &[u8]| {
        Some(git_config_colorbool(None, Some(arg), git_config_bool)).filter(|&color| color != GitColorbool::Unknown)
    };
    let options = [
        opt_bool(0, "cached", &cached, "search in index instead of in the work tree"),
        opt_negbit(0, "no-index", &use_index, "find in contents not managed by git", true),
        opt_bool(0, "untracked", &untracked, "search in both tracked and untracked files"),
        opt_set_int(0, "exclude-standard", &opt_exclude, "ignore files specified via '.gitignore'", 1),
        opt_bool(0, "recurse-submodules", &recurse_submodules, "recursively search in each submodule"),
        opt_group(""),
        opt_bool(b'v', "invert-match", field!(invert), "show non-matching lines"),
        opt_bool(b'i', "ignore-case", field!(ignore_case), "case insensitive matching"),
        opt_bool(b'w', "word-regexp", field!(word_regexp), "match patterns only at word boundaries"),
        opt_set_int(b'a', "text", field!(binary), "process binary files as text", GrepBinary::Text),
        opt_set_int(b'I', "", field!(binary), "don't match patterns in binary files", GrepBinary::Nomatch),
        opt_bool(0, "textconv", field!(allow_textconv), "process binary files with textconv filters"),
        opt_set_int(b'r', "recursive", field!(max_depth), "search in subdirectories (default)", -1),
        opt_integer(0, "max-depth", field!(max_depth), "descend at most <n> levels").flags(PARSE_OPT_NONEG),
        opt_group(""),
        opt_set_int(
            b'E',
            "extended-regexp",
            field!(pattern_type_option),
            "use extended POSIX regular expressions",
            GrepPatternType::Ere,
        ),
        opt_set_int(
            b'G',
            "basic-regexp",
            field!(pattern_type_option),
            "use basic POSIX regular expressions (default)",
            GrepPatternType::Bre,
        ),
        opt_set_int(
            b'F',
            "fixed-strings",
            field!(pattern_type_option),
            "interpret patterns as fixed strings",
            GrepPatternType::Fixed,
        ),
        opt_set_int(
            b'P',
            "perl-regexp",
            field!(pattern_type_option),
            "use Perl-compatible regular expressions",
            GrepPatternType::Pcre,
        ),
        opt_group(""),
        opt_bool(b'n', "line-number", field!(linenum), "show line numbers"),
        opt_bool(0, "column", field!(columnnum), "show column number of first match"),
        opt_negbit(b'h', "", field!(pathname), "don't show filenames", true),
        opt_bit(b'H', "", field!(pathname), "show filenames", true),
        opt_negbit(0, "full-name", field!(relative), "show filenames relative to top directory", true),
        opt_bool(b'l', "files-with-matches", field!(name_only), "show only filenames instead of matching lines"),
        opt_bool(0, "name-only", field!(name_only), "synonym for --files-with-matches"),
        opt_bool(b'L', "files-without-match", field!(unmatch_name_only), "show only the names of files without match"),
        opt_bool(b'z', "null", field!(null_following_name), "print NUL after filenames").flags(PARSE_OPT_NOCOMPLETE),
        opt_bool(b'o', "only-matching", field!(only_matching), "show only matching parts of a line"),
        opt_bool(b'c', "count", field!(count), "show the number of matches instead of matching lines"),
        opt_color(field!(color), "highlight matches", parse_color),
        opt_bool(0, "break", field!(file_break), "print empty line between matches from different files"),
        opt_bool(0, "heading", field!(heading), "show filename only once above matches from same file"),
        opt_group(""),
        opt_callback(b'C', "context", "n", "show <n> context lines before and after matches", |opt, arg, unset| {
            context_callback(&cell, opt, arg, unset)
        }),
        opt_unsigned(b'B', "before-context", field!(pre_context), "show <n> context lines before matches"),
        opt_unsigned(b'A', "after-context", field!(post_context), "show <n> context lines after matches"),
        opt_integer(0, "threads", &num_threads, "use <n> worker threads"),
        opt_number_callback("shortcut for -C NUM", |opt, arg, unset| context_callback(&cell, opt, arg, unset)),
        opt_bool(b'p', "show-function", field!(funcname), "show a line with the function name before matches"),
        opt_bool(b'W', "function-context", field!(funcbody), "show the surrounding function"),
        opt_group(""),
        opt_callback(b'f', "", "file", "read patterns from file", |_, arg, unset| {
            file_callback(&cell, prefix, bug_on_opt_neg_noarg(unset, arg))
        }),
        opt_callback(b'e', "", "pattern", "match <pattern>", |_, arg, unset| {
            let arg = bug_on_opt_neg_noarg(unset, arg);
            append_grep_pattern(&mut cell.borrow_mut(), arg, b"-e option", 0, GrepPatToken::Pattern);
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(0, "and", "", "combine patterns specified with -e", operator("--and", GrepPatToken::And))
            .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_bool(0, "or", &dummy, "").flags(PARSE_OPT_NONEG),
        opt_callback(0, "not", "", "", operator("--not", GrepPatToken::Not)).flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_callback(b'(', "", "", "", operator("(", GrepPatToken::OpenParen))
            .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG | PARSE_OPT_NODASH),
        opt_callback(b')', "", "", "", operator(")", GrepPatToken::CloseParen))
            .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG | PARSE_OPT_NODASH),
        opt_quiet(field!(status_only), "indicate hit with exit status without output"),
        opt_bool(0, "all-match", field!(all_match), "show only matches from files that match all patterns"),
        opt_group(""),
        opt_callback(b'O', "open-files-in-pager", "pager", "show matching files in the pager", |_, arg, unset| {
            want_default_pager.set(arg.is_none() && !unset);
            show_in_pager.replace(arg.map(<[u8]>::to_vec));
            0
        })
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_NOCOMPLETE)
        .defval(DEFAULT_PAGER),
        opt_bool(0, "ext-grep", &dummy, "allow calling of grep(1) (ignored by this build)").flags(PARSE_OPT_NOCOMPLETE),
        opt_integer(b'm', "max-count", field!(max_count), "maximum number of results per file"),
    ];

    // If there is no -- then the paths must exist in the working
    // tree.  If there is no explicit pattern specified with -e or
    // -f, we take the first unrecognized non option to be the
    // pattern, but then what follows it must be zero or more
    // valid refs up to the -- (if exists), and then existing
    // paths.  If there is an explicit pattern, then the first
    // unrecognized non option is the beginning of the refs list
    // that continues up to the -- (if exists), and then paths.
    parse_options(&mut args, prefix, &options, GREP_USAGE, PARSE_OPT_KEEP_DASHDASH | PARSE_OPT_STOP_AT_NON_OPTION);
    drop(options);
    let mut opt = cell.into_inner();
    let (cached, untracked, opt_exclude) = (cached.get(), untracked.get(), opt_exclude.get());
    let (mut use_index, mut recurse_submodules) = (use_index.get(), recurse_submodules.get());
    let mut num_threads = num_threads.get();

    if r.has_git_dir() {
        r.settings_mut().command_requires_full_index = false;
    }

    if use_index && !have_repository() {
        if r.config_get_bool("grep.fallbacktonoindex") == Some(true) {
            use_index = false;
        } else {
            // die the same way as if we did it at the beginning
            setup_git_directory(r);
        }
    }
    // Ignore --recurse-submodules if --no-index is given or implied
    if !use_index {
        recurse_submodules = false;
    }

    // skip a -- separator; we know it cannot be
    // separating revisions from pathnames if
    // we haven't even had any patterns yet
    let mut args = &args[..];
    if opt.pattern_list.is_empty()
        && let Some((first, rest)) = args.split_first()
        && first == b"--"
    {
        args = rest;
    }

    // First unrecognized non-option token
    if opt.pattern_list.is_empty()
        && let Some((first, rest)) = args.split_first()
    {
        append_grep_pattern(&mut opt, first, b"command line", 0, GrepPatToken::Pattern);
        args = rest;
    }

    let mut show_in_pager = show_in_pager.into_inner();
    if want_default_pager.get() {
        show_in_pager = git_pager(r, true);
    }
    if show_in_pager.is_some() {
        opt.color = GitColorbool::Never;
        opt.name_only = true;
        opt.null_following_name = true;
        opt.output = Some(Vec::new());
    }

    if opt.pattern_list.is_empty() {
        die!("no pattern given");
    }

    // --only-matching has no effect with --invert.
    if opt.invert {
        opt.only_matching = false;
    }

    // We have to find "--" in a separate pass, because its presence
    // influences how we will parse arguments that come before it.
    let seen_dashdash = args.iter().any(|arg| arg == b"--");

    // Resolve any rev arguments. If we have a dashdash, then everything up
    // to it must resolve as a rev. If not, then we stop at the first
    // non-rev and assume everything else is a path.
    let allow_revs = use_index && !untracked;
    let mut list = ObjectArray::new();
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == b"--" {
            i += 1;
            break;
        }

        if !allow_revs {
            if seen_dashdash {
                die!("--no-index or --untracked cannot be used with revs");
            }
            break;
        }

        let Ok((oid, oc)) = get_oid_with_context(r, arg, GET_OID_RECORD_PATH) else {
            if seen_dashdash {
                die!("unable to resolve revision: {}", b(arg));
            }
            break;
        };

        let object = r.parse_object_or_die(&oid, Some(arg));
        if !seen_dashdash {
            verify_non_filename(r, prefix, arg);
        }
        list.push(ObjectArrayEntry { item: object, name: Some(arg.clone()), path: oc.path, mode: oc.mode });
        i += 1;
    }

    // Anything left over is presumed to be a path. But in the non-dashdash
    // "do what I mean" case, we verify and complain when that isn't true.
    let paths = &args[i..];
    if !seen_dashdash {
        for (j, path) in paths.iter().enumerate() {
            verify_filename(r, prefix, path, j == 0 && allow_revs);
        }
    }

    let mut pathspec = parse_pathspec(
        0,
        PATHSPEC_PREFER_CWD | if opt.max_depth != -1 { PATHSPEC_MAXDEPTH_VALID } else { 0 },
        prefix,
        paths,
    );
    pathspec.max_depth = opt.max_depth;
    pathspec.recursive = true;
    pathspec.recurse_submodules = recurse_submodules;

    if recurse_submodules && untracked {
        die!("--untracked not supported with --recurse-submodules");
    }

    // Optimize out the case where the amount of matches is limited to zero.
    // We do this to keep results consistent with GNU grep(1).
    if opt.max_count == 0 {
        return 1;
    }

    if show_in_pager.is_some() {
        if num_threads > 1 {
            warning!("invalid option combination, ignoring --threads");
        }
        num_threads = 1;
    } else if num_threads < 0 {
        die!("invalid number of threads specified ({})", num_threads);
    } else if num_threads == 0 {
        num_threads = online_cpus();
    }

    let mut grep = Grep { prefix, recurse_submodules, pathspec, threads: None };
    if num_threads > 1 {
        let skip_first_line = !(opt.name_only || opt.unmatch_name_only || opt.count)
            && (opt.pre_context != 0 || opt.post_context != 0 || opt.file_break || opt.funcbody);

        // Pre-read gitmodules (if not read already).
        if recurse_submodules {
            repo_read_gitmodules(r, true);
        }
        grep.threads = Some(Threads::start(&mut opt, num_threads, skip_first_line));
    } else {
        compile_grep_patterns(&mut opt);
    }

    if show_in_pager.is_some() && (cached || !list.is_empty()) {
        die!("--open-files-in-pager only works on the worktree");
    }

    let mut path_list = Vec::new();
    if let Some(pager) = &show_in_pager {
        path_list.push(pager.clone());
        if let [pattern] = &opt.pattern_list[..] {
            let mut pager = &pager[..];
            let len = pager.len();
            if len > 4 && is_dir_sep(pager[len - 5]) {
                pager = &pager[len - 4..];
            }

            if opt.ignore_case && pager == b"less" {
                path_list.push(b"-I".to_vec());
            }

            if matches!(pager, b"less" | b"vi") {
                let star = if pager == b"less" { "*" } else { "" };
                path_list.push(xstrfmt!("+/{}{}", star, b(c_str(&pattern.pattern))));
            }
        }
    }

    if show_in_pager.is_none() && !opt.status_only {
        setup_pager(r);
    }

    die_for_incompatible_opts(&[(!use_index, "--no-index"), (untracked, "--untracked"), (cached, "--cached")]);

    let mut hit;
    if !use_index || untracked {
        let use_exclude = if opt_exclude < 0 { use_index } else { opt_exclude != 0 };
        hit = grep.grep_directory(&mut opt, use_exclude, use_index);
    } else if opt_exclude >= 0 {
        die!("--[no-]exclude-standard cannot be used for tracked contents");
    } else if list.is_empty() {
        if !cached {
            setup_work_tree(r);
        }
        hit = grep.grep_cache(&mut opt, cached);
    } else {
        if cached {
            die!("both --cached and trees are given");
        }
        hit = grep.grep_objects(&mut opt, &list);
    }

    if let Some(threads) = grep.threads.take() {
        hit |= threads.wait_all();
    }
    if hit && show_in_pager.is_some() {
        let names = opt.output.take().unwrap_or_default();
        path_list.extend(names.split_inclusive(|&c| c == 0).map(|name| name[..name.len() - 1].to_vec()));
        run_pager(prefix, &path_list);
    }

    i32::from(!hit)
}
