//! Applies patches on top of some (arbitrary) version of the SCM. Ported from
//! apply.c.
//!
//! Copyright (C) Linus Torvalds, 2005

use crate::abspath::prefix_filename;
use crate::attr::GITATTRIBUTES_FILE;
use crate::config::repo_config;
use crate::convert::reset_parsed_attributes;
use crate::cstdlib::strtol_i;
use crate::diff::print_stat_summary;
use crate::hash::ObjectId;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::parse_options::*;
use crate::path::{ends_with_path_components, normalize_path};
use crate::quote::{quote_c_style, write_name_quoted};
use crate::read_cache::COMMIT_LOCK;
use crate::repository::Repository;
use crate::setup::have_repository;
use crate::stdio::stdout;
use crate::strbuf;
use crate::usage::{ReportFn, b, errno, set_error_routine, set_warn_routine, strerror};
use crate::wrapper::{close, open};
use crate::xdiff::{XDL_MERGE_FAVOR_OURS, XDL_MERGE_FAVOR_THEIRS, XDL_MERGE_FAVOR_UNION};
use crate::xdiff_interface::git_xmerge_config;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

mod check;
mod header;
mod image;
mod parse;
mod write;

pub use header::parse_git_diff_header;

/// Bits of the `options` of `apply_all_patches()`: accept inaccurate eof
pub const APPLY_OPT_INACCURATE_EOF: u32 = 1 << 0;
/// accept inaccurate line count
pub const APPLY_OPT_RECOUNT: u32 = 1 << 1;

pub const VERBOSITY_SILENT: i32 = -1;
pub const VERBOSITY_NORMAL: i32 = 0;
pub const VERBOSITY_VERBOSE: i32 = 1;

/// apply.c isn't equipped to handle arbitrarily large patches, because
/// it intermingles `unsigned long` with `int` for the type used to store
/// buffer lengths.
///
/// Only process patches that are just shy of 1 GiB large in order to
/// avoid any truncation or overflow issues.
const MAX_APPLY_SIZE: usize = 1024 * 1024 * 1023;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WsErrorAction {
    Nowarn,
    Warn,
    Die,
    Correct,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WsIgnore {
    None,
    Change,
}

/// The status of a path. `ToBeDeleted`
/// is needed to deal with a case where two paths A and B
/// are swapped by first renaming A to B and then renaming B to A;
/// moving A to B should not be prevented due to presence of B as we
/// will remove it in a later patch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PathState {
    /// The result of the patch with this index has the contents.
    Patched(usize),
    /// A previously applied patch has already removed the path.
    WasDeleted,
    /// A later patch would remove the path.
    ToBeDeleted,
}

/// `struct apply_state`
pub struct ApplyState {
    pub prefix: Option<&'static [u8]>,
    pub lock_file: LockFile,

    // These control what gets looked at and modified
    /// this is not a dry-run
    pub apply: bool,
    /// apply to the index only
    pub cached: bool,
    /// preimage must match working tree, don't actually apply
    pub check: bool,
    /// preimage must match the indexed version
    pub check_index: bool,
    /// check_index && apply
    pub update_index: bool,
    /// add intent-to-add entries to the index
    pub ita_only: bool,

    // These control cosmetic aspect of the output
    /// just show a diffstat, and don't actually apply
    pub diffstat: bool,
    /// just show a numeric diffstat, and don't actually apply
    pub numstat: bool,
    /// just report creation, deletion, etc, and don't actually apply
    pub summary: bool,

    // These boolean parameters control how the apply is done
    pub allow_overlap: bool,
    pub apply_in_reverse: bool,
    pub apply_with_reject: bool,
    pub no_add: bool,
    pub threeway: bool,
    pub unidiff_zero: bool,
    pub unsafe_paths: bool,
    pub allow_empty: bool,

    // Other non boolean parameters
    pub repo: &'static Repository,
    pub index_file: Option<Vec<u8>>,
    /// Compared with [`VERBOSITY_NORMAL`] and the like; `-q` and `-v` count.
    pub apply_verbosity: i32,
    /// 0 or `XDL_MERGE_FAVOR_*`
    pub merge_variant: i32,
    pub fake_ancestor: Option<Vec<u8>>,
    patch_input_file: Vec<u8>,
    pub line_termination: i32,
    pub root: Vec<u8>,
    pub p_value: i32,
    pub p_value_known: bool,
    pub p_context: u32,

    /// Exclude and include path parameters; true for include
    limit_by_name: Vec<(Vec<u8>, bool)>,
    has_include: bool,

    // Various "current state"
    /// current line number
    linenr: i32,
    /// We need to keep track of how symlinks in the preimage are
    /// manipulated by the patches.  A patch to add a/b/c where a/b
    /// is a symlink should not be allowed to affect the directory
    /// the symlink points at, but if the same patch removes a/b,
    /// it is perfectly fine, as the patch removes a/b to make room
    /// to create a directory a/b so that a/b/c can be created.
    removed_symlinks: HashSet<Vec<u8>>,
    kept_symlinks: HashSet<Vec<u8>>,

    /// For "diff-stat" like behaviour, we keep track of the biggest change
    /// we've seen, and the longest filename. That allows us to do simple
    /// scaling.
    max_change: i32,
    max_len: usize,

    /// Records filenames that have been touched, in order to handle
    /// the case where more than one patches touch the same file.
    fn_table: HashMap<Vec<u8>, PathState>,

    /// This is to save reporting routines before
    /// installing muting
    /// routines when silent.
    saved_routines: Option<(Option<ReportFn>, Option<ReportFn>)>,

    // These control whitespace errors
    ws_error_action: WsErrorAction,
    ws_ignore_action: WsIgnore,
    /// Given by an option or the configuration
    whitespace_action_given: bool,
    whitespace_error: i32,
    squelch_whitespace_errors: i32,
    applied_after_fixing_ws: i32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BinaryMethod {
    DeltaDeflated,
    LiteralDeflated,
}

/// This represents one "hunk" from a patch, starting with
/// "@@ -oldpos,oldlines +newpos,newlines @@" marker, or a binary one.
/// `leading` and `trailing` are the number of context lines.
#[derive(Clone, Default, Debug)]
pub struct Fragment<'a> {
    pub leading: u64,
    pub trailing: u64,
    pub oldpos: u64,
    pub oldlines: u64,
    pub newpos: u64,
    pub newlines: u64,
    /// The text of the hunk, or the inflated data.
    pub patch: Cow<'a, [u8]>,
    pub method: Option<BinaryMethod>,
    pub rejected: bool,
    pub linenr: i32,
}

/// This represents a "patch" to a file, both metainfo changes
/// such as creation/deletion, filemode and content changes represented
/// as a series of fragments.
#[derive(Clone, Default, Debug)]
pub struct Patch<'a> {
    pub new_name: Option<Vec<u8>>,
    pub old_name: Option<Vec<u8>>,
    pub def_name: Option<Vec<u8>>,
    pub old_mode: u32,
    pub new_mode: u32,
    /// -1 = unknown, 0 = false, 1 = true
    pub is_new: i32,
    /// -1 = unknown, 0 = false, 1 = true
    pub is_delete: i32,
    pub rejected: bool,
    pub ws_rule: u32,
    pub lines_added: i32,
    pub lines_deleted: i32,
    pub score: i32,
    /// first line specifying delete/new/rename/copy
    pub extension_linenr: i32,
    pub is_toplevel_relative: bool,
    pub inaccurate_eof: bool,
    pub is_binary: bool,
    pub is_copy: bool,
    pub is_rename: bool,
    pub recount: bool,
    pub conflicted_threeway: bool,
    pub direct_to_threeway: bool,
    pub crlf_in_old: bool,
    pub fragments: Vec<Fragment<'a>>,
    pub result: Vec<u8>,
    pub old_oid_prefix: Vec<u8>,
    pub new_oid_prefix: Vec<u8>,
    /// three-way fallback result
    pub threeway_stage: [Option<ObjectId>; 3],
}

/// What `%s` prints.
fn or_null(name: &Option<Vec<u8>>) -> &[u8] {
    name.as_deref().unwrap_or(b"(null)")
}

fn quoted(name: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    quote_c_style(name, &mut out, 0);
    out
}

impl Patch<'_> {
    /// The new name, or the old one of a deletion.
    fn name(&self) -> &[u8] {
        self.new_name.as_ref().or(self.old_name.as_ref()).map_or(b"", |name| name)
    }

    /// The old name, or the new one of a creation.
    fn any_old_name(&self) -> &[u8] {
        self.old_name.as_ref().or(self.new_name.as_ref()).map_or(b"", |name| name)
    }

    /// The name for `say_patch_name()`.
    fn display_name(&self) -> Vec<u8> {
        match (&self.old_name, &self.new_name) {
            (Some(old), Some(new)) if old != new => [&quoted(old)[..], b" => ", &quoted(new)].concat(),
            _ => quoted(self.name()),
        }
    }

    fn touches_attributes(&self) -> bool {
        [&self.new_name, &self.old_name]
            .into_iter()
            .flatten()
            .any(|name| ends_with_path_components(name, GITATTRIBUTES_FILE))
    }
}

fn mute_routine(_: &[u8]) {}

fn show_file_mode_name(newdelete: &str, mode: u32, name: &[u8]) {
    if mode != 0 {
        printf!(" {newdelete} mode {mode:06o} {}\n", b(name));
    } else {
        printf!(" {newdelete} {}\n", b(name));
    }
}

fn show_mode_change(p: &Patch<'_>, show_name: bool) {
    if p.old_mode != 0 && p.new_mode != 0 && p.old_mode != p.new_mode {
        printf!(" mode change {:06o} => {:06o}", p.old_mode, p.new_mode);
        if show_name {
            printf!(" {}", b(or_null(&p.new_name)));
        }
        printf!("\n");
    }
}

fn show_rename_copy(p: &Patch<'_>) {
    let renamecopy = if p.is_rename { "rename" } else { "copy" };
    let (old, new) = (or_null(&p.old_name), or_null(&p.new_name));

    // Find common prefix
    let common = old.iter().zip(new).take_while(|(a, b)| a == b);
    let common = common.enumerate().filter(|(_, (c, _))| **c == b'/').last().map_or(0, |(i, _)| i + 1);
    if common != 0 {
        printf!(
            " {renamecopy} {}{{{} => {}}} ({}%)\n",
            b(&old[..common]),
            b(&old[common..]),
            b(&new[common..]),
            p.score
        );
    } else {
        printf!(" {renamecopy} {} => {} ({}%)\n", b(old), b(new), p.score);
    }
    show_mode_change(p, false);
}

fn summary_patch_list(list: &[Patch<'_>]) {
    for p in list {
        if p.is_new != 0 {
            show_file_mode_name("create", p.new_mode, or_null(&p.new_name));
        } else if p.is_delete != 0 {
            show_file_mode_name("delete", p.old_mode, or_null(&p.old_name));
        } else if p.is_rename || p.is_copy {
            show_rename_copy(p);
        } else if p.score != 0 {
            printf!(" rewrite {} ({}%)\n", b(or_null(&p.new_name)), p.score);
            show_mode_change(p, false);
        } else {
            show_mode_change(p, true);
        }
    }
}

impl ApplyState {
    /// `init_apply_state()`
    pub fn new(repo: &'static Repository, prefix: Option<&'static [u8]>) -> Option<ApplyState> {
        let mut state = ApplyState {
            prefix,
            lock_file: LockFile::new(),
            apply: true,
            cached: false,
            check: false,
            check_index: false,
            update_index: false,
            ita_only: false,
            diffstat: false,
            numstat: false,
            summary: false,
            allow_overlap: false,
            apply_in_reverse: false,
            apply_with_reject: false,
            no_add: false,
            threeway: false,
            unidiff_zero: false,
            unsafe_paths: false,
            allow_empty: false,
            repo,
            index_file: None,
            apply_verbosity: VERBOSITY_NORMAL,
            merge_variant: 0,
            fake_ancestor: None,
            patch_input_file: Vec::new(),
            line_termination: b'\n'.into(),
            root: Vec::new(),
            p_value: 1,
            p_value_known: false,
            p_context: u32::MAX,
            limit_by_name: Vec::new(),
            has_include: false,
            linenr: 1,
            removed_symlinks: HashSet::new(),
            kept_symlinks: HashSet::new(),
            max_change: 0,
            max_len: 0,
            fn_table: HashMap::new(),
            saved_routines: None,
            ws_error_action: WsErrorAction::Warn,
            ws_ignore_action: WsIgnore::None,
            whitespace_action_given: false,
            whitespace_error: 0,
            squelch_whitespace_errors: 5,
            applied_after_fixing_ws: 0,
        };

        // git_apply_config()
        let whitespace = repo.config_get_string("apply.whitespace");
        let ignorewhitespace = repo.config_get_string("apply.ignorewhitespace");
        repo_config(Some(repo), &mut git_xmerge_config);

        if let Some(option) = whitespace {
            if !state.parse_whitespace_option(&option) {
                return None;
            }
        }
        if let Some(option) = ignorewhitespace {
            if !state.parse_ignorewhitespace_option(&option) {
                return None;
            }
        }
        Some(state)
    }

    fn parse_whitespace_option(&mut self, option: &[u8]) -> bool {
        // Please update $__git_whitespacelist in git-completion.bash,
        // Documentation/git-apply.adoc, and Documentation/git-am.adoc
        // when you add new options.
        self.ws_error_action = match option {
            b"warn" => WsErrorAction::Warn,
            b"nowarn" => WsErrorAction::Nowarn,
            b"error" => WsErrorAction::Die,
            b"error-all" => {
                self.squelch_whitespace_errors = 0;
                WsErrorAction::Die
            }
            b"strip" | b"fix" => WsErrorAction::Correct,
            _ => {
                error!("unrecognized whitespace option '{}'", b(option));
                return false;
            }
        };
        self.whitespace_action_given = true;
        true
    }

    fn parse_ignorewhitespace_option(&mut self, option: &[u8]) -> bool {
        self.ws_ignore_action = match option {
            b"no" | b"false" | b"never" | b"none" => WsIgnore::None,
            b"change" => WsIgnore::Change,
            _ => {
                error!("unrecognized whitespace ignore option '{}'", b(option));
                return false;
            }
        };
        true
    }

    /// `check_apply_state()`: completes the options, and returns whether they
    /// can be used together.
    pub fn check_options(&mut self, force_apply: bool) -> bool {
        let is_not_gitdir = !have_repository();
        let outside = |option: &str| {
            error!("'{option}' outside a repository");
            false
        };

        if self.apply_with_reject && self.threeway {
            error!("options '--reject' and '--3way' cannot be used together");
            return false;
        }
        if self.threeway {
            if is_not_gitdir {
                return outside("--3way");
            }
            self.check_index = true;
        }
        if self.apply_with_reject {
            self.apply = true;
            if self.apply_verbosity == VERBOSITY_NORMAL {
                self.apply_verbosity = VERBOSITY_VERBOSE;
            }
        }
        let report_only = self.diffstat || self.numstat || self.summary || self.check || self.fake_ancestor.is_some();
        if !force_apply && report_only {
            self.apply = false;
        }
        if self.check_index && is_not_gitdir {
            return outside("--index");
        }
        if self.cached {
            if is_not_gitdir {
                return outside("--cached");
            }
            self.check_index = true;
        }
        if self.check_index || is_not_gitdir {
            self.ita_only = false;
        }
        if self.check_index {
            self.unsafe_paths = false;
        }

        if self.apply_verbosity <= VERBOSITY_SILENT {
            self.saved_routines = Some((set_error_routine(Some(mute_routine)), set_warn_routine(Some(mute_routine))));
        }
        true
    }

    fn set_default_whitespace_mode(&mut self) {
        if !self.whitespace_action_given {
            self.ws_error_action = if self.apply { WsErrorAction::Warn } else { WsErrorAction::Nowarn };
        }
    }

    fn show_stats(&self, patch: &Patch<'_>) {
        let mut qname = quoted(patch.name());

        // "scale" the filename
        let max = self.max_len.min(50);
        if qname.len() > max {
            let cut = qname.len() + 3 - max;
            let slash = qname[cut..].iter().position(|&c| c == b'/').unwrap_or(0);
            qname.splice(..cut + slash, *b"...");
        }

        printf!(" {}{} |", b(&qname), " ".repeat(max.saturating_sub(qname.len())));
        if patch.is_binary {
            printf!("  Bin\n");
            return;
        }

        // scale the add/delete
        let max = max as i32;
        let max = if max + self.max_change > 70 { 70 - max } else { self.max_change };
        let (mut add, mut del) = (patch.lines_added, patch.lines_deleted);
        if self.max_change > 0 {
            let scale = |n: i32| (n * max + self.max_change / 2) / self.max_change;
            let total = scale(add + del);
            add = scale(add);
            del = total - add;
        }
        printf!(
            "{:5} {}{}\n",
            patch.lines_added + patch.lines_deleted,
            "+".repeat(add.max(0) as usize),
            "-".repeat(del.max(0) as usize)
        );
    }

    fn stat_patch_list(&self, list: &[Patch<'_>]) {
        for patch in list {
            self.show_stats(patch);
        }
        let adds = list.iter().map(|patch| patch.lines_added).sum();
        let dels = list.iter().map(|patch| patch.lines_deleted).sum();
        print_stat_summary(&mut stdout(), list.len() as i32, adds, dels);
    }

    fn numstat_patch_list(&self, list: &[Patch<'_>]) {
        for patch in list {
            if patch.is_binary {
                printf!("-\t-\t");
            } else {
                printf!("{}\t{}\t", patch.lines_added, patch.lines_deleted);
            }
            write_name_quoted(patch.name(), &mut stdout(), self.line_termination as u8);
        }
    }

    fn patch_stats(&mut self, patch: &Patch<'_>) {
        self.max_change = self.max_change.max(patch.lines_added + patch.lines_deleted);
        for name in [&patch.old_name, &patch.new_name].into_iter().flatten() {
            self.max_len = self.max_len.max(quoted(name).len());
        }
    }

    fn read_apply_cache(&self) {
        match &self.index_file {
            Some(file) => {
                self.repo.index().read_from(file, self.repo.git_dir());
            }
            None => {
                self.repo.read_index();
            }
        }
    }

    /// Try to apply a patch.
    ///
    /// Returns
    ///  -128 if a bad error happened (like patch unreadable)
    ///  -1 if patch did not apply and user cannot deal with it
    ///   0 if the patch applied
    ///   1 if the patch did not apply but user might fix it
    fn apply_patch(&mut self, fd: i32, filename: &[u8], options: u32) -> i32 {
        self.patch_input_file = filename.to_vec();
        self.linenr = 1;

        // owns the patch text
        let mut buf = Vec::new();
        if strbuf::read(&mut buf, fd, 0) < 0 {
            error_errno!("failed to read patch");
            return -128;
        }
        if buf.len() >= MAX_APPLY_SIZE {
            error!("patch too large");
            return -128;
        }
        let res = self.apply_patch_text(&buf, options);
        self.fn_table.clear();
        res
    }

    fn apply_patch_text(&mut self, buf: &[u8], options: u32) -> i32 {
        let mut list = Vec::new();
        let (mut skipped_patch, mut flush_attributes) = (false, false);
        let mut offset = 0;
        while offset < buf.len() {
            let mut patch = Patch {
                inaccurate_eof: options & APPLY_OPT_INACCURATE_EOF != 0,
                recount: options & APPLY_OPT_RECOUNT != 0,
                ..Patch::default()
            };
            match self.parse_chunk(&buf[offset..], &mut patch) {
                Ok(nr) => offset += nr,
                Err(-128) => return -128,
                Err(_) => break,
            }
            if self.apply_in_reverse {
                parse::reverse_patch(&mut patch);
            }
            if self.use_patch(&patch) {
                self.patch_stats(&patch);
                flush_attributes |= patch.touches_attributes();
                list.push(patch);
            } else {
                if self.apply_verbosity > VERBOSITY_NORMAL {
                    eprintf!("{}\n", tr!("Skipped patch '{}'.", b(&patch.display_name())));
                }
                skipped_patch = true;
            }
        }
        if self.apply_in_reverse {
            list.reverse();
        }

        if list.is_empty() && !skipped_patch {
            if self.allow_empty {
                return 0;
            }
            error!("No valid patches in input (allow with \"--allow-empty\")");
            return -128;
        }

        if self.whitespace_error != 0 && self.ws_error_action == WsErrorAction::Die {
            self.apply = false;
        }

        self.update_index = (self.check_index || self.ita_only) && self.apply;
        if self.update_index && !self.lock_file.is_locked() {
            match &self.index_file {
                Some(file) => self.lock_file.hold(self.repo, file, LOCK_DIE_ON_ERROR),
                None => self.repo.hold_locked_index(&mut self.lock_file, LOCK_DIE_ON_ERROR),
            };
        }

        if self.check_index || self.update_index {
            self.read_apply_cache();
        }

        if self.check || self.apply {
            match self.check_patch_list(&mut list) {
                Err(-128) => return -128,
                Err(_) if !self.apply_with_reject => return -1,
                _ => {}
            }
        }

        if self.apply {
            match self.write_out_results(&list) {
                None => return -128,
                // with --3way, we still need to write the index out
                Some(false) => return if self.apply_with_reject { -1 } else { 1 },
                Some(true) => {}
            }
        }

        if !self.build_fake_ancestor(&list) {
            return -128;
        }

        if self.apply_verbosity > VERBOSITY_SILENT {
            if self.diffstat {
                self.stat_patch_list(&list);
            }
            if self.numstat {
                self.numstat_patch_list(&list);
            }
            if self.summary {
                summary_patch_list(&list);
            }
        }

        if flush_attributes {
            reset_parsed_attributes();
        }
        0
    }

    /// `apply_all_patches()`: returns the exit code.
    pub fn apply_all_patches(&mut self, args: &[Vec<u8>], options: u32) -> i32 {
        let res = self.apply_files(args, options);
        self.lock_file.rollback();

        if let Some((error, warn)) = self.saved_routines.take() {
            set_error_routine(error);
            set_warn_routine(warn);
        }

        match res {
            0.. => res,
            -1 => 1,
            _ => 128,
        }
    }

    fn apply_files(&mut self, args: &[Vec<u8>], options: u32) -> i32 {
        let mut errs = 0;
        let mut read_stdin = true;

        for arg in args {
            let res = if arg == b"-" {
                self.apply_patch(0, b"<stdin>", options)
            } else {
                let arg = prefix_filename(self.prefix, arg);
                let fd = open(&arg, libc::O_RDONLY, 0);
                if fd < 0 {
                    error!("can't open patch '{}': {}", b(&arg), strerror(errno()));
                    return -128;
                }
                self.set_default_whitespace_mode();
                let res = self.apply_patch(fd, &arg, options);
                close(fd);
                res
            };
            read_stdin = false;
            if res < 0 {
                return res;
            }
            errs |= res;
        }
        self.set_default_whitespace_mode();
        if read_stdin {
            let res = self.apply_patch(0, b"<stdin>", options);
            if res < 0 {
                return res;
            }
            errs |= res;
        }

        let errors = self.whitespace_error;
        if errors != 0 {
            let squelched = errors - self.squelch_whitespace_errors;
            if self.squelch_whitespace_errors != 0 && squelched > 0 {
                warning!(
                    "{}",
                    trn!(
                        squelched as u64,
                        "squelched {} whitespace error",
                        "squelched {} whitespace errors",
                        squelched
                    )
                );
            }
            let adds =
                || trn!(errors as u64, "{} line adds whitespace errors.", "{} lines add whitespace errors.", errors);
            let fixed = self.applied_after_fixing_ws;
            if self.ws_error_action == WsErrorAction::Die {
                error!("{}", adds());
                return -128;
            }
            if fixed != 0 && self.apply {
                warning!(
                    "{}",
                    trn!(
                        fixed as u64,
                        "{} line applied after fixing whitespace errors.",
                        "{} lines applied after fixing whitespace errors.",
                        fixed
                    )
                );
            } else {
                warning!("{}", adds());
            }
        }

        if self.update_index && !self.repo.index().write_locked(&mut self.lock_file, COMMIT_LOCK) {
            error!("Unable to write new index file");
            return -128;
        }
        i32::from(errs != 0)
    }
}

/// Leaves the arguments that are not options in `args`.
pub fn apply_parse_options(
    args: &mut Vec<Vec<u8>>,
    state: &mut ApplyState,
    force_apply: &Cell<bool>,
    options: &Cell<u32>,
    apply_usage: &[&str],
) {
    let prefix = state.prefix;
    let verbosity = Cell::new(state.apply_verbosity);
    let state = RefCell::new(state);
    macro_rules! field {
        ($name:ident) => {
            Field { owner: &state, get: |state: &mut &mut ApplyState| &mut state.$name }
        };
    }
    let limit = |arg: Option<&[u8]>, unset: bool, include: bool| {
        bug_on_opt_neg(unset);
        let mut state = state.borrow_mut();
        state.limit_by_name.push((arg.unwrap_or_default().to_vec(), include));
        state.has_include |= include;
        0
    };
    let space_change = |arg: Option<&[u8]>, unset: bool| {
        bug_on_opt_arg(arg);
        state.borrow_mut().ws_ignore_action = if unset { WsIgnore::None } else { WsIgnore::Change };
        0
    };
    let favor = |name, help, variant| opt_set_int(0, name, field!(merge_variant), help, variant).flags(PARSE_OPT_NONEG);

    let mut table = vec![
        opt_callback(0, "exclude", "path", "don't apply changes matching the given path", |_, arg, unset| {
            limit(arg, unset, false)
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(0, "include", "path", "apply changes matching the given path", |_, arg, unset| {
            limit(arg, unset, true)
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(b'p', "", "num", "remove <num> leading slashes from traditional diff paths", |_, arg, unset| {
            bug_on_opt_neg(unset);
            let arg = arg.unwrap_or_default();
            let Some(p_value) = strtol_i(arg).filter(|p| *p >= 0) else {
                die!("option -p expects a non-negative integer, got '{}'", b(arg));
            };
            let mut state = state.borrow_mut();
            state.p_value = p_value;
            state.p_value_known = true;
            0
        }),
        opt_bool(0, "no-add", field!(no_add), "ignore additions made by the patch"),
        opt_bool(0, "stat", field!(diffstat), "instead of applying the patch, output diffstat for the input"),
        opt_noop_noarg(0, "allow-binary-replacement"),
        opt_noop_noarg(0, "binary"),
        opt_bool(0, "numstat", field!(numstat), "show number of added and deleted lines in decimal notation"),
        opt_bool(0, "summary", field!(summary), "instead of applying the patch, output a summary for the input"),
        opt_bool(0, "check", field!(check), "instead of applying the patch, see if the patch is applicable"),
        opt_bool(0, "index", field!(check_index), "make sure the patch is applicable to the current index"),
        opt_bool(b'N', "intent-to-add", field!(ita_only), "mark new files with `git add --intent-to-add`"),
        opt_bool(0, "cached", field!(cached), "apply a patch without touching the working tree"),
        opt_bool(0, "unsafe-paths", field!(unsafe_paths), "accept a patch that touches outside the working area")
            .flags(PARSE_OPT_NOCOMPLETE),
        opt_bool(0, "apply", force_apply, "also apply the patch (use with --stat/--summary/--check)"),
        opt_bool(b'3', "3way", field!(threeway), "attempt three-way merge, fall back on normal patch if that fails"),
        favor("ours", "for conflicts, use our version", XDL_MERGE_FAVOR_OURS),
        favor("theirs", "for conflicts, use their version", XDL_MERGE_FAVOR_THEIRS),
        favor("union", "for conflicts, use a union version", XDL_MERGE_FAVOR_UNION),
        opt_filename(
            0,
            "build-fake-ancestor",
            field!(fake_ancestor),
            "build a temporary index based on embedded index information",
        ),
        // Think twice before adding "--nul" synonym to this
        opt_set_int(b'z', "", field!(line_termination), "paths are separated with NUL character", 0),
        opt_unsigned(b'C', "", field!(p_context), "ensure at least <n> lines of context match"),
        opt_callback(
            0,
            "whitespace",
            "action",
            "detect new or modified lines that have whitespace errors",
            |_, arg, unset| {
                bug_on_opt_neg(unset);
                if state.borrow_mut().parse_whitespace_option(arg.unwrap_or_default()) { 0 } else { -1 }
            },
        ),
        opt_callback(
            0,
            "ignore-space-change",
            "",
            "ignore changes in whitespace when finding context",
            |_, arg, unset| space_change(arg, unset),
        )
        .flags(PARSE_OPT_NOARG),
        opt_callback(
            0,
            "ignore-whitespace",
            "",
            "ignore changes in whitespace when finding context",
            |_, arg, unset| space_change(arg, unset),
        )
        .flags(PARSE_OPT_NOARG),
        opt_bool(b'R', "reverse", field!(apply_in_reverse), "apply the patch in reverse"),
        opt_bool(0, "unidiff-zero", field!(unidiff_zero), "don't expect at least one line of context"),
        opt_bool(0, "reject", field!(apply_with_reject), "leave the rejected hunks in corresponding *.rej files"),
        opt_bool(0, "allow-overlap", field!(allow_overlap), "allow overlapping hunks"),
    ];
    table.extend(opt_verbosity(&verbosity));
    table.extend([
        opt_bit(
            0,
            "inaccurate-eof",
            options,
            "tolerate incorrectly detected missing new-line at the end of file",
            APPLY_OPT_INACCURATE_EOF,
        ),
        opt_bit(0, "recount", options, "do not trust the line counts in the hunk headers", APPLY_OPT_RECOUNT),
        opt_callback(0, "directory", "root", "prepend <root> to all filenames", |_, arg, unset| {
            bug_on_opt_neg(unset);
            let arg = arg.unwrap_or_default();
            let Some(mut root) = normalize_path(arg) else {
                return error!("unable to normalize directory: '{}'", b(arg));
            };
            strbuf::complete(&mut root, b'/');
            state.borrow_mut().root = root;
            0
        }),
        opt_bool(0, "allow-empty", field!(allow_empty), "don't return error for empty patches"),
    ]);

    parse_options(args, prefix, &table, apply_usage, 0);
    drop(table);

    let state = state.into_inner();
    state.apply_verbosity = verbosity.get();
    if state.merge_variant != 0 && !state.threeway {
        die!("--ours, --theirs, and --union require --3way");
    }
}
