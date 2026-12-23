//! Commands that show what the ported parts of attr.c, convert.c, dir.c,
//! pathspec.c and merge-ll.c do. Each one mirrors a git command, which is named
//! below; NUL terminates all records.

use gitcore::attr::{
    AttrCheck, AttrValue, GitAttrDirection, git_all_attrs, git_attr, git_attr_set_direction, git_check_attr,
};
use gitcore::config::repo_config;
use gitcore::convert::{
    CONV_WRITE_OBJECT, CeDelayState, CheckoutMetadata, ConvAttrs, DelayedCheckout, async_convert_to_working_tree_ca,
    async_query_available_blobs, convert_to_git, convert_to_git_filter_fd, convert_to_working_tree_ca,
    get_stream_filter_ca, would_convert_to_git_filter_fd,
};
use gitcore::dir::*;
use gitcore::environment::GLOBAL_CONV_FLAGS_EOL;
use gitcore::hash::ObjectId;
use gitcore::hex::parse_oid_hex;
use gitcore::merge_ll::{LlMergeFile, LlMergeOptions, ll_merge};
use gitcore::object::ObjectType;
use gitcore::pathspec::{
    PATHSPEC_ALL_MAGIC, PATHSPEC_FROMTOP, PATHSPEC_KEEP_ORDER, PATHSPEC_PREFER_CWD, PATHSPEC_SYMLINK_LEADING_PATH,
    PsSkipWorktreeAction, find_pathspecs_matching_against_index, parse_pathspec,
};
use gitcore::read_cache::IndexState;
use gitcore::repository::{Repository, the_repository};
use gitcore::rerere::*;
use gitcore::setup::{have_repository, prefix_path, setup_git_directory, setup_work_tree};
use gitcore::string_list::StringList;
use gitcore::usage::b;
use gitcore::xdiff::XDF_HISTOGRAM_DIFF;
use gitcore::xdiff_interface::git_xmerge_config;
use gitcore::{die, die_errno, error, printf, stdio, strbuf, wrapper};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

type Prefix = Option<&'static [u8]>;

/// Calls `f` for each record of stdin.
fn records(mut f: impl FnMut(&[u8])) {
    let mut line = Vec::new();
    while strbuf::getdelim(&mut line, &mut stdio::stdin(), 0) {
        f(&line);
        stdio::flush_stdout();
    }
}

/// git check-attr [--cached] --stdin -z (-a | <attr>...)
fn check_attr(istate: &IndexState, prefix: Prefix, mut args: &[Vec<u8>]) {
    if let Some((_, rest)) = args.split_first().filter(|(arg, _)| *arg == b"--cached") {
        git_attr_set_direction(GitAttrDirection::Index);
        args = rest;
    }
    let mut check = AttrCheck::new();
    let all = args == [b"-a"];
    if !all {
        for name in args {
            let Some(attr) = git_attr(name) else { die!("{}: not a valid attribute name", b(name)) };
            check.append(attr);
        }
    }
    records(|file| {
        let path = prefix_path(istate.repo, prefix, file);
        if all {
            git_all_attrs(Some(istate), &path, &mut check);
        } else {
            git_check_attr(Some(istate), &path, &mut check);
        }
        for item in &check.items {
            let value: &[u8] = match &item.value {
                AttrValue::True => b"set",
                AttrValue::False => b"unset",
                AttrValue::Unset => b"unspecified",
                AttrValue::Value(value) => value,
            };
            printf!("{}\0{}\0{}\0", b(file), b(item.attr.name()), b(value));
        }
    });
}

/// git check-ignore [--no-index] -v -n -z --stdin
fn check_ignore(istate: &IndexState, prefix: Prefix, args: &[Vec<u8>]) -> i32 {
    let no_index = IndexState::new(istate.repo);
    let istate = if args.is_empty() { istate } else { &no_index };
    let mut num_ignored = 0;
    let mut dir = DirStruct::new(0);
    dir.setup_standard_excludes();
    records(|path| {
        let flags = PATHSPEC_SYMLINK_LEADING_PATH | PATHSPEC_KEEP_ORDER;
        let pathspec = parse_pathspec(PATHSPEC_ALL_MAGIC & !PATHSPEC_FROMTOP, flags, prefix, &[path]);
        gitcore::submodule::die_path_inside_submodule(istate, &pathspec);
        let seen = find_pathspecs_matching_against_index(&pathspec, istate, PsSkipWorktreeAction::Heed);
        for (item, &seen) in pathspec.items.iter().zip(&seen) {
            let mut pattern = || dir.last_matching_pattern(istate, &item.match_, &mut libc::DT_UNKNOWN.clone());
            match if seen == 0 { pattern() } else { None } {
                Some(p) => {
                    num_ignored += 1;
                    printf!(
                        "{}\0{}\0{}{}{}\0",
                        b(p.src.as_deref().unwrap_or_default()),
                        p.srcpos,
                        if p.flags & PATTERN_FLAG_NEGATIVE != 0 { "!" } else { "" },
                        b(&p.pattern),
                        if p.flags & PATTERN_FLAG_MUSTBEDIR != 0 { "/" } else { "" }
                    );
                }
                None => printf!("\0\0\0"),
            }
            printf!("{}\0", b(&item.original));
        }
    });
    i32::from(num_ignored == 0)
}

/// git ls-files --others -z
fn others(istate: &IndexState, prefix: Prefix, args: &[Vec<u8>]) {
    let mut dir = DirStruct::new(0);
    let mut excluded: Vec<&[u8]> = Vec::new();
    let mut rest = args;
    while let Some((arg, tail)) = rest.split_first() {
        rest = tail;
        if let Some(pattern) = arg.strip_prefix(b"--exclude=") {
            excluded.push(pattern);
        } else if let Some(file) = arg.strip_prefix(b"--exclude-from=") {
            dir.add_patterns_from_file(file);
        } else if let Some(name) = arg.strip_prefix(b"--exclude-per-directory=") {
            dir.exclude_per_dir = Some(name.to_vec());
        } else {
            match arg.as_slice() {
                b"--exclude-standard" => dir.setup_standard_excludes(),
                b"--directory" => dir.flags |= DIR_SHOW_OTHER_DIRECTORIES,
                b"--no-empty-directory" => dir.flags |= DIR_HIDE_EMPTY_DIRECTORIES,
                b"-i" => dir.flags |= DIR_SHOW_IGNORED,
                b"--" => break,
                _ => die!("unknown option {}", b(arg)),
            }
        }
    }
    let pl = dir.add_pattern_list(EXC_CMDL, Some(b"--exclude option"));
    excluded.iter().zip(1..).for_each(|(pattern, i)| pl.add_pattern(pattern, &b""[..].into(), -i));
    let pathspec = parse_pathspec(0, PATHSPEC_PREFER_CWD, prefix, rest);
    fill_directory(&mut dir, istate, &pathspec);
    dir.entries.iter().for_each(|name| printf!("{}\0", b(name)));
}

fn untracked_extension() -> Vec<u8> {
    let mut index = Vec::new();
    if strbuf::read_file(&mut index, the_repository().index_file()) < 0 {
        die_errno!("cannot read the index");
    }
    let Some(start) = index.windows(4).position(|w| w == b"UNTR") else { die!("no untracked cache") };
    let len = u32::from_be_bytes(index[start + 4..start + 8].try_into().expect("four bytes"));
    index[start + 8..][..len as usize].to_vec()
}

/// git status --porcelain -z --no-renames, only what is not in the index.
/// With an untracked cache, that is written to a file at the end.
fn status(istate: &IndexState, prefix: Prefix, args: &[Vec<u8>]) {
    let (mut all, mut ignored, mut cache) = (false, None, None);
    let mut rest = args;
    while let Some((arg, tail)) = rest.split_first() {
        rest = tail;
        match arg.as_slice() {
            b"-uall" => all = true,
            b"--ignored" => ignored = Some(0),
            b"--ignored=matching" => ignored = Some(DIR_SHOW_IGNORED_TOO_MODE_MATCHING),
            b"--new-cache" => add_untracked_cache(istate),
            b"--write-cache" => {
                cache = rest.first();
                rest = &rest[1..];
            }
            b"--" => break,
            _ => die!("unknown option {}", b(arg)),
        }
    }
    let mut dir = DirStruct::new(0);
    if !all {
        dir.flags |= DIR_SHOW_OTHER_DIRECTORIES | DIR_HIDE_EMPTY_DIRECTORIES;
    }
    match ignored {
        Some(mode) => dir.flags |= DIR_SHOW_IGNORED_TOO | mode,
        None => dir.untracked = istate.untracked.borrow().clone(),
    }
    dir.setup_standard_excludes();
    fill_directory(&mut dir, istate, &parse_pathspec(0, 0, prefix, rest));
    for (code, names) in [("??", &mut dir.entries), ("!!", &mut dir.ignored)] {
        names.sort();
        names.dedup();
        names.iter().for_each(|name| printf!("{} {}\0", code, b(name)));
    }
    if let (Some(file), Some(uc)) = (cache, &*istate.untracked.borrow()) {
        let mut out = Vec::new();
        write_untracked_extension(&mut out, uc, istate.repo.hash_algo());
        wrapper::write_file_buf(file, &out);
    }
}

/// test-tool dump-untracked-cache, of the index or of a file.
fn dump(istate: &IndexState, file: Option<&Vec<u8>>) {
    fn dump_dir(uc: &UntrackedCache, dir: NodeId, base: &str) {
        let d = uc.with(dir, UntrackedCacheDir::clone);
        let base = format!("{base}{}/", b(&d.name));
        // Null object IDs are of no particular algorithm.
        let algo = the_repository().hash_algo();
        printf!("{} {}", base, if d.exclude_oid.is_null() { algo.null_oid() } else { d.exclude_oid });
        for (flag, name) in [(d.recurse, " recurse"), (d.check_only, " check_only"), (d.valid, " valid")] {
            printf!("{}", if flag { name } else { "" });
        }
        printf!("\n");
        let mut untracked = d.untracked.clone();
        untracked.sort();
        untracked.iter().for_each(stdio::puts);
        let mut dirs = d.dirs.clone();
        dirs.sort_by_key(|&sub| uc.with(sub, |sub| sub.name.clone()));
        dirs.into_iter().for_each(|sub| dump_dir(uc, sub, &base));
    }
    let data = match file {
        None => untracked_extension(),
        Some(file) => {
            let mut data = Vec::new();
            strbuf::read_file(&mut data, file);
            data
        }
    };
    let algo = istate.repo.hash_algo();
    let Some(uc) = read_untracked_extension(&data, algo) else { die!("damaged untracked cache") };
    let mut copy = Vec::new();
    write_untracked_extension(&mut copy, &uc, algo);
    if copy != data {
        die!("the untracked cache is not written as it was read");
    }
    printf!("info/exclude {}\n", uc.ss_info_exclude.get().oid);
    printf!("core.excludesfile {}\n", uc.ss_excludes_file.get().oid);
    printf!("exclude_per_dir {}\n", b(&uc.exclude_per_dir));
    printf!("flags {:08x}\n", uc.dir_flags);
    if let Some(root) = uc.root() {
        dump_dir(&uc, root, "");
    }
}

/// git hash-object -w --stdin-paths
fn to_git(istate: &IndexState, prefix: Prefix) {
    records(|file| {
        let path = prefix_path(istate.repo, prefix, file);
        let flags = GLOBAL_CONV_FLAGS_EOL.get() | CONV_WRITE_OBJECT;
        let fd = wrapper::open(file, libc::O_RDONLY, 0);
        if fd < 0 {
            die_errno!("could not open '{}' for reading", b(file));
        }
        let data = if would_convert_to_git_filter_fd(Some(istate), &path) {
            convert_to_git_filter_fd(Some(istate), &path, fd, flags)
        } else {
            let mut src = Vec::new();
            strbuf::read(&mut src, fd, 0);
            convert_to_git(Some(istate), &path, &src, flags).unwrap_or(src)
        };
        wrapper::close(fd);
        let oid = istate.repo.objects().write_object(&data, ObjectType::Blob);
        printf!("{}\n", oid.expect("written"));
    });
}

fn blob(repo: &'static Repository, oid: &ObjectId) -> Vec<u8> {
    let object = repo.objects().read_object(oid);
    object.unwrap_or_else(|| die!("cannot read {}", oid)).1
}

fn parse_oid(repo: &'static Repository, arg: &[u8]) -> ObjectId {
    parse_oid_hex(arg, repo.hash_algo()).unwrap_or_else(|| die!("bad object ID {}", b(arg))).0
}

/// git cat-file --batch --filters
fn to_worktree(istate: &IndexState) {
    records(|line| {
        let space = line.iter().position(|&c| c == b' ').expect("an object and a path");
        let (oid, path) = (parse_oid(istate.repo, &line[..space]), &line[space + 1..]);
        let src = blob(istate.repo, &oid);
        printf!("{} blob {}\n", oid, src.len());
        let ca = ConvAttrs::new(Some(istate), path);
        let data = convert_to_working_tree_ca(&ca, path, &src, Some(&CheckoutMetadata::new(None, None, Some(&oid))));
        printf!("{}\n", b(data.as_ref().unwrap_or(&src)));
    });
}

/// write_entry() of entry.c. Returns whether the file was written.
fn checkout_entry(
    istate: &IndexState,
    prefix: &[u8],
    oid: &ObjectId,
    path: &[u8],
    dco: &mut DelayedCheckout,
    counter: Option<&Rc<Cell<i32>>>,
) {
    let ca = ConvAttrs::new(Some(istate), path);
    let mut data = Vec::new();
    if let Some(mut filter) = get_stream_filter_ca(&ca, oid) {
        let src = blob(istate.repo, oid);
        let (mut rest, mut buf) = (&src[..], [0; 37]);
        while !rest.is_empty() {
            let (used, made) = filter.filter(Some(rest), &mut buf).expect("no errors");
            rest = &rest[used..];
            data.extend_from_slice(&buf[..made]);
        }
        while let Some((_, made @ 1..)) = filter.filter(None, &mut buf) {
            data.extend_from_slice(&buf[..made]);
        }
    } else {
        let src = if dco.state == CeDelayState::Retry { Vec::new() } else { blob(istate.repo, oid) };
        let meta = CheckoutMetadata::new(None, None, Some(oid));
        let converted = async_convert_to_working_tree_ca(&ca, path, &src, Some(&meta), Some(dco));
        if converted.is_some()
            && let Some(item) = dco.paths.lookup_mut(path)
        {
            item.util = Some(counter.cloned().unwrap_or_default());
            return;
        }
        data = converted.unwrap_or(src);
    }
    if let Some(counter) = counter {
        counter.set(counter.get() + 1);
    }
    wrapper::write_file_buf(&[prefix, path].concat(), &data);
}

/// git checkout -q -- . of objects and paths, into the directory <prefix>, with streaming and
/// delayed filters.
fn checkout(istate: &IndexState, prefix: &[u8]) -> i32 {
    let mut dco = DelayedCheckout { state: CeDelayState::CanDelay, ..DelayedCheckout::default() };
    let mut entries = BTreeMap::new();
    records(|line| {
        let space = line.iter().position(|&c| c == b' ').expect("an object and a path");
        let (oid, path) = (parse_oid(istate.repo, &line[..space]), &line[space + 1..]);
        entries.insert(path.to_vec(), oid);
        checkout_entry(istate, prefix, &oid, path, &mut dco, None);
    });
    // finish_delayed_checkout() of entry.c
    let mut errs = false;
    dco.state = CeDelayState::Retry;
    let mut filters: Vec<Vec<u8>> = dco.filters.strings().map(<[u8]>::to_vec).collect();
    while !filters.is_empty() {
        filters.retain(|filter| {
            let mut available = StringList::new();
            if !async_query_available_blobs(filter, &mut available) {
                errs = true;
                return false;
            }
            let mut keep = !available.is_empty();
            for path in available.strings() {
                let Some(counter) = dco.paths.lookup(path).map(|item| item.util.clone().expect("set when delayed"))
                else {
                    errs = true;
                    error!(
                        "external filter '{}' signaled that '{}' is now available although it has not been delayed earlier",
                        b(filter),
                        b(path)
                    );
                    keep = false;
                    continue;
                };
                dco.paths.remove(path);
                checkout_entry(istate, prefix, &entries[path], path, &mut dco, Some(&counter));
            }
            keep
        });
    }
    for path in dco.paths.strings() {
        errs = true;
        error!("'{}' was not filtered properly", b(path));
    }
    i32::from(errs)
}

/// git sparse-checkout check-rules -z --[no-]cone --rules-file=<file>
fn check_rules(istate: &IndexState, args: &[Vec<u8>]) {
    let mut patterns = PatternList { use_cone_patterns: args[0] == b"--cone", ..PatternList::default() };
    if !patterns.add_from_file(&args[1], b"", None, 0) {
        die!("cannot read '{}'", b(&args[1]));
    }
    *istate.sparse_checkout_patterns.borrow_mut() = Some(Rc::new(patterns));
    records(|path| {
        if path_in_sparse_checkout(path, istate) {
            printf!("{}\0", b(path));
        }
    });
}

/// The content merge of git merge-tree: <path> <base> <ours> <theirs>
/// [renormalize]
fn merge(istate: &IndexState, args: &[Vec<u8>]) -> i32 {
    let labels: [&[u8]; 3] = [b"base", b"ours", b"theirs"];
    let [orig, ours, theirs] = std::array::from_fn(|i| LlMergeFile {
        content: blob(istate.repo, &parse_oid(istate.repo, &args[i + 1])),
        label: Some(labels[i]),
    });
    let opts =
        LlMergeOptions { renormalize: args.len() > 4, xdl_opts: XDF_HISTOGRAM_DIFF, ..LlMergeOptions::default() };
    let (result, merged) = ll_merge(&args[0], orig, ours, theirs, Some(istate), &opts);
    printf!("{}", b(&merged));
    result as i32
}

/// git rerere [--rerere-autoupdate] [clear | forget <pathspec> | gc | remaining | status]
fn rerere(repo: &'static Repository, prefix: Prefix, args: &[Vec<u8>]) -> i32 {
    let auto = args.first().is_some_and(|arg| arg == b"--rerere-autoupdate");
    let flags = if auto { RERERE_AUTOUPDATE } else { 0 };
    let args = &args[usize::from(auto)..];
    let mut merge_rr = MergeRr::new();
    match args.first().map(Vec::as_slice) {
        None => return repo_rerere(repo, flags),
        Some(b"forget") => return rerere_forget(repo, &parse_pathspec(0, PATHSPEC_PREFER_CWD, prefix, &args[1..])),
        Some(b"clear") => rerere_clear(repo, &mut merge_rr),
        Some(b"gc") => rerere_gc(repo, &mut merge_rr, 0),
        Some(b"status") => drop(rerere_cache_setup(repo, &mut merge_rr, flags | RERERE_READONLY)),
        Some(b"remaining") => rerere_remaining(repo, &mut merge_rr),
        _ => die!("unknown command"),
    }
    if [&b"status"[..], b"remaining"].contains(&args[0].as_slice()) {
        for item in merge_rr.iter().filter(|item| !matches!(item.util, Some(RerereUtil::Resolved))) {
            printf!("{}\n", b(&item.string));
        }
    }
    0
}

pub fn cmd_files(args: &mut Vec<Vec<u8>>) -> i32 {
    let repo = the_repository();
    let prefix = setup_git_directory(repo);
    if repo.work_tree().is_some() {
        setup_work_tree(repo);
    }
    repo_config(Some(repo), &mut |var, value, kvi| git_xmerge_config(var, value, kvi));
    if have_repository() {
        repo.settings_mut().command_requires_full_index = false;
        repo.read_index();
    }
    let istate = &*repo.index();
    let rest = args.get(2..).unwrap_or_default();
    match args.get(1).map(Vec::as_slice) {
        Some(b"check-attr") => check_attr(istate, prefix, rest),
        Some(b"check-ignore") => return check_ignore(istate, prefix, rest),
        Some(b"others") => others(istate, prefix, rest),
        Some(b"status") => status(istate, prefix, rest),
        Some(b"dump-untracked-cache") => dump(istate, rest.first()),
        Some(b"to-git") => to_git(istate, prefix),
        Some(b"to-worktree") => to_worktree(istate),
        Some(b"checkout") => return checkout(istate, &rest[0]),
        Some(b"check-rules") => check_rules(istate, rest),
        Some(b"merge") => return merge(istate, rest),
        Some(b"rerere") => return rerere(repo, prefix, rest),
        _ => die!("unknown command"),
    }
    0
}
