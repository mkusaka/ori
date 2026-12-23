//! `git commit-graph`. Ported from builtin/commit-graph.c.

use crate::commit::SAVE_COMMIT_BUFFER;
use crate::commit_graph::*;
use crate::config::{git_config_bool, git_config_int, repo_config};
use crate::cstdlib::strtol;
use crate::date::parse_expiry_date;
use crate::environment::git_default_config;
use crate::hex::parse_oid_hex;
use crate::object::ObjectType;
use crate::odb::source_files::OdbFilesDir;
use crate::oidset::OidSet;
use crate::pager::isatty;
use crate::parse::git_env_bool;
use crate::parse_options::*;
use crate::parse_options_cb::opt_expiry_date;
use crate::progress::{Progress, start_delayed_progress};
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::stdio::stdin;
use crate::strbuf;
use crate::string_list::StringList;
use crate::tag::deref_tag;
use crate::trace2;
use crate::usage::{b, errno};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;

const VERIFY_USAGE: &str = "git commit-graph verify [--object-dir <dir>] [--shallow] [--[no-]progress]";
const WRITE_USAGE: &str = "git commit-graph write [--object-dir <dir>] [--append]\n                       \
     [--split[=<strategy>]] [--reachable | --stdin-packs | --stdin-commits]\n                       \
     [--changed-paths] [--[no-]max-new-filters <n>] [--[no-]progress]\n                       \
     <split-options>";

type SubcommandFn = fn(Vec<Vec<u8>>, Option<&'static [u8]>, &'static Repository) -> i32;

fn opt_object_dir(obj_dir: &RefCell<OptString>) -> Opt<'_> {
    opt_string(0, "object-dir", obj_dir, "dir", "the object directory to store the graph")
}

fn find_object_dir(repo: &'static Repository, obj_dir: Option<&[u8]>) -> &'static OdbFilesDir {
    let obj_dir = obj_dir.unwrap_or(repo.objects().source_path());
    let dir = repo.objects().source().files().find_dir(obj_dir);
    dir.unwrap_or_else(|| die!("could not find object directory matching {}", b(obj_dir)))
}

fn cmd_commit_graph_verify(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let obj_dir: RefCell<OptString> = RefCell::default();
    let flags = Cell::new(if isatty(2) { COMMIT_GRAPH_VERIFY_PROGRESS } else { 0 });
    let options = [
        opt_bit(
            0,
            "shallow",
            &flags,
            "if the commit-graph is split, only verify the tip file",
            COMMIT_GRAPH_VERIFY_SHALLOW,
        ),
        opt_bit(0, "progress", &flags, "force progress reporting", COMMIT_GRAPH_VERIFY_PROGRESS),
        opt_object_dir(&obj_dir),
    ];

    trace2::cmd_mode("verify");

    if parse_options(&mut args, prefix, &options, &[VERIFY_USAGE], 0) > 0 {
        usage_with_options(&[VERIFY_USAGE], &options);
    }

    let dir = find_object_dir(repo, obj_dir.borrow().as_deref());
    let graph_name = get_commit_graph_filename(dir.abspath());
    let chain_name = get_commit_graph_chain_filename(dir.abspath());
    let (graph, incomplete_chain) = if let Some((fd, st)) = open_commit_graph(&graph_name) {
        (load_commit_graph_one_fd_st(repo, dir.abspath(), fd, &st).map(Rc::new), false)
    } else if errno() != libc::ENOENT {
        die_errno!("Could not open commit-graph '{}'", b(&graph_name));
    } else if let Some((fd, st)) = open_commit_graph_chain(&chain_name, repo.hash_algo()) {
        load_commit_graph_chain_fd_st(repo.objects(), fd, &st)
    } else if errno() != libc::ENOENT {
        die_errno!("could not open commit-graph chain '{}'", b(&chain_name));
    } else {
        return 0;
    };
    if graph.is_none() {
        return 1;
    }

    let ret = commit_graph_verify(graph.as_ref(), flags.get());
    if incomplete_chain {
        error!("one or more commit-graph chain files could not be loaded");
        return ret | 1;
    }
    ret
}

/// Returns false after reporting an error.
fn read_one_commit(
    repo: &'static Repository,
    commits: &mut OidSet,
    progress: &mut Option<Progress>,
    hash: &[u8],
) -> bool {
    let Some((oid, _)) = parse_oid_hex(hash, repo.hash_algo()) else {
        error!("unexpected non-hex object ID: {}", b(hash));
        return false;
    };
    let Some(result) = deref_tag(repo, repo.parse_object(&oid), None) else {
        error!("invalid object: {}", b(hash));
        return false;
    };
    if result.as_type(ObjectType::Commit, true).is_some() {
        commits.insert(result.oid);
    }
    if let Some(progress) = progress {
        progress.display(commits.len() as u64);
    }
    true
}

fn cmd_commit_graph_write(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let mut write_opts = CommitGraphWriteOptions::default();
    let obj_dir: RefCell<OptString> = RefCell::default();
    let [stdin_packs, stdin_commits] = [const { Cell::new(false) }; 2];
    let enable_changed_paths = Cell::new(-1);
    let flags = Cell::new(if isatty(2) { COMMIT_GRAPH_WRITE_PROGRESS } else { 0 });
    let split_flags = Cell::new(write_opts.split_flags);
    let max_commits = Cell::new(write_opts.max_commits);
    let size_multiple = Cell::new(write_opts.size_multiple);
    let max_new_filters = Cell::new(write_opts.max_new_filters);
    let expire_time = Cell::new(write_opts.expire_time as u64);
    let options = [
        opt_bit(0, "reachable", &flags, "start walk at all refs", COMMIT_GRAPH_WRITE_REACHABLE),
        opt_bool(0, "stdin-packs", &stdin_packs, "scan pack-indexes listed by stdin for commits"),
        opt_bool(0, "stdin-commits", &stdin_commits, "start walk at commits listed by stdin"),
        opt_bit(0, "append", &flags, "include all commits already in the commit-graph file", COMMIT_GRAPH_WRITE_APPEND),
        opt_bool(0, "changed-paths", &enable_changed_paths, "enable computation for changed paths"),
        opt_callback(0, "split", "", "allow writing an incremental commit-graph file", |_, arg, unset| {
            bug_on_opt_neg(unset);
            flags.set(flags.get() | COMMIT_GRAPH_WRITE_SPLIT);
            match arg {
                None => {}
                Some(b"no-merge") => split_flags.set(CommitGraphSplit::MergeProhibited),
                Some(b"replace") => split_flags.set(CommitGraphSplit::Replace),
                Some(arg) => die!("unrecognized --split argument, {}", b(arg)),
            }
            0
        })
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_NONEG),
        opt_integer(0, "max-commits", &max_commits, "maximum number of commits in a non-base split commit-graph"),
        opt_integer(0, "size-multiple", &size_multiple, "maximum ratio between two levels of a split commit-graph"),
        opt_expiry_date(
            0,
            "expire-time",
            &expire_time,
            "only expire files older than a given date-time",
            parse_expiry_date,
        ),
        opt_callback(
            0,
            "max-new-filters",
            "",
            "maximum number of changed-path Bloom filters to compute",
            |_, arg, unset| {
                let arg = if unset { b"-1" } else { arg.unwrap_or_default() };
                let (value, used) = strtol(arg);
                max_new_filters.set(value as i32);
                if used != arg.len() {
                    return error!("option `{}' expects a numerical value", "max-new-filters");
                }
                0
            },
        ),
        opt_bit(0, "progress", &flags, "force progress reporting", COMMIT_GRAPH_WRITE_PROGRESS),
        opt_object_dir(&obj_dir),
    ];

    trace2::cmd_mode("write");

    repo_config(Some(repo), &mut |var, value, kvi| {
        match var {
            b"commitgraph.maxnewfilters" => max_new_filters.set(git_config_int(var, value, kvi)),
            b"commitgraph.changedpaths" => enable_changed_paths.set(if git_config_bool(var, value) { 1 } else { -1 }),
            // No need to fall-back to 'git_default_config', since this was already
            // called in 'cmd_commit_graph()'.
            _ => {}
        }
        0
    });

    if parse_options(&mut args, prefix, &options, &[WRITE_USAGE], 0) > 0 {
        usage_with_options(&[WRITE_USAGE], &options);
    }
    drop(options);

    let reachable = flags.get() & COMMIT_GRAPH_WRITE_REACHABLE != 0;
    let (stdin_packs, stdin_commits) = (stdin_packs.get(), stdin_commits.get());
    if u32::from(reachable) + u32::from(stdin_packs) + u32::from(stdin_commits) > 1 {
        die!("use at most one of --reachable, --stdin-commits, or --stdin-packs");
    }
    write_opts.flags = flags.get();
    write_opts.split_flags = split_flags.get();
    write_opts.max_commits = max_commits.get();
    write_opts.size_multiple = size_multiple.get();
    write_opts.max_new_filters = max_new_filters.get();
    write_opts.expire_time = expire_time.get() as i64;
    if enable_changed_paths.get() == 0 {
        write_opts.flags |= COMMIT_GRAPH_NO_WRITE_BLOOM_FILTERS;
    }
    if enable_changed_paths.get() == 1 || git_env_bool(GIT_TEST_COMMIT_GRAPH_CHANGED_PATHS, false) {
        write_opts.flags |= COMMIT_GRAPH_WRITE_BLOOM_FILTERS;
    }

    let dir = find_object_dir(repo, obj_dir.borrow().as_deref());
    let mut pack_indexes = StringList::new();
    let mut commits = OidSet::default();
    let mut buf = Vec::new();
    if stdin_packs {
        while strbuf::getline(&mut buf, &mut stdin()) {
            pack_indexes.append([dir.abspath(), b"/pack/", strbuf::until_nul(&buf)].concat());
        }
        write_opts.pack_indexes = Some(&pack_indexes);
    } else if stdin_commits {
        let mut progress = (write_opts.flags & COMMIT_GRAPH_WRITE_PROGRESS != 0)
            .then(|| start_delayed_progress(repo, tr!("Collecting commits from input"), 0));
        let mut ok = true;
        while ok && strbuf::getline(&mut buf, &mut stdin()) {
            ok = read_one_commit(repo, &mut commits, &mut progress, strbuf::until_nul(&buf));
        }
        if let Some(progress) = progress {
            progress.stop();
        }
        if !ok {
            return 1;
        }
        write_opts.commits = Some(&commits);
    }

    i32::from(commit_graph_write(repo, dir.abspath(), &write_opts) != 0)
}

pub fn cmd_commit_graph(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let repo = the_repository();
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let options = [
        opt_subcommand("verify", &func, cmd_commit_graph_verify as SubcommandFn),
        opt_subcommand("write", &func, cmd_commit_graph_write),
    ];

    repo_config(Some(repo), &mut git_default_config);
    disable_replace_refs();
    SAVE_COMMIT_BUFFER.store(false, Relaxed);

    parse_options(&mut args, prefix, &options, &[VERIFY_USAGE, WRITE_USAGE], 0);
    let Some(func) = func.get() else { BUG!("no subcommand was selected") };
    func(args, prefix, repo)
}
