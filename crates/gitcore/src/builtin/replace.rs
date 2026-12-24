//! `git replace`. Ported from builtin/replace.c.
//!
//! Copyright (c) 2008 Christian Couder
//!
//! Based on builtin/tag.c by Kristian Høgsberg and Carlos Rica that was itself
//! based on git-tag.sh and mktag.c by Linus Torvalds.

use crate::commit::{
    CommitExtraHeader, NO_GRAFT_FILE_DEPRECATED_ADVICE, for_each_mergetag, lookup_commit_reference, remove_signature,
};
use crate::config::repo_config;
use crate::cstdlib::c_str;
use crate::editor::launch_editor;
use crate::environment::git_default_config;
use crate::gettext::Translated;
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::object::ObjectType;
use crate::object_file::{INDEX_FORMAT_CHECK, INDEX_WRITE_OBJECT, hash_object_file, index_fd};
use crate::object_name::repo_get_oid;
use crate::parse_options::*;
use crate::path::repo_git_path;
use crate::refs::{RefNamespace, RefValue, check_refname_format, get_main_ref_store, ref_namespace};
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, finish_command, run_command, start_command};
use crate::strbuf;
use crate::tag::lookup_tag;
use crate::usage::b;
use crate::wildmatch::wildmatch;
use crate::wrapper::{close, fopen_or_warn, unlink_or_warn};
use std::cell::{Cell, RefCell};
use std::sync::atomic::Ordering::Relaxed;

const USAGE: &[&str] = &[
    "git replace [-f] <object> <replacement>",
    "git replace [-f] --edit <object>",
    "git replace [-f] --graft <commit> [<parent>...]",
    "git replace [-f] --convert-graft-file",
    "git replace -d <object>...",
    "git replace [--format=<format>] [-l [<pattern>]]",
];

#[derive(Clone, Copy)]
enum ReplaceFormat {
    Short,
    Medium,
    Long,
}

/// The type to show; C prints `(null)` for a missing object.
fn type_name(r: &'static Repository, oid: &ObjectId) -> &'static str {
    r.objects().object_type(oid).map_or("(null)", ObjectType::name)
}

fn list_replace_refs(pattern: Option<&[u8]>, format: Option<&[u8]>) -> i32 {
    let r = the_repository();
    let pattern = pattern.unwrap_or(b"*");
    // Please update _git_replace() in git-completion.bash when
    // you add new format
    let format = match format {
        None | Some(b"" | b"short") => ReplaceFormat::Short,
        Some(b"medium") => ReplaceFormat::Medium,
        Some(b"long") => ReplaceFormat::Long,
        Some(format) => {
            return error!("invalid replace format '{}'\nvalid formats are 'short', 'medium' and 'long'", b(format));
        }
    };
    get_main_ref_store(r).for_each_replace_ref(&mut |ref_| {
        if !wildmatch(pattern, ref_.name, 0) {
            return 0;
        }
        match format {
            ReplaceFormat::Short => printf!("{}\n", b(ref_.name)),
            ReplaceFormat::Medium => printf!("{} -> {}\n", b(ref_.name), ref_.oid),
            ReplaceFormat::Long => {
                let Some(object) = repo_get_oid(r, ref_.name) else {
                    return error!("failed to resolve '{}' as a valid ref", b(ref_.name));
                };
                let (obj_type, repl_type) = (type_name(r, &object), type_name(r, &ref_.oid));
                printf!("{} ({}) -> {} ({})\n", b(ref_.name), obj_type, ref_.oid, repl_type);
            }
        }
        0
    });
    0
}

fn replace_ref_name(oid: &ObjectId) -> Vec<u8> {
    xstrfmt!("{}{}", b(ref_namespace(RefNamespace::Replace).ref_), oid)
}

/// `for_each_replace_name()` with `delete_replace_ref()`
fn delete_replace_refs(args: &[Vec<u8>]) -> i32 {
    let r = the_repository();
    let mut had_error = 0;
    for arg in args {
        let Some(oid) = repo_get_oid(r, arg) else {
            error!(raw "failed to resolve '{}' as a valid ref", b(arg));
            had_error = 1;
            continue;
        };
        let ref_ = replace_ref_name(&oid);
        let Some(value) = get_main_ref_store(r).read_ref(&ref_) else {
            error!("replace ref '{}' not found", oid);
            had_error = 1;
            continue;
        };
        if get_main_ref_store(r).delete_ref(None, &ref_, Some(&value), 0) != 0 {
            had_error = 1;
            continue;
        }
        printf!("{}\n", tr!("Deleted replace ref '{}'", oid));
    }
    had_error
}

/// The name of the reference and its value, which is null if it is missing.
fn check_ref_valid(object: &ObjectId, force: bool) -> Option<(Vec<u8>, ObjectId)> {
    let r = the_repository();
    let ref_ = replace_ref_name(object);
    if !check_refname_format(&ref_, 0) {
        error!("'{}' is not a valid ref name", b(&ref_));
        return None;
    }
    let prev = get_main_ref_store(r).read_ref(&ref_);
    if prev.is_some() && !force {
        error!("replace ref '{}' already exists", b(&ref_));
        return None;
    }
    Some((ref_, prev.unwrap_or_else(|| r.hash_algo().null_oid())))
}

fn replace_object_oid(object_ref: &[u8], object: &ObjectId, replace_ref: &[u8], repl: &ObjectId, force: bool) -> i32 {
    let r = the_repository();
    let (obj_type, repl_type) = (type_name(r, object), type_name(r, repl));
    if !force && obj_type != repl_type {
        return error!(
            "Objects must be of the same type.\n'{}' points to a replaced object of type '{}'\nwhile '{}' points to a replacement object of type '{}'.",
            b(object_ref),
            obj_type,
            b(replace_ref),
            repl_type
        );
    }
    let Some((ref_, prev)) = check_ref_valid(object, force) else { return -1 };
    let mut err = Vec::new();
    let mut transaction = get_main_ref_store(r).transaction_begin(0);
    let updated = transaction
        .update(&ref_, Some(RefValue::Oid(repl)), Some(RefValue::Oid(&prev)), 0, None, &mut err)
        .and_then(|()| transaction.commit(&mut err));
    if updated.is_err() {
        return error!("{}", b(&err));
    }
    0
}

fn replace_object(object_ref: &[u8], replace_ref: &[u8], force: bool) -> i32 {
    let r = the_repository();
    let Some(object) = repo_get_oid(r, object_ref) else {
        return error!("failed to resolve '{}' as a valid ref", b(object_ref));
    };
    let Some(repl) = repo_get_oid(r, replace_ref) else {
        return error!("failed to resolve '{}' as a valid ref", b(replace_ref));
    };
    replace_object_oid(object_ref, &object, replace_ref, &repl, force)
}

/// Writes the contents of an object to a file. If `raw`, then the raw contents
/// are printed according to the type. Otherwise, we pretty-print the contents
/// for human editing.
fn export_object(oid: &ObjectId, type_: ObjectType, raw: bool, filename: &[u8]) -> i32 {
    let fd = crate::wrapper::open(filename, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC, 0o666);
    if fd < 0 {
        return error_errno!("unable to open {} for writing", b(filename));
    }
    let mut cmd = ChildProcess::new();
    let format = if raw { type_.name() } else { "-p" };
    cmd.args = ["--no-replace-objects", "cat-file", format, &oid.to_string()].map(|arg| arg.as_bytes().to_vec()).into();
    cmd.git_cmd = true;
    cmd.out = fd;
    if run_command(&mut cmd) != 0 {
        return error!("cat-file reported failure");
    }
    0
}

/// Reads a previously exported (and possibly edited) object back from a file,
/// and writes the result to the object database.
fn import_object(type_: ObjectType, raw: bool, filename: &[u8]) -> Option<ObjectId> {
    let r = the_repository();
    let fd = crate::wrapper::open(filename, libc::O_RDONLY, 0);
    if fd < 0 {
        error_errno!("unable to open {} for reading", b(filename));
        return None;
    }
    if raw || type_ != ObjectType::Tree {
        let Some(st) = crate::wrapper::fstat(fd) else {
            error_errno!("unable to fstat {}", b(filename));
            close(fd);
            return None;
        };
        // index_fd close()s fd for us
        let oid = index_fd(&r.index(), fd, &st, type_, None, INDEX_FORMAT_CHECK | INDEX_WRITE_OBJECT);
        if oid.is_none() {
            error!("unable to write object to database");
        }
        return oid;
    }

    let mut cmd = ChildProcess::new();
    cmd.args = vec![b"mktree".to_vec()];
    cmd.git_cmd = true;
    cmd.in_ = fd;
    cmd.out = -1;
    if start_command(&mut cmd) != 0 {
        close(fd);
        error!("unable to spawn mktree");
        return None;
    }
    let mut result = Vec::new();
    if strbuf::read(&mut result, cmd.out, r.hash_algo().hexsz() + 1) < 0 {
        error_errno!("unable to read from mktree");
        close(fd);
        close(cmd.out);
        return None;
    }
    close(cmd.out);
    if finish_command(&mut cmd) != 0 {
        error!("mktree reported failure");
        return None;
    }
    let oid = get_oid_hex(&result, r.hash_algo());
    if oid.is_none() {
        error!("mktree did not return an object name");
    }
    oid
}

fn edit_and_replace(object_ref: &[u8], force: bool, raw: bool) -> i32 {
    let r = the_repository();
    let Some(old_oid) = repo_get_oid(r, object_ref) else {
        return error!("not a valid object name: '{}'", b(object_ref));
    };
    let Some(type_) = r.objects().object_type(&old_oid) else {
        return error!("unable to get object type for {}", old_oid);
    };
    if check_ref_valid(&old_oid, force).is_none() {
        return -1;
    }
    let tmpfile = repo_git_path(r, "REPLACE_EDITOBJ");
    if export_object(&old_oid, type_, raw, &tmpfile) != 0 {
        return -1;
    }
    if launch_editor(&tmpfile, None, &[]) < 0 {
        return error!("editing object file failed");
    }
    let Some(new_oid) = import_object(type_, raw, &tmpfile) else { return -1 };
    if old_oid == new_oid {
        return error!("new object is the same as the old one: '{}'", old_oid);
    }
    replace_object_oid(object_ref, &old_oid, b"replacement", &new_oid, force)
}

fn replace_parents(buf: &mut Vec<u8>, args: &[Vec<u8>]) -> i32 {
    let r = the_repository();
    let hexsz = r.hash_algo().hexsz();
    // find existing parents
    let parent_start = hexsz + 6; // "tree " + "hex sha1" + "\n"
    let mut parent_end = parent_start;
    while buf[parent_end..].starts_with(b"parent ") {
        parent_end += hexsz + 8; // "parent " + "hex sha1" + "\n"
    }
    // prepare new parents
    let mut new_parents = Vec::new();
    for arg in args {
        let Some(oid) = repo_get_oid(r, arg) else { return error!("not a valid object name: '{}'", b(arg)) };
        let Some(commit) = lookup_commit_reference(r, &oid) else {
            return error!("could not parse {} as a commit", b(arg));
        };
        addf!(new_parents, "parent {}\n", commit.object.oid);
    }
    // replace existing parents with new ones
    buf.splice(parent_start..parent_end, new_parents);
    0
}

fn check_one_mergetag(extra: &CommitExtraHeader, args: &[Vec<u8>]) -> i32 {
    let r = the_repository();
    let ref_ = &args[0];
    let tag_oid = hash_object_file(r.hash_algo(), &extra.value, ObjectType::Tag);
    let Some(tag) = lookup_tag(r, &tag_oid) else { return error!("bad mergetag in commit '{}'", b(ref_)) };
    if tag.parse_buffer(r, &extra.value) != 0 {
        return error!("malformed mergetag in commit '{}'", b(ref_));
    }
    // iterate over new parents
    for arg in &args[1..] {
        let Some(oid) = repo_get_oid(r, arg) else { return error!("not a valid object name: '{}'", b(arg)) };
        if tag.tagged_oid() == oid {
            return 0; // found
        }
    }
    error!(
        "original commit '{}' contains mergetag '{}' that is discarded; use --edit instead of --graft",
        b(ref_),
        tag_oid
    )
}

fn create_graft(args: &[Vec<u8>], force: bool, gentle: bool) -> i32 {
    let r = the_repository();
    let old_ref = &args[0];
    let Some(old_oid) = repo_get_oid(r, old_ref) else { return error!("not a valid object name: '{}'", b(old_ref)) };
    let Some(commit) = lookup_commit_reference(r, &old_oid) else { return error!("could not parse {}", b(old_ref)) };
    let mut buf = commit.buffer(r).to_vec();
    if replace_parents(&mut buf, &args[1..]) < 0 {
        return -1;
    }
    if remove_signature(&mut buf) {
        warning!("the original commit '{}' has a gpg signature", b(old_ref));
        warning!("the signature will be removed in the replacement commit!");
    }
    if for_each_mergetag(r, commit, &mut |_, extra| check_one_mergetag(extra, args)) != 0 {
        return -1;
    }
    let Some(new_oid) = r.objects().write_object(&buf, ObjectType::Commit) else {
        return error!("could not write replacement commit for: '{}'", b(old_ref));
    };
    if commit.object.oid == new_oid {
        if gentle {
            warning!("graft for '{}' unnecessary", commit.object.oid);
            return 0;
        }
        return error!("new commit is the same as the old one: '{}'", commit.object.oid);
    }
    replace_object_oid(old_ref, &commit.object.oid, b"replacement", &new_oid, force)
}

fn convert_graft_file(force: bool) -> i32 {
    let graft_file = the_repository().graft_file();
    let Some(mut fp) = fopen_or_warn(graft_file) else { return -1 };
    let (mut buf, mut err) = (Vec::new(), Vec::new());

    NO_GRAFT_FILE_DEPRECATED_ADVICE.store(true, Relaxed);
    while strbuf::getline(&mut buf, &mut fp) {
        let line = c_str(&buf);
        if line.starts_with(b"#") {
            continue;
        }
        let args: Vec<Vec<u8>> =
            line.split(|&c| crate::ctype::isspace(c)).filter(|arg| !arg.is_empty()).map(<[u8]>::to_vec).collect();
        if !args.is_empty() && create_graft(&args, force, true) != 0 {
            addf!(err, "\n\t{}", b(line));
        }
    }
    fp.close();
    if err.is_empty() {
        return unlink_or_warn(graft_file);
    }
    warning!("could not convert the following graft(s):\n{}", b(&err));
    -1
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Unspecified,
    List,
    Delete,
    Edit,
    Graft,
    ConvertGraftFile,
    Replace,
}

pub fn cmd_replace(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let (force, raw) = (Cell::new(false), Cell::new(false));
    let format = RefCell::new(None);
    let cmdmode = Cell::new(Mode::Unspecified);
    let options = [
        opt_cmdmode(b'l', "list", &cmdmode, "list replace refs", Mode::List),
        opt_cmdmode(b'd', "delete", &cmdmode, "delete replace refs", Mode::Delete),
        opt_cmdmode(b'e', "edit", &cmdmode, "edit existing object", Mode::Edit),
        opt_cmdmode(b'g', "graft", &cmdmode, "change a commit's parents", Mode::Graft),
        opt_cmdmode(0, "convert-graft-file", &cmdmode, "convert existing graft file", Mode::ConvertGraftFile),
        opt_bool(b'f', "force", &force, "replace the ref if it exists").flags(PARSE_OPT_NOCOMPLETE),
        opt_bool(0, "raw", &raw, "do not pretty-print contents for --edit"),
        opt_string(0, "format", &format, "format", "use this format"),
    ];

    disable_replace_refs();
    repo_config(Some(the_repository()), &mut |var, value, kvi| git_default_config(var, value, kvi));
    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);
    let usage = |msg: Translated| -> ! { usage_msg_opt(msg, USAGE, &options) };
    let (force, raw, format) = (force.get(), raw.get(), format.borrow());
    let mode = match cmdmode.get() {
        Mode::Unspecified if argc > 0 => Mode::Replace,
        Mode::Unspecified => Mode::List,
        mode => mode,
    };

    if format.is_some() && mode != Mode::List {
        usage(tr!("--format cannot be used when not listing"));
    }
    if force && matches!(mode, Mode::List | Mode::Delete) {
        usage(tr!("-f only makes sense when writing a replacement"));
    }
    if raw && mode != Mode::Edit {
        usage(tr!("--raw only makes sense with --edit"));
    }
    match mode {
        Mode::Delete if argc < 1 => usage(tr!("-d needs at least one argument")),
        Mode::Delete => delete_replace_refs(&args),
        Mode::Replace if argc != 2 => usage(tr!("bad number of arguments")),
        Mode::Replace => replace_object(&args[0], &args[1], force),
        Mode::Edit if argc != 1 => usage(tr!("-e needs exactly one argument")),
        Mode::Edit => edit_and_replace(&args[0], force, raw),
        Mode::Graft if argc < 1 => usage(tr!("-g needs at least one argument")),
        Mode::Graft => create_graft(&args, force, false),
        Mode::ConvertGraftFile if argc != 0 => usage(tr!("--convert-graft-file takes no argument")),
        Mode::ConvertGraftFile => i32::from(convert_graft_file(force) != 0),
        Mode::List | Mode::Unspecified => {
            if argc > 1 {
                usage(tr!("only one pattern can be given with -l"));
            }
            list_replace_refs(args.first().map(Vec::as_slice), format.as_deref())
        }
    }
}
