//! `git merge-tree`. Ported from builtin/merge-tree.c.

use crate::commit::get_merge_parent;
use crate::commit_reach::repo_get_merge_bases;
use crate::config::repo_config;
use crate::cstdlib::c_str;
use crate::environment::git_default_config;
use crate::hash::ObjectId;
use crate::help::help_unknown_ref;
use crate::merge_blobs::merge_blobs;
use crate::merge_ort::{
    MergeOptions, MergeResult, merge_display_update_messages, merge_finalize, merge_get_conflicted_files,
    merge_incore_nonrecursive, merge_incore_recursive,
};
use crate::object::s_isdir;
use crate::object_name::{repo_get_oid, repo_get_oid_treeish};
use crate::parse_options::*;
use crate::parse_options_cb::opt_strvec;
use crate::quote::write_name_quoted_relative;
use crate::repository::{Repository, the_repository};
use crate::stdio::{self, stdin, stdout};
use crate::strbuf;
use crate::string_list::{STRING_LIST_SPLIT_TRIM, StringList, split_in_place_head};
use crate::tree::parse_tree_indirect;
use crate::tree_walk::{NameEntry, TraverseInfo, TreeDesc, fill_tree_descriptor, make_traverse_path, traverse_trees};
use crate::usage::b;
use crate::write_or_die::maybe_flush_stdout_or_die;
use crate::xdiff::{XdEmitCb, XdEmitConf, XpParam};
use crate::xdiff_interface::xdi_diff;
use std::cell::{Cell, RefCell};

/// One stage of an object.
struct MergeEntry {
    stage: usize,
    mode: u32,
    oid: ObjectId,
}

/// `struct merge_list`: the stages of a path that is worth showing.
struct MergeList {
    path: Vec<u8>,
    stages: Vec<MergeEntry>,
}

impl MergeList {
    fn explanation(&self) -> &'static str {
        match self.stages.iter().map(|entry| entry.stage).collect::<Vec<_>>()[..] {
            [0, ..] => "merged",
            [3, ..] => "added in remote",
            [2, _, ..] => "added in both",
            [2] => "added in local",
            // Existed in base
            [_, _, _, ..] => "changed in both",
            [_, 3] => "removed in local",
            [_, _] => "removed in remote",
            _ => "removed in both",
        }
    }

    fn stage(&self, stage: usize) -> Option<&ObjectId> {
        self.stages.iter().find(|entry| entry.stage == stage).map(|entry| &entry.oid)
    }

    fn result(&self, r: &'static Repository) -> Option<Vec<u8>> {
        if let Some(oid) = self.stage(0) {
            return r.objects().read_object(oid).map(|(_, buf)| buf);
        }
        merge_blobs(r, &self.path, self.stage(1), self.stage(2), self.stage(3))
    }

    fn origin(&self, r: &'static Repository) -> Option<Vec<u8>> {
        r.objects().read_object(self.stage(2)?).map(|(_, buf)| buf)
    }

    fn show_diff(&self, r: &'static Repository) {
        let xecfg = XdEmitConf { ctxlen: 3, ..XdEmitConf::default() };
        let src = self.origin(r).unwrap_or_default();
        let dst = self.result(r).unwrap_or_default();
        if xdi_diff(&src, &dst, &XpParam::default(), &xecfg, &mut ShowOutf).is_err() {
            die!("unable to generate diff");
        }
    }

    fn show(&self) {
        printf!("{}\n", self.explanation());
        for MergeEntry { stage, mode, oid } in &self.stages {
            let desc = ["result", "base", "our", "their"][*stage];
            printf!("  {:<6} {:o} {} {}\n", desc, mode, oid, b(&self.path));
        }
    }
}

struct ShowOutf;

impl XdEmitCb for ShowOutf {
    fn out_line(&mut self, mb: &[&[u8]]) -> i32 {
        mb.iter().for_each(|part| stdout().write(c_str(part)));
        0
    }
}

fn oid<'a>(entry: &'a Option<NameEntry<'_>>) -> Option<&'a ObjectId> {
    entry.as_ref().map(|entry| &entry.oid).filter(|oid| !oid.is_null())
}

fn is_dir(entry: &Option<NameEntry<'_>>) -> bool {
    entry.as_ref().is_some_and(|entry| s_isdir(entry.mode))
}

/// An empty entry never compares same, not even to another empty entry
fn same_entry(a: &Option<NameEntry<'_>>, b: &Option<NameEntry<'_>>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => oid(a).is_some() && x.oid == y.oid && x.mode == y.mode,
        _ => false,
    }
}

fn both_empty(a: &Option<NameEntry<'_>>, b: &Option<NameEntry<'_>>) -> bool {
    oid(a).is_none() && oid(b).is_none()
}

/// `resolve()`: takes `result` instead of `ours`.
fn resolve(info: &TraverseInfo<'_>, ours: &NameEntry<'_>, result: &NameEntry<'_>, list: &mut Vec<MergeList>) {
    list.push(MergeList {
        path: make_traverse_path(Some(info), result.path),
        stages: [(0, result), (2, ours)]
            .map(|(stage, entry)| MergeEntry { stage, mode: entry.mode, oid: entry.oid })
            .into(),
    });
}

fn unresolved_directory(
    r: &'static Repository,
    info: &TraverseInfo<'_>,
    n: &[Option<NameEntry<'_>>],
    list: &mut Vec<MergeList>,
) {
    let Some(p) = n.iter().flatten().find(|entry| s_isdir(entry.mode)) else {
        return; // there is no tree here
    };
    let newbase = make_traverse_path(Some(info), p.path);
    let bufs = [0, 1, 2].map(|i| fill_tree_descriptor(r, n[i].as_ref().filter(|e| s_isdir(e.mode)).map(|e| &e.oid)));
    trivial_merge_trees(r, &bufs, &newbase, list);
}

fn unresolved(r: &'static Repository, info: &TraverseInfo<'_>, n: &[Option<NameEntry<'_>>], list: &mut Vec<MergeList>) {
    unresolved_directory(r, info, n, list);

    let files =
        || (1..).zip(n).filter_map(|(stage, entry)| Some((stage, entry.as_ref().filter(|e| !s_isdir(e.mode))?)));
    let stages: Vec<_> = files().map(|(stage, e)| MergeEntry { stage, mode: e.mode, oid: e.oid }).collect();
    if let Some((_, entry)) = files().next() {
        list.push(MergeList { path: make_traverse_path(Some(info), entry.path), stages });
    }
}

/// Merge two trees together (t[1] and t[2]), using a common base (t[0])
/// as the origin.
///
/// This walks the (sorted) trees in lock-step, checking every possible
/// name. Note that directories automatically sort differently from other
/// files (see "base_name_compare"), so you'll never see file/directory
/// conflicts, because they won't ever compare the same.
///
/// IOW, if a directory changes to a filename, it will automatically be
/// seen as the directory going away, and the filename being created.
///
/// Think of this as a three-way diff.
///
/// The successful merge rules are the same as for the three-way merge
/// in git-read-tree.
fn threeway_callback(
    r: &'static Repository,
    entry: &[Option<NameEntry<'_>>],
    info: &TraverseInfo<'_>,
    list: &mut Vec<MergeList>,
) {
    // Same in both?
    if same_entry(&entry[1], &entry[2]) || both_empty(&entry[1], &entry[2]) {
        // Modified, added or removed identically
        return;
    }

    if same_entry(&entry[0], &entry[1])
        && let (Some(ours), Some(theirs)) = (&entry[1], &entry[2])
        && !theirs.oid.is_null()
        && !is_dir(&entry[2])
    {
        // We did not touch, they modified -- take theirs
        resolve(info, ours, theirs, list);
        return;
    }
    // If we did not touch a directory but they made it
    // into a file, we fall through and unresolved()
    // recurses down.  Likewise for the opposite case.

    if same_entry(&entry[0], &entry[2]) || both_empty(&entry[0], &entry[2]) {
        // We added, modified or removed, they did not touch -- take ours
        return;
    }

    unresolved(r, info, entry, list);
}

fn trivial_merge_trees(r: &'static Repository, bufs: &[Vec<u8>; 3], base: &[u8], list: &mut Vec<MergeList>) {
    let t = [0, 1, 2].map(|i| TreeDesc::new(r.hash_algo(), &bufs[i]));
    traverse_trees(r, &t, &mut TraverseInfo::new(base), &mut |mask, _, entry, info| {
        threeway_callback(r, entry, info, list);
        mask as i32
    });
}

fn trivial_merge(r: &'static Repository, revs: &[Vec<u8>]) -> i32 {
    let bufs = [0, 1, 2].map(|i| {
        let rev = &revs[i];
        let Some(oid) = repo_get_oid(r, rev) else { die!("unknown rev {}", b(rev)) };
        fill_tree_descriptor(r, Some(&oid))
    });
    let mut merge_result = Vec::new();
    trivial_merge_trees(r, &bufs, b"", &mut merge_result);
    for walk in merge_result {
        walk.show();
        walk.show_diff(r);
    }
    0
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Unknown,
    Trivial,
    Real,
}

struct MergeTreeOptions {
    allow_unrelated_histories: bool,
    show_messages: i32,
    name_only: bool,
    use_stdin: bool,
    line_termination: u8,
    merge_options: MergeOptions,
}

fn real_merge(
    o: &MergeTreeOptions,
    merge_base: Option<&[u8]>,
    branch1: &[u8],
    branch2: &[u8],
    prefix: Option<&[u8]>,
) -> i32 {
    let repo = the_repository();
    let mut result = MergeResult::default();
    let mut opt = o.merge_options.clone();
    opt.show_rename_progress = false;
    opt.branch1 = branch1.to_vec();
    opt.branch2 = branch2.to_vec();

    if let Some(merge_base) = merge_base {
        // We actually only need the trees because we already
        // have a merge base.
        let [base_tree, parent1_tree, parent2_tree] = [merge_base, branch1, branch2].map(|name| {
            let Some(oid) = repo_get_oid_treeish(repo, name) else { die!("could not parse as tree '{}'", b(name)) };
            parse_tree_indirect(repo, &oid).unwrap_or_else(|| die!("unable to read tree ({})", oid))
        });
        opt.ancestor = Some(merge_base.to_vec());
        merge_incore_nonrecursive(&mut opt, base_tree, parent1_tree, parent2_tree, &mut result);
    } else {
        let [parent1, parent2] = [branch1, branch2].map(|name| {
            get_merge_parent(name)
                .unwrap_or_else(|| help_unknown_ref(name, "merge-tree", tr!("not something we can merge")))
        });

        // Get the merge bases, in reverse order; see comment above
        // merge_incore_recursive()
        let Some(mut merge_bases) = repo_get_merge_bases(repo, parent1, parent2) else { stdio::exit(128) };
        if merge_bases.is_empty() && !o.allow_unrelated_histories {
            die!("refusing to merge unrelated histories");
        }
        merge_bases.reverse();
        merge_incore_recursive(&mut opt, &merge_bases, parent1, parent2, &mut result);
    }

    if result.clean < 0 {
        die!("failure to merge");
    }
    let clean = result.clean != 0;

    if !opt.mergeability_only {
        let show_messages = if o.show_messages == -1 { !clean } else { o.show_messages != 0 };
        let term = o.line_termination;

        if o.use_stdin {
            printf!("{}{}", result.clean, char::from(term));
        }
        let Some(tree) = result.tree else { BUG!("a merge without a tree") };
        printf!("{}{}", tree.object.oid, char::from(term));
        if !clean {
            let mut last: Option<&[u8]> = None;
            let conflicted_files = merge_get_conflicted_files(&result);
            for item in &conflicted_files {
                let name = &item.string[..];
                match &item.util {
                    Some(c) if !o.name_only => printf!("{:06o} {} {}\t", c.mode, c.oid, c.stage),
                    _ if last == Some(name) => continue,
                    _ => {}
                }
                write_name_quoted_relative(name, prefix, &mut stdout(), term);
                last = Some(name);
            }
        }
        if show_messages {
            stdout().putc(term);
            merge_display_update_messages(&opt, term == 0, &result);
        }
        if o.use_stdin {
            stdout().putc(term);
        }
    }

    merge_finalize(&opt, &mut result);
    i32::from(!clean) // result.clean < 0 handled above
}

/// Performs one merge for each line of the standard input.
fn merge_stdin(o: &MergeTreeOptions, prefix: Option<&[u8]>) {
    let mut buf = Vec::new();
    while strbuf::getdelim(&mut buf, &mut stdin(), b'\n') {
        let mut split = StringList::<()>::new();
        split.split_f(c_str(&buf), b" ", None, STRING_LIST_SPLIT_TRIM);
        let words: Vec<&[u8]> = split.strings().collect();
        match words[..] {
            [base, b"--", branch1, branch2] => real_merge(o, Some(base), branch1, branch2, prefix),
            [branch1, branch2] if branch2 != b"--" => real_merge(o, None, branch1, branch2, prefix),
            _ => die!("malformed input line: '{}'.", b(split_in_place_head(&buf, &split))),
        };
        maybe_flush_stdout_or_die("stdout");
    }
}

const USAGE: &[&str] = &[
    "git merge-tree [--write-tree] [<options>] <branch1> <branch2>",
    "git merge-tree [--trivial-merge] <base-tree> <branch1> <branch2>",
];

pub fn cmd_merge_tree(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let repo = the_repository();
    let mode = Cell::new(Mode::Unknown);
    let show_messages = Cell::new(-1);
    let [name_only, use_stdin, allow_unrelated_histories, quiet] = [const { Cell::new(false) }; 4];
    let line_termination = Cell::new(i32::from(b'\n'));
    let merge_base = RefCell::<OptString>::default();
    let xopts = RefCell::<Vec<Vec<u8>>>::default();
    let options = [
        opt_cmdmode(0, "write-tree", &mode, "do a real merge instead of a trivial merge", Mode::Real),
        opt_cmdmode(0, "trivial-merge", &mode, "do a trivial merge only", Mode::Trivial),
        opt_bool(0, "messages", &show_messages, "also show informational/conflict messages"),
        opt_bool(0, "quiet", &quiet, "suppress all output; only exit status wanted").flags(PARSE_OPT_NONEG),
        opt_set_int(b'z', "", &line_termination, "separate paths with the NUL character", 0),
        opt_bool(0, "name-only", &name_only, "list filenames without modes/oids/stages").flags(PARSE_OPT_NONEG),
        opt_bool(0, "allow-unrelated-histories", &allow_unrelated_histories, "allow merging unrelated histories")
            .flags(PARSE_OPT_NONEG),
        opt_bool(0, "stdin", &use_stdin, "perform multiple merges, one per line of input").flags(PARSE_OPT_NONEG),
        opt_string(0, "merge-base", &merge_base, "tree-ish", "specify a merge-base for the merge"),
        opt_strvec(b'X', "strategy-option", &xopts, "option=value", "option for selected merge strategy"),
    ];

    // Parse arguments
    let mut original_argc = args.len() - 1; // ignoring args[0]
    let argc = parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_STOP_AT_NON_OPTION);

    let quiet = quiet.get();
    if quiet && show_messages.get() == -1 {
        show_messages.set(0);
    }
    let mut o = MergeTreeOptions {
        allow_unrelated_histories: allow_unrelated_histories.get(),
        show_messages: show_messages.get(),
        name_only: name_only.get(),
        use_stdin: use_stdin.get(),
        line_termination: line_termination.get() as u8,
        merge_options: MergeOptions::new_basic(repo),
    };
    o.merge_options.mergeability_only = quiet;
    for (given, name) in [
        (o.show_messages != 0, "--messages"),
        (o.name_only, "--name-only"),
        (o.use_stdin, "--stdin"),
        (o.line_termination == 0, "-z"),
    ] {
        die_for_incompatible_opts(&[(quiet, "--quiet"), (given, name)]);
    }

    let xopts = xopts.borrow();
    if !xopts.is_empty() && mode.get() == Mode::Trivial {
        die!("--trivial-merge is incompatible with all other options");
    }
    for xopt in xopts.iter() {
        if !o.merge_options.parse(xopt) {
            die!("unknown strategy option: -X{}", b(xopt));
        }
    }

    // Handle --stdin
    let merge_base = merge_base.borrow();
    if o.use_stdin {
        if mode.get() == Mode::Trivial {
            die!("--trivial-merge is incompatible with all other options");
        }
        if merge_base.is_some() {
            die!("options '{}' and '{}' cannot be used together", "--merge-base", "--stdin");
        }
        o.line_termination = 0;
        merge_stdin(&o, prefix);
        return 0;
    }

    // Figure out which mode to use
    let (mode, expected_remaining_argc) = match (mode.get(), argc) {
        (Mode::Unknown, 2) => (Mode::Real, 2),
        (Mode::Unknown, 3) => (Mode::Trivial, 3),
        (Mode::Unknown, _) => usage_with_options(USAGE, &options),
        (Mode::Real, _) => (Mode::Real, 2),
        (Mode::Trivial, _) => {
            // Removal of `--trivial-merge` is expected
            original_argc -= 1;
            (Mode::Trivial, 3)
        }
    };
    if mode == Mode::Trivial && argc < original_argc {
        die!("--trivial-merge is incompatible with all other options");
    }
    if argc != expected_remaining_argc {
        usage_with_options(USAGE, &options);
    }

    repo_config(Some(repo), &mut |var, value, kvi| git_default_config(var, value, kvi));

    // Do the relevant type of merge
    if mode == Mode::Real {
        real_merge(&o, merge_base.as_deref(), &args[0], &args[1], prefix)
    } else {
        trivial_merge(repo, &args)
    }
}
