//! `git merge-file`. Ported from builtin/merge-file.c.

use crate::abspath::prefix_filename;
use crate::config::repo_config;
use crate::diff::parse_algorithm_value;
use crate::object::ObjectType;
use crate::object_name::repo_get_oid;
use crate::parse_options::*;
use crate::parse_options_cb::opt_quiet;
use crate::repository::{Repository, the_repository};
use crate::setup::setup_git_directory;
use crate::stdio::stdout;
use crate::usage::b;
use crate::wrapper::{close, fopen_write, open_once};
use crate::xdiff::*;
use crate::xdiff_interface::{
    GIT_XMERGE_STYLE, MAX_XDIFF_SIZE, buffer_is_binary, git_xmerge_config, read_mmblob, read_mmfile,
};
use std::cell::{Cell, RefCell};

const USAGE: &[&str] =
    &["git merge-file [<options>] [-L <name1> [-L <orig> [-L <name2>]]] <file1> <orig-file> <file2>"];

/// Sends the standard error to /dev/null.
fn discard_stderr() -> bool {
    let fd = open_once(b"/dev/null", libc::O_WRONLY, 0);
    if fd < 0 {
        return false;
    }
    // SAFETY: a system call on descriptors, without memory involved.
    let ok = unsafe { libc::dup2(fd, 2) } >= 0;
    if fd != 2 {
        close(fd);
    }
    ok
}

/// Writes the result to the standard output or over the first file.
fn write_result(buf: &[u8], filename: &[u8], prefix: Option<&[u8]>, to_stdout: bool) -> i32 {
    if to_stdout {
        let mut out = stdout();
        out.write(buf);
        if out.error() {
            drop(out);
            return error_errno!("Could not write to {}", b(filename));
        }
        if !out.close_shared() {
            drop(out);
            return error_errno!("Could not close {}", b(filename));
        }
        return 0;
    }
    let Some(mut f) = fopen_write(&prefix_filename(prefix, filename), libc::O_TRUNC) else {
        return error_errno!("Could not open {} for writing", b(filename));
    };
    f.write(buf);
    if f.error() {
        return error_errno!("Could not write to {}", b(filename));
    }
    if !f.close() {
        return error_errno!("Could not close {}", b(filename));
    }
    0
}

pub fn cmd_merge_file(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    // Read the configuration file
    repo_config(repo, &mut |var, value, kvi| git_xmerge_config(var, value, kvi));

    let names = RefCell::new(Vec::<Vec<u8>>::new());
    let [to_stdout, object_id] = [const { Cell::new(false) }; 2];
    let style = Cell::new(GIT_XMERGE_STYLE.get().max(0));
    let [favor, marker_size, quiet] = [const { Cell::new(0) }; 3];
    let flags = Cell::new(0u64);
    let options = [
        opt_bool(b'p', "stdout", &to_stdout, "send results to standard output"),
        opt_bool(0, "object-id", &object_id, "use object IDs instead of filenames"),
        opt_set_int(0, "diff3", &style, "use a diff3 based merge", XDL_MERGE_DIFF3),
        opt_set_int(0, "zdiff3", &style, "use a zealous diff3 based merge", XDL_MERGE_ZEALOUS_DIFF3),
        opt_set_int(0, "ours", &favor, "for conflicts, use our version", XDL_MERGE_FAVOR_OURS),
        opt_set_int(0, "theirs", &favor, "for conflicts, use their version", XDL_MERGE_FAVOR_THEIRS),
        opt_set_int(0, "union", &favor, "for conflicts, use a union version", XDL_MERGE_FAVOR_UNION),
        opt_callback(0, "diff-algorithm", "<algorithm>", "choose a diff algorithm", |_, arg, unset| {
            bug_on_opt_neg(unset);
            let Some(algorithm) = arg.and_then(parse_algorithm_value) else {
                return error!("option diff-algorithm accepts \"myers\", \"minimal\", \"patience\" and \"histogram\"");
            };
            flags.set(flags.get() & !XDF_DIFF_ALGORITHM_MASK | algorithm);
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_integer(0, "marker-size", &marker_size, "for conflicts, use this marker size"),
        opt_quiet(&quiet, "do not warn about conflicts"),
        opt_callback(b'L', "", "name", "set labels for file1/orig-file/file2", |_, arg, unset| {
            bug_on_opt_neg(unset);
            let mut names = names.borrow_mut();
            if names.len() >= 3 {
                return error!("too many labels on the command line");
            }
            names.push(arg.unwrap_or_default().to_vec());
            0
        }),
    ];

    if parse_options(&mut args, prefix, &options, USAGE, 0) != 3 {
        usage_with_options(USAGE, &options);
    }
    if quiet.get() != 0 && !discard_stderr() {
        return error_errno!("failed to redirect stderr to /dev/null");
    }
    if repo.is_none() && object_id.get() {
        // emit the correct "not a git repo" error in this case
        setup_git_directory(the_repository());
    }

    let mut mmfs = Vec::new();
    for arg in &args {
        let mmf = if object_id.get() {
            let r = the_repository();
            match repo_get_oid(r, arg) {
                None => return error!("object '{}' does not exist", b(arg)),
                Some(oid) if oid.is_empty_blob() => Vec::new(),
                Some(oid) => read_mmblob(r.objects(), &oid),
            }
        } else {
            match read_mmfile(&prefix_filename(prefix, arg)) {
                Some(mmf) => mmf,
                None => return -1,
            }
        };
        if mmf.len() > MAX_XDIFF_SIZE || buffer_is_binary(&mmf) {
            return error!("Cannot merge binary files: {}", b(arg));
        }
        mmfs.push(mmf);
    }

    let given = names.borrow();
    let name = |i: usize| given.get(i).unwrap_or(&args[i]);
    let xmp = XmParam {
        xpp: XpParam { flags: flags.get(), ..XpParam::default() },
        marker_size: marker_size.get(),
        level: XDL_MERGE_ZEALOUS_ALNUM,
        favor: favor.get(),
        style: style.get(),
        ancestor: name(1),
        file1: name(0),
        file2: name(2),
    };
    let Ok(result) = xdl_merge(&mmfs[1], &mmfs[0], &mmfs[2], &xmp) else { return -1 };

    if object_id.get() && !to_stdout.get() {
        let r = the_repository();
        let oid = match &result.buf[..] {
            [] => *r.hash_algo().empty_blob(),
            buf => match r.objects().write_object(buf, ObjectType::Blob) {
                Some(oid) => oid,
                None => return error!("Could not write object file"),
            },
        };
        printf!("{}\n", oid);
    } else {
        let ret = write_result(&result.buf, &args[0], prefix, to_stdout.get());
        if ret < 0 {
            return ret;
        }
    }
    result.conflicts.min(127)
}
