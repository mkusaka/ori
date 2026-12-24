//! Checking that objects and all that they reach are there. Ported from
//! connected.c.
//!
//! `struct check_connected_options` refers to the transport only to learn
//! whether index-pack has found the new pack self-contained; the caller hands
//! over the lock file of that pack instead.

use crate::cstdlib::StrCase;
use crate::hash::ObjectId;
use crate::odb::{ForEachObjectOptions, ODB_FOR_EACH_OBJECT_PROMISOR_ONLY};
use crate::oidtree::OidPrefix;
use crate::packfile::PackedGit;
use crate::parse::git_parse_ulong;
use crate::promisor_remote::repo_has_promisor_remote;
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::stdio::Stream;
use crate::strbuf::istarts_with;
use crate::usage::{b, errno};
use crate::wrapper::close;

/// `struct check_connected_options`. All arguments are optional.
#[derive(Default)]
pub struct CheckConnectedOptions<'a> {
    /// Avoid printing any errors to stderr.
    pub quiet: bool,
    /// --shallow-file to pass to the rev-list sub-process.
    pub shallow_file: Option<&'a [u8]>,
    /// The only entry of `transport->pack_lockfiles`, if there is exactly one
    /// and `transport->smart_options->self_contained_and_connected` is set.
    pub self_contained_pack_lockfile: Option<&'a [u8]>,
    /// If not zero, send error messages to this descriptor rather than stderr.
    /// The descriptor is closed before [`check_connected`] returns.
    pub err_fd: i32,
    /// Show progress as we traverse the objects.
    pub progress: bool,
    /// Insert these variables into the environment of the child process.
    pub env: &'a [Vec<u8>],
    /// Check the ancestry chain completely, not stopping at any existing ref.
    /// This is necessary when deepening existing refs during a fetch.
    pub is_deepening_fetch: bool,
    /// Use `--exclude-hidden=$section` to exclude all refs hidden via the
    /// `$section.hideRefs` config from the set of already-reachable refs.
    pub exclude_hidden_refs_section: Option<&'a str>,
}

/// For partial clones, we don't want to have to do a regular connectivity check
/// because we have to enumerate and exclude all promisor objects (slow), and
/// then the connectivity check itself becomes a no-op because in a partial
/// clone every object is a promisor object. Instead, just make sure we
/// received, in a promisor packfile, the objects pointed to by each wanted ref.
///
/// Returns 1 when all object IDs have been found in promisor packs, 0 when some
/// object is not in one, in which case `oid` is the first of those that remain
/// to be checked, and a negative error code on error.
fn check_connected_promisor(
    repo: &'static Repository,
    next: &mut dyn FnMut() -> Option<ObjectId>,
    oid: &mut ObjectId,
) -> i32 {
    // Be sure we have the latest pack-files loaded into memory.
    repo.objects().reprepare();
    loop {
        let mut found = false;
        let opts = ForEachObjectOptions {
            flags: ODB_FOR_EACH_OBJECT_PROMISOR_ONLY,
            prefix: Some(OidPrefix::new(oid, repo.hash_algo().hexsz())),
            ..Default::default()
        };
        let err = repo.objects().for_each_object(None, &opts, &mut |_, _| {
            found = true;
            1
        });
        if err < 0 {
            return err;
        }
        // We have found an object that is not part of a promisor pack,
        // and thus we cannot skip the full connectivity check.
        if !found {
            return 0;
        }
        match next() {
            Some(o) => *oid = o,
            None => return 1,
        }
    }
}

/// The --connectivity-check mode to pass to rev-list.
fn connectivity_check_mode(repo: &'static Repository, opt: &CheckConnectedOptions<'_>) -> String {
    // Deepening fetches do not have the usual boundary of existing
    // references, so use the full check for them.
    if opt.is_deepening_fetch {
        return "full".into();
    }
    let algorithm = repo.config_get_string_tmp("transfer.connectivitycheck").unwrap_or_else(|| b"full".to_vec());
    for mode in ["full", "incremental", "auto"] {
        if algorithm.strcaseeq(mode.as_bytes()) {
            return mode.into();
        }
    }
    if istarts_with(&algorithm, b"auto=")
        && let Some(max_commits) = git_parse_ulong(&algorithm[5..])
    {
        return format!("auto={max_commits}");
    }
    warning!("unknown transfer.connectivityCheck algorithm '{}', using 'full'", b(&algorithm));
    "full".into()
}

/// Makes sure that all given objects and all objects reachable from them either
/// exist in our object store or (if the repository is a partial clone) are
/// promised to be available. Returns 0 if so.
///
/// If we feed all the commits we want to verify to this command
///
///  $ git rev-list --objects --stdin --not --all
///
/// and if it does not error out, that means everything reachable from these
/// commits locally exists and is connected to our existing refs. Note that this
/// does _not_ validate the individual objects.
pub fn check_connected(
    repo: &'static Repository,
    next: &mut dyn FnMut() -> Option<ObjectId>,
    opt: &CheckConnectedOptions<'_>,
) -> i32 {
    let close_err_fd = || {
        if opt.err_fd != 0 {
            close(opt.err_fd);
        }
    };
    let Some(mut oid) = next() else {
        close_err_fd();
        return 0;
    };
    if repo_has_promisor_remote(repo) {
        let err = check_connected_promisor(repo, next, &mut oid);
        if err != 0 {
            close_err_fd();
            return err.min(0);
        }
    }

    let mut rev_list = ChildProcess::new();
    if let Some(shallow_file) = opt.shallow_file {
        rev_list.arg("--shallow-file").arg(shallow_file);
    }
    rev_list.args(["rev-list", "--objects", "--stdin"]);
    if repo_has_promisor_remote(repo) {
        rev_list.arg("--exclude-promisor-objects");
    }
    // define where the traversal should stop
    rev_list.arg("--not");
    if !opt.is_deepening_fetch {
        if let Some(section) = opt.exclude_hidden_refs_section {
            rev_list.arg(format!("--exclude-hidden={section}"));
        }
        rev_list.arg("--all");
    }
    rev_list.args(["--alternate-refs", "--quiet"]);
    if opt.progress {
        rev_list.arg("--progress=Checking connectivity");
    }
    rev_list.arg(format!("--connectivity-check={}", connectivity_check_mode(repo, opt)));
    rev_list.git_cmd = true;
    rev_list.env.extend_from_slice(opt.env);
    rev_list.in_ = -1;
    rev_list.no_stdout = true;
    if opt.err_fd != 0 {
        rev_list.err = opt.err_fd;
    } else {
        rev_list.no_stderr = opt.quiet;
    }
    if start_command(&mut rev_list) != 0 {
        error!("Could not run 'git rev-list'");
        return -1;
    }

    crate::sigchain::push_ignore(libc::SIGPIPE);
    let mut rev_list_in = Stream::from_fd(rev_list.in_);
    let new_pack = opt
        .self_contained_pack_lockfile
        .and_then(|lock| lock.strip_suffix(b".keep"))
        .and_then(|base| PackedGit::add(repo, &[base, b".idx"].concat(), true));
    loop {
        // If index-pack already checked that:
        // - there are no dangling pointers in the new pack
        // - the pack is self contained
        // Then if the updated ref is in the new pack, then we
        // are sure the ref is good and not sending it to
        // rev-list for verification.
        if !new_pack.is_some_and(|p| p.find_pack_entry_one(&oid).is_some()) {
            rev_list_in.printf(format_args!("{oid}\n"));
            if rev_list_in.error() {
                break;
            }
        }
        match next() {
            Some(o) => oid = o,
            None => break,
        }
    }

    let mut err = 0;
    if rev_list_in.error() || !rev_list_in.flush() {
        if errno() != libc::EPIPE && errno() != libc::EINVAL {
            error_errno!("failed write to rev-list");
        }
        err = -1;
    }
    if !rev_list_in.close() {
        error_errno!("failed to close rev-list's stdin");
        err = -1;
    }
    crate::sigchain::pop(libc::SIGPIPE);
    if let Some(p) = new_pack {
        p.close();
    }
    i32::from(finish_command(&mut rev_list) != 0 || err != 0)
}
