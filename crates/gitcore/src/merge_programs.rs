//! The programs behind `git merge -s resolve` and `git merge -s octopus`, and
//! the one that merges a single file for them. Ported from
//! git-merge-resolve.sh, git-merge-octopus.sh and git-merge-one-file.sh, with
//! what these use of git-sh-setup.sh.
//!
//! Copyright (c) 2005 Linus Torvalds
//! Copyright (c) 2005 Junio C Hamano

use crate::exec_cmd::setup_path;
use crate::run_command::{ChildProcess, capture_command, run_command};
use crate::stdio::exit;
use crate::strbuf::read_file;
use crate::usage::b;
use crate::wrapper::{chdir, close, getenv, open, rmdir, setenv, stat, unlink, write_in_full};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

/// Runs a command of Git and returns its exit code.
fn git<S: AsRef<[u8]>>(args: impl IntoIterator<Item = S>) -> i32 {
    let mut cmd = ChildProcess { git_cmd: true, ..ChildProcess::default() };
    cmd.args(args);
    run_command(&mut cmd)
}

/// `$(git ...)`: the exit code, and the output without the newlines at its end.
fn capture<S: AsRef<[u8]>>(args: impl IntoIterator<Item = S>, no_stderr: bool) -> (i32, Vec<u8>) {
    let mut cmd = ChildProcess { git_cmd: true, no_stderr, ..ChildProcess::default() };
    cmd.args(args);
    let mut out = Vec::new();
    let ret = capture_command(&mut cmd, &mut out, 0);
    while out.last() == Some(&b'\n') {
        out.pop();
    }
    (ret, out)
}

/// What sourcing git-sh-setup does.
fn setup(args: &[Vec<u8>], usage: &str, long_usage: &str, subdirectory_ok: bool) {
    setup_path();

    if args.get(1).is_some_and(|arg| arg == b"-h") {
        let program = args[0].rsplit(|&c| c == b'/').next().unwrap_or_default();
        let dashless = b(program).to_string().replacen('-', " ", 1);
        printf!("usage: {} {}\n", dashless, usage);
        if !long_usage.is_empty() {
            printf!("\n{}\n", long_usage);
        }
        exit(0);
    }

    let (status, git_dir) = capture(["rev-parse", "--git-dir"], false);
    if status != 0 {
        exit(status);
    }
    if !subdirectory_ok && !capture(["rev-parse", "--show-cdup"], false).1.is_empty() {
        eprintf!("You need to run this command from the toplevel of the working tree.\n");
        exit(1);
    }
    let Ok(git_dir) = std::fs::canonicalize(OsStr::from_bytes(&git_dir)) else {
        eprintf!("Unable to determine absolute path of git directory\n");
        exit(1);
    };
    // The shell passes on the new value of a variable that came from the
    // environment.
    if getenv("GIT_DIR").is_some() {
        setenv("GIT_DIR", git_dir.as_os_str().as_bytes());
    }
}

/// The arguments of a merge strategy.
struct Heads<'a> {
    bases: Vec<&'a [u8]>,
    head: &'a [u8],
    remotes: Vec<&'a [u8]>,
}

/// The first parameters up to -- are merge bases; the rest are heads.
fn parse_heads(args: &[Vec<u8>]) -> Heads<'_> {
    let mut heads = Heads { bases: Vec::new(), head: b"", remotes: Vec::new() };
    let mut sep_seen = false;
    for arg in &args[1..] {
        if arg == b"--" {
            sep_seen = true;
        } else if !sep_seen {
            heads.bases.push(arg);
        } else if heads.head.is_empty() {
            heads.head = arg;
        } else {
            heads.remotes.push(arg);
        }
    }
    heads
}

/// Ends the program if the index does not match HEAD.
fn require_clean_index() {
    if git(["diff-index", "--quiet", "--cached", "HEAD", "--"]) != 0 {
        printf!("Error: Your local changes to the following files would be overwritten by merge\n");
        let (_, names) = capture(["diff-index", "--cached", "--name-only", "HEAD", "--"], false);
        for name in names.split(|&c| c == b'\n').filter(|name| !name.is_empty()) {
            printf!("    {}\n", b(name));
        }
        exit(2);
    }
}

fn read_tree_aggressive<'a>(trees: impl IntoIterator<Item = &'a [u8]>) -> bool {
    let options = ["read-tree", "-u", "-m", "--aggressive"].map(str::as_bytes);
    git(options.into_iter().chain(trees)) == 0
}

fn merge_index() -> i32 {
    git(["merge-index", "-o", "git-merge-one-file", "-a"])
}

/// `git-merge-resolve`: resolves two trees, using enhanced multi-base read-tree.
pub fn merge_resolve(args: Vec<Vec<u8>>) -> i32 {
    setup(&args, "", "", false);
    require_clean_index();

    let Heads { bases, head, remotes } = parse_heads(&args);

    // Give up if we are given two or more remotes -- not handling octopus.
    if remotes.len() > 1 {
        return 2;
    }

    // Give up if this is a baseless merge.
    if bases.is_empty() {
        return 2;
    }

    git(["update-index", "-q", "--refresh"]);
    if !read_tree_aggressive(bases.into_iter().chain([head]).chain(remotes)) {
        return 2;
    }
    printf!("Trying simple merge.\n");
    if capture(["write-tree"], true).0 == 0 {
        return 0;
    }
    printf!("Simple merge failed, trying Automatic merge.\n");
    i32::from(merge_index() != 0)
}

/// What the user called a head.
fn pretty_name(sha1: &[u8]) -> Vec<u8> {
    let name = |sha1: &[u8]| getenv(xstrfmt!("GITHEAD_{}", b(sha1))).filter(|name| !name.is_empty());
    name(sha1).filter(|name| name != sha1).or_else(|| name(&sha1.to_ascii_uppercase())).unwrap_or_else(|| sha1.to_vec())
}

/// `git-merge-octopus`: resolves two or more trees.
pub fn merge_octopus(args: Vec<Vec<u8>>) -> i32 {
    setup(&args, "", "", false);

    let Heads { head, remotes, .. } = parse_heads(&args);

    // Reject if this is not an octopus -- resolve should be used instead.
    if remotes.len() < 2 {
        return 2;
    }

    require_clean_index();
    // MRC is the current "merge reference commit"
    // MRT is the current "merge result tree"
    let mut mrc = vec![capture([&b"rev-parse"[..], b"--verify", b"-q", head], false).1];
    let mut mrt = capture(["write-tree"], false).1;
    let mut non_ff_merge = false;
    let mut octopus_failure = false;
    for sha1 in remotes {
        if octopus_failure {
            // We allow only last one to have a hand-resolvable
            // conflicts.  Last round failed and we still had
            // a head to merge.
            printf!("Automated merge did not work.\n");
            printf!("Should not be doing an octopus.\n");
            return 2;
        }

        let pretty_name = pretty_name(sha1);
        let options = [&b"merge-base"[..], b"--all", sha1];
        let (status, common) = capture(options.into_iter().chain(mrc.iter().map(Vec::as_slice)), false);
        if status != 0 {
            eprintf!("Unable to find common commit with {}\n", b(&pretty_name));
            return 1;
        }

        if common.split(|&c| c == b'\n').any(|commit| commit == sha1) {
            printf!("Already up to date with {}\n", b(&pretty_name));
            continue;
        }

        if !non_ff_merge && mrc.len() == 1 && common == mrc[0] {
            // The first head being merged was a fast-forward.
            // Advance MRC to the head being merged, and use that
            // tree as the intermediate result of the merge.
            // We still need to count this as part of the parent set.
            printf!("Fast-forwarding to: {}\n", b(&pretty_name));
            let status = git([&b"read-tree"[..], b"-u", b"-m", head, sha1]);
            if status != 0 {
                return status;
            }
            mrc = vec![sha1.to_vec()];
            mrt = capture(["write-tree"], false).1;
            continue;
        }

        non_ff_merge = true;

        printf!("Trying simple merge with {}\n", b(&pretty_name));
        let trees = common.split(|&c| c == b'\n').chain([&mrt[..], sha1]).filter(|tree| !tree.is_empty());
        if !read_tree_aggressive(trees) {
            return 2;
        }
        let (status, mut next) = capture(["write-tree"], true);
        if status != 0 {
            printf!("Simple merge did not work, trying automatic merge.\n");
            octopus_failure = merge_index() != 0;
            next = capture(["write-tree"], true).1;
        }

        mrc.push(sha1.to_vec());
        mrt = next;
    }

    i32::from(octopus_failure)
}

const ONE_FILE_USAGE: &str = "<orig blob> <our blob> <their blob> <path> <orig mode> <our mode> <their mode>";

fn is_regular_file(path: &[u8]) -> bool {
    stat(path).is_some_and(|st| u32::from(st.st_mode) & u32::from(libc::S_IFMT) == u32::from(libc::S_IFREG))
}

/// `cat "$from" >"$to"`
fn copy_contents(from: &[u8], to: &[u8]) -> bool {
    let mut contents = Vec::new();
    if read_file(&mut contents, from) < 0 {
        error_errno!("could not read '{}'", b(from));
        return false;
    }
    let fd = open(to, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC, 0o666);
    if fd < 0 || !write_in_full(fd, &contents) || close(fd) != 0 {
        error_errno!("could not write to '{}'", b(to));
        return false;
    }
    true
}

/// `git-merge-one-file`: the per-file merge program, called with
///
///   1 - original file SHA1 (or empty)
///   2 - file in branch1 SHA1 (or empty)
///   3 - file in branch2 SHA1 (or empty)
///   4 - pathname in repository
///   5 - original file mode (or empty)
///   6 - file in branch1 mode (or empty)
///   7 - file in branch2 mode (or empty)
///
/// Handle some trivial cases.. The _really_ trivial cases have
/// been handled already by git read-tree, but that one doesn't
/// do any merges that might change the tree layout.
pub fn merge_one_file(args: Vec<Vec<u8>>) -> i32 {
    let long_usage =
        format!("usage: git merge-one-file {ONE_FILE_USAGE}\n\nBlob ids and modes should be empty for missing files.");
    setup(&args, ONE_FILE_USAGE, &long_usage, true);

    let (status, cdup) = capture(["rev-parse", "--show-toplevel"], false);
    if status != 0 || chdir(&cdup) != 0 {
        eprintf!("Cannot chdir to {}, the toplevel of the working tree\n", b(&cdup));
        return 1;
    }
    if capture(["rev-parse", "--is-inside-work-tree"], true).1 != b"true" {
        eprintf!("fatal: {} cannot be used without a working tree.\n", b(&args[0]));
        return 1;
    }

    let [_, orig, ours, theirs, path, orig_mode, our_mode, their_mode] = &args[..] else {
        printf!("usage: {} {}\n\n{}\n", "git merge-one-file", ONE_FILE_USAGE, long_usage);
        return 1;
    };
    let update_index = |args: &[&[u8]]| git([&[&b"update-index"[..]], args].concat());
    let checkout = || git([&b"checkout-index"[..], b"-u", b"-f", b"--", path]);

    match [!orig.is_empty(), !ours.is_empty(), !theirs.is_empty()] {
        // Deleted in both or deleted in one and unchanged in the other
        [true, false, false] | [true, true, false] | [true, false, true]
            if (ours.is_empty() || ours == orig) && (theirs.is_empty() || theirs == orig) =>
        {
            if (our_mode.is_empty() && orig_mode != their_mode) || (their_mode.is_empty() && orig_mode != our_mode) {
                eprintf!("ERROR: File {} deleted on one branch but had its\n", b(path));
                eprintf!("ERROR: permissions changed on the other.\n");
                return 1;
            }

            if ours.is_empty() {
                // read-tree checked that index matches HEAD already,
                // so we know we do not have this path tracked.
                // there may be an unrelated working tree file here,
                // which we should just leave unmolested.  Make sure
                // we do not have it in the index, though.
                return update_index(&[b"--remove", b"--", path]);
            }
            printf!("Removing {}\n", b(path));
            if is_regular_file(path) {
                if unlink(path) != 0 {
                    error_errno!("could not remove '{}'", b(path));
                } else {
                    // The directories go away until one is not empty.
                    let mut dir = &path[..];
                    while let Some(slash) = dir.iter().rposition(|&c| c == b'/') {
                        dir = &dir[..slash];
                        if rmdir(dir) != 0 {
                            break;
                        }
                    }
                }
            }
            update_index(&[b"--remove", b"--", path])
        }

        // Added in one.
        [false, true, false] => {
            // the other side did not add and we added so there is nothing
            // to be done, except making the path merged.
            update_index(&[b"--add", b"--cacheinfo", our_mode, ours, path])
        }
        [false, false, true] => {
            printf!("Adding {}\n", b(path));
            if is_regular_file(path) {
                eprintf!("ERROR: untracked {} is overwritten by the merge.\n", b(path));
                return 1;
            }
            if update_index(&[b"--add", b"--cacheinfo", their_mode, theirs, path]) != 0 {
                return 1;
            }
            checkout()
        }

        // Added in both, identically (check for same permissions).
        [false, true, true] if ours == theirs => {
            if our_mode != their_mode {
                eprintf!("ERROR: File {} added identically in both branches,\n", b(path));
                eprintf!("ERROR: but permissions conflict {}->{}.\n", b(our_mode), b(their_mode));
                return 1;
            }
            printf!("Adding {}\n", b(path));
            if update_index(&[b"--add", b"--cacheinfo", our_mode, ours, path]) != 0 {
                return 1;
            }
            checkout()
        }

        // Modified in both, but differently.
        [_, true, true] => {
            let is = |mode: &[u8]| our_mode == mode || their_mode == mode;
            if is(b"120000") {
                eprintf!("ERROR: {}: Not merging symbolic link changes.\n", b(path));
                return 1;
            }
            if is(b"160000") {
                eprintf!("ERROR: {}: Not merging conflicting submodule changes.\n", b(path));
                return 1;
            }

            let unpack_file = |oid: &[u8]| capture([b"unpack-file", oid], false).1;
            let src1 = unpack_file(ours);
            let src2 = unpack_file(theirs);
            let base = if orig.is_empty() {
                printf!("Added {} in both, but differently.\n", b(path));
                unpack_file(&capture(["hash-object", "/dev/null"], false).1)
            } else {
                printf!("Auto-merging {}\n", b(path));
                unpack_file(orig)
            };

            let mut failed = false;
            let mut msg = Vec::new();
            if git([&b"merge-file"[..], &src1, &base, &src2]) != 0 || orig.is_empty() {
                msg = b"content conflict".to_vec();
                failed = true;
            }

            // Create the working tree file, using "our tree" version from the
            // index, and then store the result of the merge.
            if git([&b"checkout-index"[..], b"-f", b"--stage=2", b"--", path]) != 0 || !copy_contents(&src1, path) {
                return 1;
            }
            for file in [&base, &src1, &src2] {
                unlink(file);
            }

            if our_mode != their_mode {
                if !msg.is_empty() {
                    msg.extend_from_slice(b", ");
                }
                addf!(msg, "permissions conflict: {}->{},{}", b(orig_mode), b(our_mode), b(their_mode));
                failed = true;
            }

            if failed {
                eprintf!("ERROR: {} in {}\n", b(&msg), b(path));
                return 1;
            }
            update_index(&[b"--", path])
        }

        _ => {
            eprintf!("ERROR: {}: Not handling case {} -> {} -> {}\n", b(path), b(orig), b(ours), b(theirs));
            1
        }
    }
}
