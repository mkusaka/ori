//! `git ls-files`. Ported from builtin/ls-files.c.
//!
//! This merges the file listing in the directory cache index
//! with the actual working directory list, and shows different
//! combinations of the two.
//!
//! Copyright (C) Linus Torvalds, 2005

use crate::config::repo_config;
use crate::convert::{get_cached_convert_stats_ascii, get_convert_attr_ascii, get_wt_convert_stats_ascii};
use crate::dir::*;
use crate::environment::git_default_config;
use crate::object::{ObjectType, s_isdir, s_isgitlink};
use crate::object_name::repo_find_unique_abbrev;
use crate::parse_options::*;
use crate::parse_options_cb::opt_abbrev;
use crate::path::relative_path;
use crate::pathspec::{PATHSPEC_PREFER_CWD, Pathspec, parse_pathspec};
use crate::quote::{quote_c_style, write_name_quoted_relative};
use crate::read_cache::*;
use crate::repository::{Repository, the_repository};
use crate::setup::{is_inside_work_tree, setup_work_tree};
use crate::stdio::stdout;
use crate::strbuf::{expand_bad_format, expand_literal, expand_step};
use crate::submodule::is_submodule_active;
use crate::usage::{b, errno};
use crate::wrapper::{is_missing_file_error, lstat, s_isreg};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const USAGE: &[&str] = &["git ls-files [<options>] [<file>...]"];

#[derive(Default)]
struct Tags {
    cached: &'static str,
    unmerged: &'static str,
    removed: &'static str,
    other: &'static str,
    killed: &'static str,
    modified: &'static str,
    skip_worktree: &'static str,
    resolve_undo: &'static str,
}

#[derive(Default)]
struct LsFiles {
    abbrev: i32,
    show_deleted: bool,
    show_cached: bool,
    show_others: bool,
    show_stage: bool,
    show_unmerged: bool,
    show_modified: bool,
    show_killed: bool,
    show_valid_bit: bool,
    show_fsmonitor_bit: bool,
    line_terminator: u8,
    debug_mode: bool,
    show_eol: bool,
    recurse_submodules: bool,
    skipping_duplicates: bool,
    show_sparse_dirs: bool,
    /// `None` with "--full-name".
    prefix: Option<&'static [u8]>,
    max_prefix_len: usize,
    pathspec: Pathspec,
    ps_matched: Option<Vec<u8>>,
    format: Option<Vec<u8>>,
    tag: Tags,
}

/// `get_common_prefix_len()`: if the prefix has a trailing slash, strip it so
/// that submodules won't be pruned from the index.
fn without_slash(prefix: &[u8]) -> &[u8] {
    prefix.strip_suffix(b"/").unwrap_or(prefix)
}

/// Prune the index to only contain stuff starting with "prefix"
fn prune_index(istate: &IndexState, prefix: &[u8]) {
    let first = istate.name_pos(prefix).unwrap_or_else(|pos| pos);
    let mut cache = istate.cache.borrow_mut();
    cache.drain(..first);
    let nr = cache.partition_point(|ce| ce.name().starts_with(prefix));
    cache.truncate(nr);
}

fn expand_objectsize(repo: &'static Repository, line: &mut Vec<u8>, ce: &CacheEntry, padded: bool) {
    let size = if ObjectType::from_mode(ce.mode()) == ObjectType::Blob {
        let info = repo.objects().object_info(&ce.oid());
        info.unwrap_or_else(|| die!("could not get object info about '{}'", ce.oid())).1.to_string()
    } else {
        "-".to_string()
    };
    addf!(*line, "{size:>width$}", width = if padded { 7 } else { 0 });
}

fn index_eolinfo(istate: &IndexState, ce: &CacheEntry) -> &'static str {
    if ce.is_reg() { get_cached_convert_stats_ascii(istate, ce.name()) } else { "" }
}

fn worktree_eolinfo(path: &[u8]) -> &'static str {
    if lstat(path).is_some_and(|st| s_isreg(st.st_mode)) { get_wt_convert_stats_ascii(path) } else { "" }
}

fn is_dir_mode(ce: &CacheEntry) -> bool {
    s_isdir(ce.mode()) || s_isgitlink(ce.mode())
}

impl LsFiles {
    fn write_eolinfo(&self, istate: &IndexState, ce: Option<&CacheEntry>, path: &[u8]) {
        if self.show_eol {
            let a_txt = get_convert_attr_ascii(Some(istate), path);
            let i_txt = ce.map_or("", |ce| index_eolinfo(istate, ce));
            printf!("i/{:<5} w/{:<5} attr/{:<17}\t", i_txt, worktree_eolinfo(path), a_txt);
        }
    }

    fn write_name(&self, name: &[u8]) {
        write_name_quoted_relative(name, self.prefix, &mut stdout(), self.line_terminator);
    }

    fn write_name_to_buf(&self, sb: &mut Vec<u8>, name: &[u8]) {
        let rel = relative_path(name, self.prefix);
        if self.line_terminator != 0 {
            quote_c_style(&rel, sb, 0);
        } else {
            sb.extend_from_slice(&rel);
        }
    }

    /// The tag in lowercase for entries that are assumed unchanged, or known to
    /// be so by fsmonitor.
    fn get_tag<'a>(&self, ce: &CacheEntry, tag: &'a str) -> Cow<'a, str> {
        if self.show_valid_bit && ce.has(CE_VALID) || self.show_fsmonitor_bit && ce.has(CE_FSMONITOR_VALID) {
            Cow::Owned(tag.to_ascii_lowercase())
        } else {
            Cow::Borrowed(tag)
        }
    }

    fn print_debug(&self, ce: &CacheEntry) {
        if self.debug_mode {
            let sd = ce.stat_data.get();
            printf!("  ctime: {}:{}\n", sd.ctime_sec, sd.ctime_nsec);
            printf!("  mtime: {}:{}\n", sd.mtime_sec, sd.mtime_nsec);
            printf!("  dev: {}\tino: {}\n", sd.dev, sd.ino);
            printf!("  uid: {}\tgid: {}\n", sd.uid, sd.gid);
            printf!("  size: {}\tflags: {:x}\n", sd.size, ce.flags());
        }
    }

    fn show_dir_entry(&mut self, istate: &IndexState, tag: &str, name: &[u8]) {
        if self.max_prefix_len > name.len() {
            die!("git ls-files: internal error - directory entry not superset of prefix");
        }

        // If ps_matches is non-NULL, figure out which pathspec(s) match.
        if let Some(ps_matched) = &mut self.ps_matched {
            dir_path_match(istate, name, &self.pathspec, self.max_prefix_len, Some(ps_matched));
        }

        printf!("{}", tag);
        self.write_eolinfo(istate, None, name);
        self.write_name(name);
    }

    fn show_other_files(&mut self, istate: &IndexState, dir: &DirStruct) {
        for name in &dir.entries {
            if istate.name_is_other(name) {
                self.show_dir_entry(istate, self.tag.other, name);
            }
        }
    }

    fn show_killed_files(&mut self, istate: &IndexState, dir: &DirStruct) {
        for name in &dir.entries {
            // If any of the leading directories in
            // ent->name is registered in the cache,
            // ent->name will be killed.
            let slashes = (0..name.len()).filter(|&i| name[i] == b'/');
            let mut killed = slashes.clone().any(|i| istate.name_pos(&name[..i]).is_ok());
            if !killed && name.last() != Some(&b'/') {
                // If ent->name is prefix of an entry in the
                // cache, it will be killed.
                let Err(mut pos) = istate.name_pos(name) else { BUG!("killed-file {} not found", b(name)) };
                while istate.get(pos).is_some_and(|ce| ce.stage() != 0) {
                    pos += 1; // skip unmerged
                }
                // pos points at a name immediately after
                // ent->name in the cache.  Does it expect
                // ent->name to be a directory?
                killed = istate
                    .get(pos)
                    .is_some_and(|ce| ce.name().strip_prefix(&name[..]).is_some_and(|rest| rest.starts_with(b"/")));
            }
            if killed {
                self.show_dir_entry(istate, self.tag.killed, name);
            }
        }
    }

    fn show_submodule(&mut self, superproject: &'static Repository, dir: &mut DirStruct, path: &[u8]) {
        let Some(subrepo) = Repository::submodule_init(superproject, path, None) else { return };
        subrepo.read_index();
        self.show_files(subrepo, dir);
        subrepo.clear();
    }

    fn show_ce_fmt(&self, repo: &'static Repository, ce: &CacheEntry, mut format: &[u8], fullname: &[u8]) {
        let istate = repo.index();
        let mut sb = Vec::new();
        while expand_step(&mut sb, &mut format) {
            let literal = |sb: &mut Vec<u8>| expand_literal(sb, format);
            if let Some(rest) = format.strip_prefix(b"%") {
                sb.push(b'%');
                format = rest;
                continue;
            }
            let len = literal(&mut sb);
            if len != 0 {
                format = &format[len..];
                continue;
            }
            let end = format.iter().position(|&c| c == b')').map_or(0, |i| i + 1);
            match &format[..end] {
                b"(objectmode)" => addf!(sb, "{:06o}", ce.mode()),
                b"(objectname)" => addf!(sb, "{}", repo_find_unique_abbrev(the_repository(), &ce.oid(), self.abbrev)),
                b"(objecttype)" => addf!(sb, "{}", ObjectType::from_mode(ce.mode()).name()),
                b"(objectsize:padded)" => expand_objectsize(repo, &mut sb, ce, true),
                b"(objectsize)" => expand_objectsize(repo, &mut sb, ce, false),
                b"(stage)" => addf!(sb, "{}", ce.stage()),
                b"(eolinfo:index)" => addf!(sb, "{}", index_eolinfo(&istate, ce)),
                b"(eolinfo:worktree)" => addf!(sb, "{}", worktree_eolinfo(fullname)),
                b"(eolattr)" => addf!(sb, "{}", get_convert_attr_ascii(Some(&istate), fullname)),
                b"(path)" => self.write_name_to_buf(&mut sb, fullname),
                _ => expand_bad_format(format, "ls-files"),
            }
            format = &format[end..];
        }
        sb.push(self.line_terminator);
        stdout().write(&sb);
    }

    fn show_ce(
        &mut self,
        repo: &'static Repository,
        dir: &mut DirStruct,
        ce: &CacheEntry,
        fullname: &[u8],
        tag: &'static str,
    ) {
        if self.max_prefix_len > fullname.len() {
            die!("git ls-files: internal error - cache entry not superset of prefix");
        }

        if self.recurse_submodules && ce.is_gitlink() && is_submodule_active(repo, ce.name()) {
            self.show_submodule(repo, dir, ce.name());
            return;
        }
        let istate = repo.index();
        let ps_matched = self.ps_matched.as_deref_mut();
        if match_pathspec(Some(&istate), &self.pathspec, fullname, self.max_prefix_len, ps_matched, is_dir_mode(ce))
            == 0
        {
            return;
        }
        if let Some(format) = &self.format {
            self.show_ce_fmt(repo, ce, format, fullname);
            self.print_debug(ce);
            return;
        }

        printf!("{}", self.get_tag(ce, tag));
        if self.show_stage {
            let name = repo_find_unique_abbrev(repo, &ce.oid(), self.abbrev);
            printf!("{:06o} {} {}\t", ce.mode(), name, ce.stage());
        }
        self.write_eolinfo(&istate, Some(ce), fullname);
        self.write_name(fullname);
        self.print_debug(ce);
    }

    fn show_ru_info(&mut self, repo: &'static Repository, istate: &IndexState) {
        let resolve_undo = istate.resolve_undo.borrow().clone();
        for item in resolve_undo.iter().flat_map(|list| list.iter()) {
            let (path, Some(ui)) = (&item.string, &item.util) else { continue };
            if path.len() < self.max_prefix_len {
                continue; // outside of the prefix
            }
            let ps_matched = self.ps_matched.as_deref_mut();
            if match_pathspec(Some(istate), &self.pathspec, path, self.max_prefix_len, ps_matched, false) == 0 {
                continue; // uninterested
            }
            for (i, (mode, oid)) in ui.mode.iter().zip(&ui.oid).enumerate().filter(|(_, (mode, _))| **mode != 0) {
                let name = repo_find_unique_abbrev(repo, oid, self.abbrev);
                printf!("{}{:06o} {} {}\t", self.tag.resolve_undo, mode, name, i + 1);
                self.write_name(path);
            }
        }
    }

    fn show_files(&mut self, repo: &'static Repository, dir: &mut DirStruct) {
        let istate = repo.index();
        // For cached/deleted files we don't need to even do the readdir
        if self.show_others || self.show_killed {
            if !self.show_others {
                dir.flags |= DIR_COLLECT_KILLED_ONLY;
            }
            fill_directory(dir, &istate, &self.pathspec);
            if self.show_others {
                self.show_other_files(&istate, dir);
            }
            if self.show_killed {
                self.show_killed_files(&istate, dir);
            }
        }

        if !(self.show_cached || self.show_stage || self.show_deleted || self.show_modified) {
            return;
        }

        let mut i = 0;
        while let Some(mut ce) = istate.get(i) {
            if ce.is_sparse_dir() && !self.show_sparse_dirs {
                // This is the first time we've hit a sparse dir,
                // so expansion will leave the first 'i' entries
                // alone.
                istate.ensure_full_index();
                ce = istate.ce(i);
            }
            i += 1;
            let shown = self.show_index_entry(repo, &istate, dir, &ce);
            if shown && self.skipping_duplicates {
                while istate.get(i).is_some_and(|other| other.same_name(&ce)) {
                    i += 1;
                }
            }
        }
    }

    /// The body of the loop of `show_files()`. If duplicates are skipped, it
    /// returns true as soon as the entry has been shown.
    fn show_index_entry(
        &mut self,
        repo: &'static Repository,
        istate: &Rc<IndexState>,
        dir: &mut DirStruct,
        ce: &CeRef,
    ) -> bool {
        // construct_fullname()
        let fullname = [repo.submodule_prefix.get().unwrap_or_default(), ce.name()].concat();

        if dir.flags & DIR_SHOW_IGNORED != 0 && !dir.is_excluded(istate, &fullname, &mut ce_to_dtype(ce)) {
            return false;
        }
        if ce.has(CE_UPDATE) {
            return false;
        }
        if (self.show_cached || self.show_stage) && (!self.show_unmerged || ce.stage() != 0) {
            let tag = match ce.stage() {
                0 if ce.skip_worktree() => self.tag.skip_worktree,
                0 => self.tag.cached,
                _ => self.tag.unmerged,
            };
            self.show_ce(repo, dir, ce, &fullname, tag);
            if self.skipping_duplicates {
                return true;
            }
        }

        if !(self.show_deleted || self.show_modified) || ce.skip_worktree() {
            return false;
        }
        // match_pathspec() is linear in pathspec.nr, so prefilter only
        // the single-pathspec case. Only entries shown by show_ce()
        // satisfy --error-unmatch.
        if self.pathspec.nr() == 1
            && match_pathspec(Some(istate), &self.pathspec, &fullname, self.max_prefix_len, None, is_dir_mode(ce)) == 0
        {
            return false;
        }
        let st = lstat(&fullname);
        if st.is_none() && !is_missing_file_error(errno()) {
            error_errno!("cannot lstat '{}'", b(&fullname));
        }
        if st.is_none() && self.show_deleted {
            self.show_ce(repo, dir, ce, &fullname, self.tag.removed);
            if self.skipping_duplicates {
                return true;
            }
        }
        if self.show_modified && st.is_none_or(|st| istate.ie_modified(ce, &st, 0) != 0) {
            self.show_ce(repo, dir, ce, &fullname, self.tag.modified);
            return true;
        }
        false
    }
}

pub fn cmd_ls_files(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let repo = repo.unwrap_or_else(the_repository);
    let [show_tag, show_valid_bit, show_fsmonitor_bit, show_cached, show_deleted, show_modified] =
        [const { Cell::new(false) }; 6];
    let [show_others, show_stage, show_killed, show_eol, show_unmerged, show_resolve_undo] =
        [const { Cell::new(false) }; 6];
    let [recurse_submodules, error_unmatch, debug_mode, skipping_duplicates, show_sparse_dirs, exc_given] =
        [const { Cell::new(false) }; 6];
    let line_terminator = Cell::new(i32::from(b'\n'));
    let prefix_len = Cell::new(prefix.map_or(0, <[u8]>::len) as i32);
    let abbrev = Cell::new(0);
    let dir_flags = Cell::new(0u32);
    let dir = RefCell::new(DirStruct::default());
    let exclude_list: RefCell<Vec<Vec<u8>>> = RefCell::default();
    let [with_tree, format] = [const { RefCell::new(None) }; 2];
    let options = [
        // Think twice before adding "--nul" synonym to this
        opt_set_int(b'z', "", &line_terminator, "separate paths with the NUL character", 0),
        opt_bool(b't', "", &show_tag, "identify the file status with tags"),
        opt_bool(b'v', "", &show_valid_bit, "use lowercase letters for 'assume unchanged' files"),
        opt_bool(b'f', "", &show_fsmonitor_bit, "use lowercase letters for 'fsmonitor clean' files"),
        opt_bool(b'c', "cached", &show_cached, "show cached files in the output (default)"),
        opt_bool(b'd', "deleted", &show_deleted, "show deleted files in the output"),
        opt_bool(b'm', "modified", &show_modified, "show modified files in the output"),
        opt_bool(b'o', "others", &show_others, "show other files in the output"),
        opt_bit(b'i', "ignored", &dir_flags, "show ignored files in the output", DIR_SHOW_IGNORED),
        opt_bool(b's', "stage", &show_stage, "show staged contents' object name in the output"),
        opt_bool(b'k', "killed", &show_killed, "show files on the filesystem that need to be removed"),
        opt_bit(0, "directory", &dir_flags, "show 'other' directories' names only", DIR_SHOW_OTHER_DIRECTORIES),
        opt_bool(0, "eol", &show_eol, "show line endings of files"),
        opt_negbit(0, "empty-directory", &dir_flags, "don't show empty directories", DIR_HIDE_EMPTY_DIRECTORIES),
        opt_bool(b'u', "unmerged", &show_unmerged, "show unmerged files in the output"),
        opt_bool(0, "resolve-undo", &show_resolve_undo, "show resolve-undo information"),
        opt_callback(b'x', "exclude", "pattern", "skip files matching pattern", |_, arg, unset| {
            let arg = bug_on_opt_neg_noarg(unset, arg);
            exc_given.set(true);
            exclude_list.borrow_mut().push(arg.to_vec());
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(b'X', "exclude-from", "file", "read exclude patterns from <file>", |_, arg, unset| {
            let arg = bug_on_opt_neg_noarg(unset, arg);
            exc_given.set(true);
            dir.borrow_mut().add_patterns_from_file(arg);
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_string(
            0,
            "exclude-per-directory",
            Field { owner: &dir, get: |dir| &mut dir.exclude_per_dir },
            "file",
            "read additional per-directory exclude patterns in <file>",
        ),
        opt_callback(0, "exclude-standard", "", "add the standard git exclusions", |_, arg, unset| {
            bug_on_opt_neg(unset);
            bug_on_opt_arg(arg);
            exc_given.set(true);
            dir.borrow_mut().setup_standard_excludes();
            0
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_set_int(0, "full-name", &prefix_len, "make the output relative to the project top directory", 0)
            .flags(PARSE_OPT_NONEG),
        opt_bool(0, "recurse-submodules", &recurse_submodules, "recurse through submodules"),
        opt_bool(0, "error-unmatch", &error_unmatch, "report an error if any <file> matches no selected path"),
        opt_string(
            0,
            "with-tree",
            &with_tree,
            "tree-ish",
            "pretend that paths removed since <tree-ish> are still present",
        ),
        opt_abbrev(&abbrev, || crate::environment::DEFAULT_ABBREV.get()),
        opt_bool(0, "debug", &debug_mode, "show debugging data"),
        opt_bool(0, "deduplicate", &skipping_duplicates, "suppress duplicate entries"),
        opt_bool(0, "sparse", &show_sparse_dirs, "show sparse directories in the presence of a sparse index"),
        opt_string(0, "format", &format, "format", "format to use for the output").flags(PARSE_OPT_NONEG),
    ];

    show_usage_with_options_if_asked(&args, USAGE, &options);

    repo.settings_mut().command_requires_full_index = false;
    repo_config(Some(repo), &mut git_default_config);
    repo.read_index();

    parse_options(&mut args, prefix, &options, USAGE, 0);
    {
        let mut dir = dir.borrow_mut();
        let pl = dir.add_pattern_list(EXC_CMDL, Some(b"--exclude option"));
        for (i, exclude) in (1..).zip(exclude_list.take()) {
            pl.add_pattern(&exclude, &b""[..].into(), -i);
        }
    }

    if format.borrow().is_some()
        && [&show_stage, &show_others, &show_killed, &show_resolve_undo, &skipping_duplicates, &show_eol, &show_tag]
            .iter()
            .any(|v| v.get())
    {
        usage_msg_opt(
            format_args!("--format cannot be used with -s, -o, -k, -t, --resolve-undo, --deduplicate, --eol"),
            USAGE,
            &options,
        );
    }
    drop(options);

    let mut dir = dir.into_inner();
    dir.flags = dir_flags.get();
    let show_ignored = dir.flags & DIR_SHOW_IGNORED != 0;
    let (show_tag, show_resolve_undo, error_unmatch) = (show_tag.get(), show_resolve_undo.get(), error_unmatch.get());
    let with_tree = with_tree.into_inner();
    let mut ls = LsFiles {
        abbrev: abbrev.get(),
        show_deleted: show_deleted.get(),
        show_cached: show_cached.get(),
        show_others: show_others.get(),
        // There's no point in showing unmerged unless
        // you also show the stage information.
        show_stage: show_stage.get() || show_unmerged.get(),
        show_unmerged: show_unmerged.get(),
        show_modified: show_modified.get(),
        show_killed: show_killed.get(),
        show_valid_bit: show_valid_bit.get(),
        show_fsmonitor_bit: show_fsmonitor_bit.get(),
        line_terminator: line_terminator.get() as u8,
        debug_mode: debug_mode.get(),
        show_eol: show_eol.get(),
        recurse_submodules: recurse_submodules.get(),
        show_sparse_dirs: show_sparse_dirs.get(),
        prefix: prefix.filter(|_| prefix_len.get() != 0),
        format: format.into_inner(),
        ..LsFiles::default()
    };
    ls.skipping_duplicates = skipping_duplicates.get() && !show_tag && !ls.show_stage;

    if show_tag || ls.show_valid_bit || ls.show_fsmonitor_bit {
        ls.tag = Tags {
            cached: "H ",
            unmerged: "M ",
            removed: "R ",
            modified: "C ",
            other: "? ",
            killed: "K ",
            skip_worktree: "S ",
            resolve_undo: "U ",
        };
    }
    let require_work_tree = ls.show_modified || ls.show_others || ls.show_deleted || show_ignored || ls.show_killed;
    let exc_given = exc_given.get() || dir.exclude_per_dir.is_some();

    if require_work_tree && !is_inside_work_tree(repo) {
        setup_work_tree(repo);
    }

    if ls.recurse_submodules
        && (ls.show_deleted
            || ls.show_others
            || ls.show_unmerged
            || ls.show_killed
            || ls.show_modified
            || show_resolve_undo
            || with_tree.is_some())
    {
        die!("ls-files --recurse-submodules unsupported mode");
    }

    if ls.recurse_submodules && error_unmatch {
        die!("ls-files --recurse-submodules does not support --error-unmatch");
    }

    ls.pathspec = parse_pathspec(0, PATHSPEC_PREFER_CWD, prefix, &args);

    // Find common prefix for all pathspec's
    // This is used as a performance optimization which unfortunately cannot
    // be done when recursing into submodules because when a pathspec is
    // given which spans repository boundaries you can't simply remove the
    // submodule entry because the pathspec may match something inside the
    // submodule.
    let max_prefix = if ls.recurse_submodules { None } else { common_prefix(&ls.pathspec).map(<[u8]>::to_vec) };
    ls.max_prefix_len = max_prefix.as_deref().map_or(0, |prefix| without_slash(prefix).len());

    let index = repo.index();
    if let Some(max_prefix) = &max_prefix {
        prune_index(&index, without_slash(max_prefix));
    }

    // Treat unmatching pathspec elements as errors
    if ls.pathspec.nr() != 0 && error_unmatch {
        ls.ps_matched = Some(vec![0; ls.pathspec.nr()]);
    }

    if show_ignored && !ls.show_others && !ls.show_cached {
        die!("ls-files -i must be used with either -o or -c");
    }

    if show_ignored && !exc_given {
        die!("ls-files --ignored needs some exclude pattern");
    }

    // With no flags, we default to showing the cached files
    if !(ls.show_stage
        || ls.show_deleted
        || ls.show_others
        || ls.show_unmerged
        || ls.show_killed
        || ls.show_modified
        || show_resolve_undo)
    {
        ls.show_cached = true;
    }

    if let Some(with_tree) = with_tree {
        // Basic sanity check; show-stages and show-unmerged
        // would not make any sense with this option.
        if ls.show_stage || ls.show_unmerged {
            die!("options '{}' and '{}' cannot be used together", "ls-files --with-tree", "-s/-u");
        }
        index.overlay_tree(&with_tree, max_prefix.as_deref());
    }

    ls.show_files(repo, &mut dir);

    if show_resolve_undo {
        ls.show_ru_info(repo, &index);
    }

    if ls.ps_matched.as_ref().is_some_and(|matched| report_path_error(matched, &ls.pathspec) != 0) {
        eprintf!("Did you forget to 'git add'?\n");
        return 1;
    }
    0
}
