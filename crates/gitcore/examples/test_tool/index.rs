//! Port of the helpers for the index: t/helper/test-read-cache.c,
//! test-write-cache.c, test-dump-cache-tree.c, test-dump-split-index.c,
//! test-dump-fsmonitor.c, test-fsmonitor-client.c, test-scrap-cache-tree.c, test-cache-tree.c and
//! test-lazy-init-name-hash.c.

use gitcore::cache_tree::{CacheTree, WRITE_TREE_DRY_RUN, WRITE_TREE_REPAIR, WRITE_TREE_SILENT};
use gitcore::environment::git_default_config;
use gitcore::fsmonitor_ipc;
use gitcore::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use gitcore::parse::strtoimax;
use gitcore::parse_options::*;
use gitcore::pathspec::{PATHSPEC_PREFER_CWD, ce_path_match, parse_pathspec};
use gitcore::read_cache::{CE_FSMONITOR_VALID, CE_UPDATE, COMMIT_LOCK, REFRESH_QUIET};
use gitcore::repository::the_repository;
use gitcore::setup::setup_git_directory;
use gitcore::trace::getnanotime;
use gitcore::tree::parse_tree_indirect;
use gitcore::usage::b;
use gitcore::wrapper::{write_file_buf, write_in_full};
use gitcore::{die, printf, xstrfmt};
use std::cell::{Cell, RefCell};

fn count(args: &[Vec<u8>]) -> i64 {
    if args.len() == 2 { strtoimax(&args[1], 0).0 } else { 1 }
}

pub fn cmd_read_cache(args: &mut Vec<Vec<u8>>) -> i32 {
    let name = args.get(1).and_then(|a| a.strip_prefix(b"--print-and-refresh=")).map(<[u8]>::to_vec);
    if name.is_some() {
        args.remove(0);
    }
    let cnt = count(args);
    let r = the_repository();
    setup_git_directory(r);
    r.config().iterate(&mut git_default_config);
    for i in 0..cnt {
        r.read_index();
        let index = r.index();
        if let Some(name) = &name {
            index.refresh(REFRESH_QUIET, None, None, None);
            let Ok(pos) = index.name_pos(name) else { die!("{} not in index", b(name)) };
            printf!("{} is{} up to date\n", b(name), if index.ce(pos).uptodate() { "" } else { " not" });
            write_file_buf(name, &xstrfmt!("{i}\n"));
        }
        index.discard();
    }
    0
}

pub fn cmd_write_cache(args: &mut Vec<Vec<u8>>) -> i32 {
    let cnt = count(args);
    let r = the_repository();
    setup_git_directory(r);
    r.read_index();
    for _ in 0..cnt {
        let mut lock = LockFile::new();
        r.hold_locked_index(&mut lock, LOCK_DIE_ON_ERROR);
        if !r.index().write_locked(&mut lock, COMMIT_LOCK) {
            die!("unable to write index file");
        }
    }
    0
}

fn dump_one(it: &CacheTree, pfx: &[u8], x: &str) {
    if it.entry_count < 0 {
        printf!("{:<40} {}{} ({} subtrees)\n", "invalid", x, b(pfx), it.down.len());
    } else {
        printf!("{} {}{} ({} entries, {} subtrees)\n", it.oid, x, b(pfx), it.entry_count, it.down.len());
    }
}

fn dump_cache_tree(it: &CacheTree, reference: &mut CacheTree, pfx: &[u8]) -> bool {
    let mut errs = false;
    dump_one(it, pfx, "");
    if it.entry_count < 0 {
        // invalid
        dump_one(reference, pfx, "#(ref) ");
    } else if it.oid != reference.oid
        || reference.entry_count != it.entry_count
        || reference.down.len() != it.down.len()
    {
        // claims to be valid but is lying
        dump_one(reference, pfx, "#(ref) ");
        errs = true;
    }
    for down in &it.down {
        // Upstream stops at subtrees that the reference does not have.
        if reference.subtree_pos(&down.name).is_err() {
            reference.sub(&down.name);
            continue;
        }
        let path = xstrfmt!("{}{}/", b(pfx), b(&down.name));
        errs |= dump_cache_tree(&down.cache_tree, &mut reference.sub(&down.name).cache_tree, &path);
    }
    errs
}

pub fn cmd_dump_cache_tree(_args: &mut Vec<Vec<u8>>) -> i32 {
    let r = the_repository();
    setup_git_directory(r);
    r.read_index();
    let index = r.index();
    let own = index.cache_tree.replace(Some(Box::new(CacheTree::new(r.hash_algo()))));
    index.cache_tree_update(WRITE_TREE_DRY_RUN);
    match (own, index.cache_tree.take()) {
        (Some(own), Some(mut another)) => i32::from(dump_cache_tree(&own, &mut another, b"")),
        _ => 0,
    }
}

pub fn cmd_dump_split_index(args: &mut Vec<Vec<u8>>) -> i32 {
    let r = the_repository();
    setup_git_directory(r);
    let index = r.index();
    index.read_file(&args[1], true);
    printf!("own {}\n", index.oid.get());
    let si = index.split_index.borrow().clone();
    let Some(si) = si else {
        printf!("not a split index\n");
        return 0;
    };
    printf!("base {}\n", si.base_oid.get());
    for ce in index.entries().iter() {
        printf!("{:06o} {} {}\t{}\n", ce.mode(), ce.oid(), ce.stage(), b(ce.name()));
    }
    for (title, bitmap) in [("replacements:", &si.replace_bitmap), ("\ndeletions:", &si.delete_bitmap)] {
        printf!("{}", title);
        if let Some(bitmap) = &*bitmap.borrow() {
            bitmap.each_bit(|pos| printf!(" {}", pos));
        }
    }
    printf!("\n");
    0
}

pub fn cmd_dump_fsmonitor(_args: &mut Vec<Vec<u8>>) -> i32 {
    let r = the_repository();
    setup_git_directory(r);
    let index = r.index();
    index.read_file(r.index_file(), false);
    let Some(last_update) = index.fsmonitor_last_update.borrow().clone() else {
        printf!("no fsmonitor\n");
        return 0;
    };
    printf!("fsmonitor last update {}\n", b(&last_update));
    for ce in index.entries().iter() {
        printf!("{}", if ce.has(CE_FSMONITOR_VALID) { "+" } else { "-" });
    }
    0
}

pub fn cmd_scrap_cache_tree(_args: &mut Vec<Vec<u8>>) -> i32 {
    let r = the_repository();
    setup_git_directory(r);
    let mut lock = LockFile::new();
    r.hold_locked_index(&mut lock, LOCK_DIE_ON_ERROR);
    r.read_index();
    *r.index().cache_tree.borrow_mut() = None;
    if !r.index().write_locked(&mut lock, COMMIT_LOCK) {
        die!("unable to write index file");
    }
    0
}

pub fn cmd_cache_tree(args: &mut Vec<Vec<u8>>) -> i32 {
    let usage = ["test-tool cache-tree <options> (control|prime|update)"];
    let empty = Cell::new(false);
    let invalidate_qty = Cell::new(0i32);
    let options = [
        opt_bool(0, "empty", &empty, "clear the cache tree before each iteration"),
        opt_integer(0, "invalidate", &invalidate_qty, "number of entries in the cache tree to invalidate (default 0)")
            .flags(PARSE_OPT_NONEG),
    ];
    let r = the_repository();
    setup_git_directory(r);
    parse_options(args, None, &options, &usage, 0);
    r.read_index();
    let index = r.index();
    let Some(oid) = index.cache_tree.borrow().as_ref().map(|it| it.oid) else { die!("no cache tree") };
    let Some(tree) = parse_tree_indirect(r, &oid) else { die!("not a tree object: {}", oid) };

    let qty = invalidate_qty.get();
    if empty.get() {
        // clear the cache tree & allocate a new one
        *index.cache_tree.borrow_mut() = Some(Box::new(CacheTree::new(r.hash_algo())));
    } else if qty != 0 {
        // invalidate the specified number of unique paths
        let interval = (index.nr() as f32 / qty as f32).max(1.0) as usize;
        let entries = index.entries().to_vec();
        for ce in entries.iter().step_by(interval).take(qty.max(0) as usize) {
            index.cache_tree_invalidate_path(ce.name());
        }
    }
    match args.as_slice() {
        [cmd] if cmd == b"prime" => index.prime_cache_tree(r, tree),
        [cmd] if cmd == b"update" => _ = index.cache_tree_update(WRITE_TREE_SILENT | WRITE_TREE_REPAIR),
        // use "control" subcommand to specify no-op
        [cmd] if cmd == b"control" => {}
        [cmd] => die!("Unhandled subcommand '{}'", b(cmd)),
        _ => usage_with_options(&usage, &options),
    }
    0
}

/// Dump the contents of the "dir" and "name" hash tables to stdout. If you sort
/// the result, you can compare it with the other type mode and verify that both
/// single and multi produce the same set.
fn dump_run(multi: bool) {
    let r = the_repository();
    r.read_index();
    if r.index().test_lazy_init_name_hash(multi) == 0 && multi {
        die!("non-threaded code path used");
    }
    r.index().dump_name_hash(
        |hash, nr, name| printf!("dir {:08x} {:7} {}\n", hash, nr, b(name)),
        |hash, ce| printf!("name {:08x} {}\n", hash, b(ce.name())),
    );
}

/// Run the single or multi threaded version "count" times and report on the time
/// taken.
fn time_runs(try_threaded: bool, count: i32) -> u64 {
    let seconds = |t: u64| t as f64 / 1e9;
    let r = the_repository();
    let mut sum = 0;
    for _ in 0..count {
        let t0 = getnanotime();
        r.read_index();
        let t1 = getnanotime();
        let nr_threads_used = r.index().test_lazy_init_name_hash(try_threaded);
        let t2 = getnanotime();
        sum += t2 - t1;
        if try_threaded && nr_threads_used == 0 {
            die!("non-threaded code path used");
        }
        let nr = r.index().nr();
        printf!("{:.6} {:.6} {} ", seconds(t1 - t0), seconds(t2 - t1), nr);
        match nr_threads_used {
            0 => printf!("single\n"),
            n => printf!("multi {}\n", n),
        }
        r.index().discard();
    }
    let avg = sum / count.max(1) as u64;
    if count > 1 {
        printf!("avg {:.6} {}\n", seconds(avg), if try_threaded { "multi" } else { "single" });
    }
    avg
}

/// Without `--analyze`.
pub fn cmd_lazy_init_name_hash(args: &mut Vec<Vec<u8>>) -> i32 {
    let usage = [
        "test-tool lazy-init-name-hash -d (-s | -m)",
        "test-tool lazy-init-name-hash -p [-c c]",
        "test-tool lazy-init-name-hash (-s | -m) [-c c]",
        "test-tool lazy-init-name-hash -s -m [-c c]",
    ];
    let (single, multi) = (Cell::new(false), Cell::new(false));
    let count = Cell::new(1i32);
    let (dump, perf) = (Cell::new(false), Cell::new(false));
    let options = [
        opt_bool(b's', "single", &single, "run single-threaded code"),
        opt_bool(b'm', "multi", &multi, "run multi-threaded code"),
        opt_integer(b'c', "count", &count, "number of passes"),
        opt_bool(b'd', "dump", &dump, "dump hash tables"),
        opt_bool(b'p', "perf", &perf, "compare single vs multi"),
    ];
    let prefix = setup_git_directory(the_repository());
    parse_options(args, prefix, &options, &usage, 0);
    let (single, multi, count) = (single.get(), multi.get(), count.get());

    // istate->dir_hash is only created when ignore_case is set.
    the_repository().cfg().ignore_case.set(true);

    if dump.get() {
        if perf.get() {
            die!("cannot combine dump, perf, or analyze");
        }
        if count > 1 {
            die!("count not valid with dump");
        }
        if single && multi {
            die!("cannot use both single and multi with dump");
        }
        if !single && !multi {
            die!("dump requires either single or multi");
        }
        dump_run(multi);
        return 0;
    }
    if perf.get() {
        if single || multi {
            die!("cannot use single or multi with perf");
        }
        if time_runs(true, count) > time_runs(false, count) {
            die!("multi is slower");
        }
        return 0;
    }
    if !single && !multi {
        die!("require either -s or -m or both");
    }
    if single {
        time_runs(false, count);
    }
    if multi {
        time_runs(true, count);
    }
    0
}

/// Reads the `.git/index` to get the last token written to the FSMonitor Index
/// Extension.
fn token_from_index() -> Vec<u8> {
    let r = the_repository();
    r.index().read_file(r.index_file(), false);
    let last_update = r.index().fsmonitor_last_update.borrow().clone();
    last_update.unwrap_or_else(|| die!("index file does not have fsmonitor extension"))
}

pub fn cmd_fsmonitor_client(args: &mut Vec<Vec<u8>>) -> i32 {
    const USAGE: &[&str] = &["test-tool fsmonitor-client query [<token>]", "test-tool fsmonitor-client flush"];
    let token: RefCell<OptString> = RefCell::default();
    let options = [opt_string(0, "token", &token, "token", "command token to send to the server")];
    parse_options(args, None, &options, USAGE, 0);
    let [subcmd] = &args[..] else { usage_with_options(USAGE, &options) };
    drop(options);
    setup_git_directory(the_repository());
    let answer = match &subcmd[..] {
        b"query" => {
            let token = token.borrow().clone().filter(|token| !token.is_empty()).unwrap_or_else(token_from_index);
            fsmonitor_ipc::send_query(&token).unwrap_or_else(|| die!("could not query fsmonitor--daemon"))
        }
        b"flush" => fsmonitor_ipc::send_command(b"flush"),
        _ => die!("Unhandled subcommand: '{}'", b(subcmd)),
    };
    let _ = write_in_full(1, &answer);
    0
}

/// The names that `ls-files --with-tree=<tree>` shows.
pub fn cmd_overlay_tree(args: &mut Vec<Vec<u8>>) -> i32 {
    let r = the_repository();
    let prefix = setup_git_directory(r);
    r.read_index();
    let index = r.index();
    index.overlay_tree(&args[1], prefix);
    let pathspec = parse_pathspec::<&[u8]>(0, PATHSPEC_PREFER_CWD, prefix, &[]);
    for ce in index.entries().iter() {
        if !ce.has(CE_UPDATE) && ce_path_match(&index, ce, &pathspec, None) != 0 {
            printf!("{}\n", b(ce.name()));
        }
    }
    0
}
