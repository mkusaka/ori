//! Ported from builtin/difftool.c.
//!
//! This is a wrapper around the GIT_EXTERNAL_DIFF-compatible
//! git-difftool--helper script.
//!
//! This script exports GIT_EXTERNAL_DIFF and GIT_PAGER for use by git.
//! The GIT_DIFF* variables are exported for use by git-difftool--helper.
//!
//! Any arguments that are unknown to this script are forwarded to 'git diff'.
//!
//! Copyright (C) 2016 Johannes Schindelin

use crate::abspath::absolute_path;
use crate::config::{KeyValueInfo, git_config_bool, repo_config};
use crate::copy::copy_file;
use crate::cstdlib::{at, strtoul_octal};
use crate::dir::remove_dir_recursively;
use crate::entry::{Checkout, checkout_entry};
use crate::environment::git_default_config;
use crate::hash::ObjectId;
use crate::hex::parse_oid_hex;
use crate::lockfile::LockFile;
use crate::object::{ObjectType, s_isgitlink};
use crate::object_file::index_fd;
use crate::parse_options::{
    OptString, PARSE_OPT_HIDDEN, PARSE_OPT_KEEP_DASHDASH, PARSE_OPT_KEEP_UNKNOWN_OPT, PARSE_OPT_NONEG,
    die_for_incompatible_opts, opt_bool, opt_set_int, opt_string, parse_options,
};
use crate::path::safe_create_leading_directories;
use crate::read_cache::{ADD_CACHE_JUST_APPEND, COMMIT_LOCK, IndexState, make_transient_cache_entry};
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command, run_command, start_command};
use crate::setup::{have_repository, setup_work_tree};
use crate::stdio::Stream;
use crate::strbuf;
use crate::strmap::StrMap;
use crate::usage::{b, set_c_format};
use crate::wrapper::{
    getenv, git_mkdtemp, lstat, mkdir, open, s_islnk, s_isreg, setenv, stat, symlink, unlink, write_file_buf,
};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;

const BUILTIN_DIFFTOOL_USAGE: [&str; 1] = ["git difftool [<options>] [<commit> [<commit>]] [--] [<path>...]"];

struct DifftoolOptions {
    has_symlinks: bool,
    symlinks: bool,
    trust_exit_code: bool,
}

impl DifftoolOptions {
    fn config(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        match var {
            b"difftool.trustexitcode" => self.trust_exit_code = git_config_bool(var, value),
            b"core.symlinks" => self.has_symlinks = git_config_bool(var, value),
            _ => return git_default_config(var, value, kvi),
        }
        0
    }
}

fn print_tool_help() -> i32 {
    let mut cmd = ChildProcess { git_cmd: true, ..ChildProcess::default() };
    cmd.args(["mergetool", "--tool-help=diff"]);
    run_command(&mut cmd)
}

struct IndexInfo {
    lmode: u32,
    rmode: u32,
    loid: ObjectId,
    roid: ObjectId,
    status: u8,
}

/// Errors are reported.
fn parse_index_info(repo: &'static Repository, line: &[u8]) -> Option<IndexInfo> {
    fn expect(p: &[u8], c: u8) -> Option<&[u8]> {
        if p.first() == Some(&c) {
            return Some(&p[1..]);
        }
        set_c_format(format_args!("expected '{}', got '%c'", char::from(c)));
        // At the end of the line, that character ends the message.
        error!("expected '{}', got '{}'", char::from(c), b(&[at(p, 0)]));
        None
    }
    // strtol() of C
    fn mode(p: &[u8]) -> (u32, &[u8]) {
        let (value, len) = strtoul_octal(p);
        (value as u32, &p[len..])
    }
    let oid = |p| {
        let parsed = parse_oid_hex(p, repo.hash_algo());
        if parsed.is_none() {
            error!("expected object ID, got '{}'", b(p));
        }
        parsed
    };
    let (lmode, p) = mode(expect(line, b':')?);
    let (rmode, p) = mode(expect(p, b' ')?);
    let (loid, p) = oid(expect(p, b' ')?)?;
    let (roid, p) = oid(expect(p, b' ')?)?;
    let p = expect(p, b' ')?;
    let Some(&status) = p.first() else {
        error!("missing status");
        return None;
    };
    if p.get(1).is_some_and(|c| !c.is_ascii_digit()) {
        error!("unexpected trailer: '{}'", b(&p[1..]));
        return None;
    }
    Some(IndexInfo { lmode, rmode, loid, roid, status })
}

/// `add_path()`: avoids double slashes in symlink targets.
fn join(base: &[u8], path: &[u8]) -> Vec<u8> {
    let sep: &[u8] = if base.is_empty() || base.ends_with(b"/") { b"" } else { b"/" };
    [base, sep, path].concat()
}

/// Determine whether we can simply reuse the file in the worktree. Fills in an
/// unknown `oid` then.
fn use_wt_file(repo: &'static Repository, workdir: &[u8], name: &[u8], oid: &mut ObjectId) -> bool {
    let path = join(workdir, name);
    let Some(st) = lstat(&path).filter(|st| !s_islnk(st.st_mode)) else { return false };
    let fd = open(&path, libc::O_RDONLY, 0);
    if fd < 0 {
        return false;
    }
    match index_fd(&repo.index(), fd, &st, ObjectType::Blob, Some(name), 0) {
        Some(wt_oid) if oid.is_null() => {
            *oid = wt_oid;
            true
        }
        wt_oid => wt_oid == Some(*oid),
    }
}

/// The contents of the left and right side: the targets of symlinks, or an
/// object ID surrounded by brief text for submodules.
type Pairs = StrMap<[Vec<u8>; 2]>;

const LEFT: usize = 0;
const RIGHT: usize = 1;

fn add_left_or_right(map: &mut Pairs, path: &[u8], content: &[u8], side: usize) {
    // Upstream keeps it as a string in a buffer of this size.
    let content = content.split(|&c| c == 0).next().unwrap_or_default();
    let content = &content[..content.len().min(libc::PATH_MAX as usize - 1)];
    map.get_or_insert_with(path, Default::default)[side] = content.to_vec();
}

fn changed_files(repo: &'static Repository, index_path: &[u8], workdir: &[u8]) -> HashSet<Vec<u8>> {
    let git_dir = absolute_path(repo.git_dir());
    let command = |args: &[&str]| {
        let mut cmd = ChildProcess {
            no_stdin: true,
            git_cmd: true,
            clean_on_exit: true,
            dir: Some(workdir.to_vec()),
            ..ChildProcess::default()
        };
        cmd.arg("--git-dir").arg(&git_dir).arg("--work-tree").arg(workdir).args(args);
        cmd.env([b"GIT_INDEX_FILE=", index_path].concat());
        cmd
    };

    let mut update_index = command(&["update-index", "--really-refresh", "-q", "--unmerged"]);
    update_index.no_stdout = true;
    update_index.no_stderr = true;
    // Ignore any errors of update-index
    run_command(&mut update_index);

    let mut diff_files = command(&["diff-files", "--name-only", "-z"]);
    diff_files.out = -1;
    if start_command(&mut diff_files) != 0 {
        die!("could not obtain raw diff");
    }
    let mut result = HashSet::new();
    let mut fp = Stream::from_fd(diff_files.out);
    let mut buf = Vec::new();
    while strbuf::getdelim(&mut buf, &mut fp, 0) {
        result.insert(buf.clone());
    }
    drop(fp);
    if finish_command(&mut diff_files) != 0 {
        die!("diff-files did not exit properly");
    }
    result
}

fn ensure_leading_directories(repo: &'static Repository, path: &[u8]) -> bool {
    let res = safe_create_leading_directories(Some(repo), path);
    if res.is_err() {
        error!("could not create leading directories of '{}'", b(path));
    }
    res.is_ok()
}

/// Unconditional writing of a plain regular file is what
/// "git difftool --dir-diff" wants to do for symlinks.  We are preparing two
/// temporary directories to be fed to a Git-unaware tool that knows how to
/// show a diff of two directories (e.g. "diff -r A B").
///
/// Because the tool is Git-unaware, if a symbolic link appears in either of
/// these temporary directories, it will try to dereference and show the
/// difference of the target of the symbolic link, which is not what we want,
/// as the goal of the dir-diff mode is to produce an output that is logically
/// equivalent to what "git diff" produces.
///
/// Most importantly, we want to get textual comparison of the result of the
/// readlink(2).  get_symlink() provides that---it returns the contents of
/// the symlink that gets written to a regular file to force the external tool
/// to compare the readlink(2) result as text, even on a filesystem that is
/// capable of doing a symbolic link.
fn get_symlink(repo: &'static Repository, has_symlinks: bool, oid: &ObjectId, path: &[u8]) -> Vec<u8> {
    if !oid.is_null() {
        return match repo.objects().read_object(oid) {
            Some((_, data)) => data,
            None => die!("could not read object {} for symlink {}", oid, b(path)),
        };
    }
    // The symlink is unknown to Git so read from the filesystem
    if has_symlinks {
        return strbuf::readlink(path).unwrap_or_else(|| die!("could not read symlink {}", b(path)));
    }
    let mut link = Vec::new();
    if strbuf::read_file(&mut link, path) != 0 {
        // Upstream takes the length for an error.
        die!("could not read symlink file {}", b(path));
    }
    link
}

fn checkout_path(mode: u32, oid: &ObjectId, path: &[u8], state: &Checkout) -> bool {
    make_transient_cache_entry(mode, oid, path, 0, None).is_some_and(|ce| checkout_entry(&ce, state, None, None) == 0)
}

/// Write the file contents for the left and right sides of the difftool
/// dir-diff representation for submodules and symlinks. Symlinks and submodules
/// are written as regular text files so that external diff tools can diff them
/// as text files, resulting in behavior that is analogous to what "git diff"
/// displays for symlink and submodule diffs.
fn write_standin_files(repo: &'static Repository, entries: &Pairs, dirs: [&[u8]; 2]) {
    for (path, contents) in entries.iter() {
        for (dir, content) in dirs.iter().zip(contents).filter(|(_, content)| !content.is_empty()) {
            let file = join(dir, path);
            ensure_leading_directories(repo, &file);
            unlink(&file);
            // write_file() completes the line
            let newline: &[u8] = if content.ends_with(b"\n") { b"" } else { b"\n" };
            write_file_buf(&file, &[content, newline].concat());
        }
    }
}

/// Puts the file of the work tree into the right directory.
fn link_or_copy(repo: &'static Repository, symlinks: bool, from: &[u8], to: &[u8]) -> bool {
    if symlinks {
        if symlink(from, to) != 0 {
            error_errno!("could not symlink '{}' to '{}'", b(from), b(to));
            return false;
        }
        return true;
    }
    let mode = stat(from).map_or(0o644, |st| st.st_mode.into());
    if !copy_file(repo, to, from, mode) {
        error!(raw "could not copy '{}' to '{}'", b(from), b(to));
        return false;
    }
    true
}

fn run_dir_diff(
    repo: &'static Repository,
    dt_options: &DifftoolOptions,
    extcmd: Option<&[u8]>,
    prefix: Option<&[u8]>,
    child: &mut ChildProcess,
) -> i32 {
    let workdir = repo.work_tree().unwrap_or_else(|| BUG!("no work tree"));

    // Setup temp directories
    let mut tmpdir = absolute_path(&getenv("TMPDIR").unwrap_or_else(|| b"/tmp".to_vec()));
    strbuf::trim_trailing_dir_sep(&mut tmpdir);
    tmpdir.extend(b"/git-difftool.XXXXXX");
    let template = tmpdir.clone();
    if !git_mkdtemp(&mut tmpdir) {
        error!("could not create '{}'", b(&template));
        return 1;
    }
    let ldir = [&tmpdir[..], b"/left/"].concat();
    let rdir = [&tmpdir[..], b"/right/"].concat();
    mkdir(&ldir, 0o700);
    mkdir(&rdir, 0o700);

    let lstate = Checkout { base_dir: ldir.clone(), force: true, ..Checkout::default() };
    let rstate = Checkout { base_dir: rdir.clone(), force: true, ..Checkout::default() };
    let wtindex = IndexState::new(repo);
    let mut working_tree_dups = HashSet::new();
    let mut submodules = Pairs::new();
    let mut symlinks = Pairs::new();

    child.no_stdin = true;
    child.git_cmd = true;
    child.clean_on_exit = true;
    child.dir = prefix.map(<[u8]>::to_vec);
    child.out = -1;
    if start_command(child) != 0 {
        die!("could not obtain raw diff");
    }
    let mut fp = Stream::from_fd(child.out);

    // Build index info for left and right sides of the diff
    let mut nr = 0;
    let (mut info, mut lpath, mut rpath) = (Vec::new(), Vec::new(), Vec::new());
    while strbuf::getdelim(&mut info, &mut fp, 0) {
        if info.starts_with(b"::") {
            die!(
                raw "combined diff formats ('-c' and '--cc') are not supported in\n\
                 directory diff mode ('-d' and '--dir-diff')."
            );
        }
        let Some(IndexInfo { lmode, rmode, loid, mut roid, status }) = parse_index_info(repo, &info) else { break };
        if !strbuf::getdelim(&mut lpath, &mut fp, 0) {
            break;
        }
        let src_path = &lpath[..];
        nr += 1;
        let dst_path = if !matches!(status, b'C' | b'R') {
            src_path
        } else if strbuf::getdelim(&mut rpath, &mut fp, 0) {
            &rpath[..]
        } else {
            break;
        };

        if s_isgitlink(lmode) || s_isgitlink(rmode) {
            let left = format!("Subproject commit {loid}");
            add_left_or_right(&mut submodules, src_path, left.as_bytes(), LEFT);
            let dirty = if loid == roid { "-dirty" } else { "" };
            let right = format!("Subproject commit {roid}{dirty}");
            add_left_or_right(&mut submodules, dst_path, right.as_bytes(), RIGHT);
            continue;
        }

        let is_link = |mode: u32| s_islnk(mode as libc::mode_t);
        if is_link(lmode) {
            let content = get_symlink(repo, dt_options.has_symlinks, &loid, src_path);
            add_left_or_right(&mut symlinks, src_path, &content, LEFT);
        }
        if is_link(rmode) {
            let content = get_symlink(repo, dt_options.has_symlinks, &roid, dst_path);
            add_left_or_right(&mut symlinks, dst_path, &content, RIGHT);
        }

        if lmode != 0 && status != b'C' && !checkout_path(lmode, &loid, src_path, &lstate) {
            error!(raw "could not write '{}'", b(src_path));
            return 1;
        }

        // Avoid duplicate working_tree entries
        if rmode == 0 || is_link(rmode) || !working_tree_dups.insert(dst_path.to_vec()) {
            continue;
        }
        if !use_wt_file(repo, workdir, dst_path, &mut roid) {
            if !checkout_path(rmode, &roid, dst_path, &rstate) {
                error!(raw "could not write '{}'", b(dst_path));
                return 1;
            }
        } else if !roid.is_null() {
            // Changes in the working tree need special treatment since they
            // are not part of the index.
            if let Some(ce2) = wtindex.make_entry(rmode, &roid, dst_path, 0, 0) {
                wtindex.add_entry(ce2, ADD_CACHE_JUST_APPEND);
            }
            let to = join(&rdir, dst_path);
            if !ensure_leading_directories(repo, &to) {
                error!("could not create directory for '{}'", b(dst_path));
                return 1;
            }
            if !link_or_copy(repo, dt_options.symlinks, &join(workdir, dst_path), &to) {
                return 1;
            }
        }
    }
    drop(fp);
    if finish_command(child) != 0 {
        error!("error occurred running diff --raw");
        return 1;
    }
    if nr == 0 {
        return 0;
    }

    // Changes to submodules require special treatment.This loop writes a
    // temporary file to both the left and right directories to show the
    // change in the recorded SHA1 for the submodule.
    write_standin_files(repo, &submodules, [&ldir, &rdir]);

    // Symbolic links require special treatment. The standard "git diff"
    // shows only the link itself, not the contents of the link target.
    // This loop replicates that behavior.
    write_standin_files(repo, &symlinks, [&ldir, &rdir]);

    let mut cmd = ChildProcess::default();
    if let Some(extcmd) = extcmd {
        cmd.arg(extcmd);
    } else {
        cmd.arg("difftool--helper");
        cmd.git_cmd = true;
        setenv("GIT_DIFFTOOL_DIRDIFF", b"true");
    }
    cmd.arg(&ldir).arg(&rdir);
    let mut ret = run_command(&mut cmd);

    // TODO: audit for interaction with sparse-index.
    wtindex.ensure_full_index();

    // If the diff includes working copy files and those files were modified
    // during the diff, then the changes should be copied back to the working
    // tree. Do not copy back files when symlinks are used and the external
    // tool did not replace the original link with a file.
    //
    // These hashes are loaded lazily since they aren't needed in the common
    // case of --symlinks and the difftool updating files through the symlink.
    let mut modified = None;
    let mut err = false;
    for ce in (0..).map_while(|i| wtindex.get(i)) {
        let name = ce.name();
        let theirs = join(&rdir, name);
        let Some(st) = lstat(&theirs).filter(|st| s_isreg(st.st_mode)) else { continue };

        if modified.is_none() {
            let path = [&tmpdir[..], b"/wtindex"].concat();
            let mut lock = LockFile::default();
            if lock.hold(repo, &path, 0) < 0 || !wtindex.write_locked(&mut lock, COMMIT_LOCK) {
                error!("could not write {}", b(&path));
                return 1;
            }
            modified = Some((changed_files(repo, &path, workdir), changed_files(repo, &path, &rdir)));
        }
        let Some((wt_modified, tmp_modified)) = &modified else { continue };
        if !tmp_modified.contains(name) {
            continue;
        }
        let ours = join(workdir, name);
        if wt_modified.contains(name) {
            warning!("both files modified: '{}' and '{}'.", b(&ours), b(&theirs));
            warning!("working tree file has been left.");
            warning!("{}", "");
            err = true;
        } else if unlink(&ours) != 0 || !copy_file(repo, &ours, &theirs, st.st_mode.into()) {
            warning_errno!("could not copy '{}' to '{}'", b(&theirs), b(&ours));
        }
    }

    if err {
        warning!("temporary files exist in '{}'.", b(&tmpdir));
        warning!("you may want to cleanup or recover these.");
        ret = 1;
    } else {
        remove_dir_recursively(&tmpdir, 0);
        if ret != 0 {
            warning!("failed: {}", ret);
        }
    }
    if ret < 0 { 1 } else { ret }
}

fn run_file_diff(prompt: i32, prefix: Option<&[u8]>, child: &mut ChildProcess) -> i32 {
    child.env("GIT_PAGER=").env("GIT_EXTERNAL_DIFF=git-difftool--helper");
    if prompt > 0 {
        child.env("GIT_DIFFTOOL_PROMPT=true");
    } else if prompt == 0 {
        child.env("GIT_DIFFTOOL_NO_PROMPT=true");
    }
    child.git_cmd = true;
    child.dir = prefix.map(<[u8]>::to_vec);
    run_command(child)
}

pub fn cmd_difftool(mut args: Vec<Vec<u8>>, prefix: Option<&[u8]>, repo: Option<&'static Repository>) -> i32 {
    let repo = repo.unwrap_or_else(crate::repository::the_repository);
    let mut dt_options = DifftoolOptions { has_symlinks: true, symlinks: true, trust_exit_code: false };
    repo_config(Some(repo), &mut |var, value, kvi| dt_options.config(var, value, kvi));

    let use_gui_tool: Cell<Option<bool>> = Cell::new(None);
    let dir_diff = Cell::new(false);
    let prompt = Cell::new(-1i32);
    let tool_help = Cell::new(false);
    let no_index = Cell::new(false);
    let symlinks = Cell::new(dt_options.has_symlinks);
    let trust_exit_code = Cell::new(dt_options.trust_exit_code);
    let difftool_cmd: RefCell<OptString> = RefCell::new(None);
    let extcmd: RefCell<OptString> = RefCell::new(None);
    let options = [
        opt_bool(b'g', "gui", &use_gui_tool, "use `diff.guitool` instead of `diff.tool`"),
        opt_bool(b'd', "dir-diff", &dir_diff, "perform a full-directory diff"),
        opt_set_int(b'y', "no-prompt", &prompt, "do not prompt before launching a diff tool", 0).flags(PARSE_OPT_NONEG),
        opt_set_int(0, "prompt", &prompt, "", 1).flags(PARSE_OPT_NONEG | PARSE_OPT_HIDDEN),
        opt_bool(0, "symlinks", &symlinks, "use symlinks in dir-diff mode"),
        opt_string(b't', "tool", &difftool_cmd, "tool", "use the specified diff tool"),
        opt_bool(0, "tool-help", &tool_help, "print a list of diff tools that may be used with `--tool`"),
        opt_bool(
            0,
            "trust-exit-code",
            &trust_exit_code,
            "make 'git-difftool' exit when an invoked diff tool returns a non-zero exit code",
        ),
        opt_string(b'x', "extcmd", &extcmd, "command", "specify a custom command for viewing diffs"),
        opt_bool(0, "no-index", &no_index, "passed to `diff`"),
    ];
    parse_options(
        &mut args,
        prefix,
        &options,
        &BUILTIN_DIFFTOOL_USAGE,
        PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_DASHDASH,
    );
    dt_options.symlinks = symlinks.get();
    dt_options.trust_exit_code = trust_exit_code.get();

    if tool_help.get() {
        return print_tool_help();
    }

    if !no_index.get() && !have_repository() {
        die!("difftool requires worktree or --no-index");
    }
    if !no_index.get() {
        setup_work_tree(repo);
        setenv("GIT_DIR", &absolute_path(repo.git_dir()));
        setenv("GIT_WORK_TREE", &absolute_path(repo.work_tree().unwrap_or_else(|| BUG!("no work tree"))));
    } else if dir_diff.get() {
        die!("options '{}' and '{}' cannot be used together", "--dir-diff", "--no-index");
    }

    let difftool_cmd = difftool_cmd.borrow();
    let extcmd = extcmd.borrow();
    die_for_incompatible_opts(&[
        (use_gui_tool.get() == Some(true), "--gui"),
        (difftool_cmd.is_some(), "--tool"),
        (extcmd.is_some(), "--extcmd"),
    ]);

    // Explicitly specified GUI option is forwarded to git-mergetool--lib.sh;
    // empty or unset means "use the difftool.guiDefault config or default to
    // false".
    if let Some(gui) = use_gui_tool.get() {
        setenv("GIT_MERGETOOL_GUI", if gui { b"true" } else { b"false" });
    }

    if let Some(tool) = &*difftool_cmd {
        if tool.is_empty() {
            die!("no <tool> given for --tool=<tool>");
        }
        setenv("GIT_DIFF_TOOL", tool);
    }
    if let Some(cmd) = &*extcmd {
        if cmd.is_empty() {
            die!("no <cmd> given for --extcmd=<cmd>");
        }
        setenv("GIT_DIFFTOOL_EXTCMD", cmd);
    }
    setenv("GIT_DIFFTOOL_TRUST_EXIT_CODE", if dt_options.trust_exit_code { b"true" } else { b"false" });

    // In directory diff mode, 'git-difftool--helper' is called once to compare
    // the a / b directories. In file diff mode, 'git diff' will invoke a
    // separate instance of 'git-difftool--helper' for each file that changed.
    let mut child = ChildProcess::default();
    child.arg("diff");
    if no_index.get() {
        child.arg("--no-index");
    }
    if dir_diff.get() {
        child.args(["--raw", "--no-abbrev", "-z"]);
    }
    child.args(&args);

    if dir_diff.get() {
        return run_dir_diff(repo, &dt_options, extcmd.as_deref(), prefix, &mut child);
    }
    run_file_diff(prompt.get(), prefix, &mut child)
}
