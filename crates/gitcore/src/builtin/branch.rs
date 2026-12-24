//! `git branch`. Ported from builtin/branch.c.
//
// Copyright (c) 2006 Kristian Høgsberg <krh@redhat.com>
// Based on git-branch.sh by Junio C Hamano.

use crate::advice::{Advice, advice_enabled};
use crate::alloc::CommitRef;
use crate::branch::*;
use crate::color::*;
use crate::column::*;
use crate::commit::lookup_commit_reference;
use crate::commit_reach::repo_in_merge_bases;
use crate::config::*;
use crate::diff::want_color;
use crate::editor::launch_editor;
use crate::environment::{BranchTrack, DEFAULT_ABBREV, comment_line_str, git_default_config};
use crate::git::setup_auto_pager;
use crate::hash::ObjectId;
use crate::object_name::{INTERPRET_BRANCH_LOCAL, INTERPRET_BRANCH_REMOTE, repo_find_unique_abbrev};
use crate::pager::{pager_in_use, term_columns};
use crate::parse_options::*;
use crate::parse_options_cb::*;
use crate::path::repo_git_path;
use crate::ref_filter::setup_ref_filter_porcelain_msg;
use crate::ref_filter::*;
use crate::refs::*;
use crate::remote::*;
use crate::repository::{Repository, the_repository};
use crate::stdio::{exit, puts};
use crate::strbuf;
use crate::string_list::StringList;
use crate::strmap::StrMap;
use crate::usage::b;
use crate::utf8::utf8_strwidth;
use crate::worktree::{Worktree, get_worktrees};
use crate::wrapper::write_file_buf;
use std::cell::{Cell, RefCell};
use std::convert::Infallible;

const BUILTIN_BRANCH_USAGE: &[&str] = &[
    "git branch [<options>] [-r | -a] [--merged] [--no-merged] [(--forked <branch>)...]",
    "git branch [<options>] [-f] [--recurse-submodules] <branch-name> [<start-point>]",
    "git branch [<options>] [-l] [<pattern>...]",
    "git branch [<options>] [-r] (-d | -D) <branch-name>...",
    "git branch [<options>] (-m | -M) [<old-branch>] <new-branch>",
    "git branch [<options>] (-c | -C) [<old-branch>] <new-branch>",
    "git branch [<options>] [-r | -a] [--points-at]",
    "git branch [<options>] [-r | -a] [--format]",
    "git branch [<options>] (--delete-merged <pattern>)... [<branch-pattern>...]",
];

#[derive(Clone, Copy)]
enum ColorBranch {
    Reset,
    Remote = 2,
    Local,
    Current,
    Upstream,
    Worktree,
}

pub const COLOR_BRANCH_SLOTS: [Option<&str>; 7] =
    [Some("reset"), Some("plain"), Some("remote"), Some("local"), Some("current"), Some("upstream"), Some("worktree")];

struct BranchColors {
    use_color: GitColorbool,
    colors: [Vec<u8>; 7],
}

impl BranchColors {
    fn get(&self, ix: ColorBranch) -> &[u8] {
        if want_color(self.use_color) { &self.colors[ix as usize] } else { b"" }
    }
}

fn in_merge_bases(rev: CommitRef, reference: CommitRef) -> bool {
    repo_in_merge_bases(the_repository(), rev, reference).unwrap_or_else(|| exit(128))
}

/// This checks whether the merge bases of branch and HEAD (or
/// the other branch this branch builds upon) contains the
/// branch, which means that the branch has already been merged
/// safely to HEAD (or the other branch).
fn branch_merged(kind: u32, name: &[u8], rev: CommitRef, head_rev: Option<CommitRef>) -> bool {
    let r = the_repository();
    let mut reference = None;
    if kind == FILTER_REFS_BRANCHES
        && let Ok(upstream) = branch_get_upstream(branch_get(Some(name)))
        && let Ok(resolved) = get_main_ref_store(r).resolve_ref_unsafe(&upstream, RESOLVE_REF_READING)
    {
        reference = Some((resolved.name, lookup_commit_reference(r, &resolved.oid)));
    }
    let reference_rev = reference.as_ref().and_then(|(_, rev)| *rev).or(head_rev);
    let merged = reference_rev.is_some_and(|reference| in_merge_bases(rev, reference));

    // After the safety valve is fully redefined to "check with
    // upstream, if any, otherwise with HEAD", we should just
    // return the result of the repo_in_merge_bases() above without
    // any of the following code, but during the transition period,
    // a gentle reminder is in order.  Callers that opt out of the
    // HEAD fallback by passing no head_rev are not interested in
    // the reminder either: they have already established that the
    // branch has an upstream, so HEAD is irrelevant to the decision.
    if let Some(head_rev) = head_rev
        && Some(head_rev) != reference_rev
        && in_merge_bases(rev, head_rev) != merged
    {
        let reference_name = reference.map(|(name, _)| name).unwrap_or_default();
        if merged {
            warning!(
                "deleting branch '{}' that has been merged to\n         '{}', but not yet merged to HEAD",
                b(name),
                b(&reference_name)
            );
        } else {
            warning!(
                "not deleting branch '{}' that is not yet merged to\n         '{}', even though it is merged to HEAD",
                b(name),
                b(&reference_name)
            );
        }
    }
    merged
}

const DELETE_BRANCH_FORCE: u32 = 1 << 0;
const DELETE_BRANCH_QUIET: u32 = 1 << 1;
const DELETE_BRANCH_SKIP_UNMERGED: u32 = 1 << 2;
const DELETE_BRANCH_NO_HEAD_FALLBACK: u32 = 1 << 3;
const DELETE_BRANCH_DRY_RUN: u32 = 1 << 4;

/// Whether the branch may be deleted.
fn check_branch_commit(
    branchname: &[u8],
    refname: &[u8],
    oid: &ObjectId,
    head_rev: Option<CommitRef>,
    kinds: u32,
    flags: u32,
) -> bool {
    let rev = lookup_commit_reference(the_repository(), oid);
    if flags & DELETE_BRANCH_FORCE != 0 {
        return true;
    }
    let Some(rev) = rev else {
        error!("couldn't look up commit object for '{}'", b(refname));
        return false;
    };
    if !branch_merged(kinds, branchname, rev, head_rev) {
        if flags & DELETE_BRANCH_SKIP_UNMERGED == 0 {
            error!("the branch '{}' is not fully merged", b(branchname));
            advise_if_enabled!(
                Advice::ForceDeleteBranch,
                "If you are sure you want to delete it, run 'git branch -D {}'",
                b(branchname)
            );
        }
        return false;
    }
    true
}

fn delete_branch_config(branchname: &[u8]) {
    let section = [b"branch.", branchname].concat();
    if repo_config_rename_section_in_file(the_repository(), None, &section, None) < 0 {
        warning!("update of config-file failed");
    }
}

fn delete_branches(args: &[Vec<u8>], kinds: u32, mut flags: u32, head_oid: &ObjectId) -> i32 {
    let r = the_repository();
    let refs = get_main_ref_store(r);
    let remotes = &b"refs/remotes/"[..];
    let remote_branch = kinds == FILTER_REFS_REMOTES;
    let (namespace, allowed_interpret) = match kinds {
        FILTER_REFS_REMOTES => {
            flags |= DELETE_BRANCH_FORCE;
            (remotes, INTERPRET_BRANCH_REMOTE)
        }
        FILTER_REFS_BRANCHES => (&b"refs/heads/"[..], INTERPRET_BRANCH_LOCAL),
        _ => die!("cannot use -a with -d"),
    };
    let mut head_rev = None;
    if flags & (DELETE_BRANCH_FORCE | DELETE_BRANCH_NO_HEAD_FALLBACK) == 0 {
        head_rev = lookup_commit_reference(r, head_oid);
    }

    let mut ret = 0;
    let mut refs_to_delete: StringList<Vec<u8>> = StringList::new();
    for arg in args {
        let mut bname = Vec::new();
        copy_branchname(r, &mut bname, arg, allowed_interpret);
        let name = [namespace, &bname].concat();

        if kinds == FILTER_REFS_BRANCHES {
            if let Some(path) = branch_bisecting(&name) {
                error!("cannot delete branch '{}' used by worktree at '{}' for bisect", b(&bname), b(&path));
                ret = 1;
                continue;
            }
            if let Some(path) = branch_checked_out(&name) {
                error!("cannot delete branch '{}' used by worktree at '{}'", b(&bname), b(&path));
                ret = 1;
                continue;
            }
        }

        let resolve_flags = RESOLVE_REF_READING | RESOLVE_REF_NO_RECURSE | RESOLVE_REF_ALLOW_BAD_NAME;
        let Ok(target) = refs.resolve_ref_unsafe(&name, resolve_flags) else {
            if remote_branch {
                error!("remote-tracking branch '{}' not found", b(&bname));
            } else if refs.resolve_ref_unsafe(&[remotes, &bname].concat(), resolve_flags).is_ok() {
                error!("branch '{}' not found.\nDid you forget --remote?", b(&bname));
            } else {
                error!("branch '{}' not found", b(&bname));
            }
            ret = 1;
            continue;
        };

        if target.flags & (REF_ISSYMREF | REF_ISBROKEN) == 0
            && !check_branch_commit(&bname, &name, &target.oid, head_rev, kinds, flags)
        {
            if flags & DELETE_BRANCH_SKIP_UNMERGED == 0 {
                ret = 1;
            }
            continue;
        }

        let describe_ref = if target.flags & REF_ISBROKEN != 0 {
            b"broken".to_vec()
        } else if target.flags & REF_ISSYMREF != 0 {
            target.name
        } else {
            repo_find_unique_abbrev(r, &target.oid, DEFAULT_ABBREV.get()).into_bytes()
        };
        refs_to_delete.append(name).util = Some(describe_ref);
    }

    let dry_run = flags & DELETE_BRANCH_DRY_RUN != 0;
    if !dry_run {
        let mut names: StringList = StringList::new();
        for name in refs_to_delete.strings() {
            names.append(name);
        }
        if refs.delete_refs(None, &names, REF_NO_DEREF) != 0 {
            ret = 1;
        }
    }

    let quiet = flags & DELETE_BRANCH_QUIET != 0;
    for item in refs_to_delete.iter() {
        let refname = &item.string[namespace.len()..];
        let deleted = !dry_run && !refs.ref_exists(&item.string);
        if (dry_run || deleted) && !quiet {
            let (name, was) = (b(refname), b(item.util.as_deref().unwrap_or_default()));
            let line = match (dry_run, kinds == FILTER_REFS_REMOTES) {
                (true, true) => tr!("Would delete remote-tracking branch {} (was {}).\n", name, was),
                (true, false) => tr!("Would delete branch {} (was {}).\n", name, was),
                (false, true) => tr!("Deleted remote-tracking branch {} (was {}).\n", name, was),
                (false, false) => tr!("Deleted branch {} (was {}).\n", name, was),
            };
            printf!("{}", line);
        }
        if deleted {
            delete_branch_config(refname);
        }
    }
    ret
}

fn calc_maxwidth(refs: &RefArray, remote_bonus: i32) -> i32 {
    let width = |it: &RefArrayItem| {
        let desc = if it.kind == FILTER_REFS_DETACHED_HEAD {
            utf8_strwidth(&get_head_description())
        } else {
            let name = &it.refname[..];
            let short = name.strip_prefix(b"refs/remotes/").or_else(|| name.strip_prefix(b"refs/heads/"));
            utf8_strwidth(short.unwrap_or(name))
        };
        desc + if it.kind == FILTER_REFS_REMOTES { remote_bonus } else { 0 }
    };
    refs.items.iter().map(width).max().unwrap_or(0).max(0)
}

fn build_format(filter: &RefFilter, colors: &BranchColors, maxwidth: i32, remote_prefix: &str) -> Vec<u8> {
    let color = |ix| b(colors.get(ix)).to_string();
    let reset = color(ColorBranch::Reset);
    let mut local = format!(
        "%(if)%(HEAD)%(then)* {}%(else)%(if)%(worktreepath)%(then)+ {}%(else)  {}%(end)%(end)",
        color(ColorBranch::Current),
        color(ColorBranch::Worktree),
        color(ColorBranch::Local)
    );
    let mut remote = format!("  {}", color(ColorBranch::Remote));

    if filter.verbose != 0 {
        let obname = match filter.abbrev {
            ..0 => "%(objectname:short)".to_owned(),
            0 => "%(objectname)".to_owned(),
            abbrev => format!("%(objectname:short={abbrev})"),
        };
        local += &format!("%(align:{maxwidth},left)%(refname:lstrip=2)%(end){reset} {obname} ");

        if filter.verbose > 1 {
            local += &format!(
                "%(if:notequals=*)%(HEAD)%(then)%(if)%(worktreepath)%(then)({}%(worktreepath){reset}) %(end)%(end)",
                color(ColorBranch::Worktree)
            );
            local += &format!(
                "%(if)%(upstream)%(then)[{}%(upstream:short){reset}%(if)%(upstream:track)\
                 %(then): %(upstream:track,nobracket)%(end)] %(end)%(contents:subject)",
                color(ColorBranch::Upstream)
            );
        } else {
            local += "%(if)%(upstream:track)%(then)%(upstream:track) %(end)%(contents:subject)";
        }

        remote += &format!(
            "%(align:{maxwidth},left){remote_prefix}%(refname:lstrip=2)%(end){reset}\
             %(if)%(symref)%(then) -> %(symref:short)\
             %(else) {obname} %(contents:subject)%(end)"
        );
    } else {
        let symref = "%(if)%(symref)%(then) -> %(symref:short)%(end)";
        local += &format!("%(refname:lstrip=2){reset}{symref}");
        remote += &format!("{remote_prefix}%(refname:lstrip=2){reset}{symref}");
    }

    format!("%(if:notequals=refs/remotes)%(refname:rstrip=-2)%(then){local}%(else){remote}%(end)").into_bytes()
}

fn print_ref_list(
    filter: &mut RefFilter,
    sorting: &[RefSorting],
    given_format: Option<Vec<u8>>,
    mut format: RefFormat,
    colors: &BranchColors,
    colopts: u32,
) {
    // If we are listing more than just remote branches,
    // then remote branches will have a "remotes/" prefix.
    // We need to account for this in the width.
    let remote_prefix = if filter.kind != FILTER_REFS_REMOTES { "remotes/" } else { "" };

    let mut array = RefArray::default();
    let kind = filter.kind;
    filter_refs(&mut array, filter, kind);

    let maxwidth = if filter.verbose != 0 { calc_maxwidth(&array, remote_prefix.len() as i32) } else { 0 };
    format.format = given_format.unwrap_or_else(|| build_format(filter, colors, maxwidth, remote_prefix));
    format.use_color = colors.use_color;

    if verify_ref_format(&mut format) != 0 {
        die!("unable to parse format string");
    }

    array.filter_ahead_behind(the_repository());
    array.sort(sorting);

    if column_active(colopts) {
        let format_item = |item: &RefArrayItem| {
            let mut out = Vec::new();
            item.format(&format, &mut out).unwrap_or_else(|err| die!("{}", b(&err)));
            strbuf::until_nul(&out).to_vec()
        };
        // format to a list to let print_columns() do its job
        let output: Vec<Vec<u8>> = array.items.iter().map(format_item).collect();
        print_columns(&output, colopts, None, term_columns);
    } else {
        array.print_formatted(&format);
    }
}

fn print_current_branch_name() {
    let Ok(head) = get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", 0) else {
        die!("could not resolve HEAD");
    };
    if head.flags & REF_ISSYMREF == 0 {
        return;
    }
    match head.name.strip_prefix(b"refs/heads/") {
        Some(shortname) => puts(shortname),
        None => die!("HEAD ({}) points outside of refs/heads/", b(&head.name)),
    }
}

fn reject_rebase_or_bisect_branch(worktrees: &[Worktree], target: &[u8]) {
    for wt in worktrees.iter().filter(|wt| wt.is_detached) {
        if wt.is_being_rebased(target) {
            die!("branch {} is being rebased at {}", b(target), b(&wt.path));
        }
        if wt.is_being_bisected(target) {
            die!("branch {} is being bisected at {}", b(target), b(&wt.path));
        }
    }
}

/// Update all per-worktree HEADs pointing at the old ref to point the new ref.
/// This will be used when renaming a branch. Returns whether it is successful.
fn replace_each_worktree_head_symref(worktrees: &[Worktree], oldref: &[u8], newref: &[u8], logmsg: &[u8]) -> bool {
    let mut ok = true;
    for wt in worktrees {
        if wt.is_detached || wt.head_ref.as_deref() != Some(oldref) {
            continue;
        }
        if get_worktree_ref_store(wt).update_symref(b"HEAD", newref, Some(logmsg)) != 0 {
            error!("HEAD of working tree {} is not updated", b(&wt.path));
            ok = false;
        }
    }
    ok
}

fn copy_or_rename_branch(oldname: &[u8], newname: &[u8], copy: bool, force: bool) {
    let r = the_repository();
    let worktrees = get_worktrees(r);
    let refs = get_main_ref_store(r);
    let (mut oldref, mut newref) = (Vec::new(), Vec::new());
    let mut recovery = false;

    if !check_branch_ref(r, &mut oldref, oldname) {
        // Bad name --- this could be an attempt to rename a
        // ref that we used to allow to be created by accident.
        if refs.ref_exists(&oldref) {
            recovery = true;
        } else {
            let code = die_message!("invalid branch name: '{}'", b(oldname));
            advise_if_enabled!(Advice::RefSyntax, "See 'git help check-ref-format'");
            exit(code);
        }
    }

    let head = worktrees.iter().find(|wt| wt.head_ref.as_ref() == Some(&oldref));
    let is_orphan = head.is_some_and(|wt| wt.head_oid.is_null());
    if (copy || head.is_none()) && !refs.ref_exists(&oldref) {
        if head.is_some() {
            die!("no commit on branch '{}' yet", b(oldname));
        }
        die!("no branch named '{}'", b(oldname));
    }

    // A command like "git branch -M currentbranch currentbranch" cannot
    // cause the worktree to become inconsistent with HEAD, so allow it.
    if oldname == newname {
        validate_branchname(newname, &mut newref);
    } else {
        validate_new_branchname(newname, &mut newref, force);
    }

    reject_rebase_or_bisect_branch(&worktrees, &oldref);

    let (Some(interpreted_oldname), Some(interpreted_newname)) =
        (oldref.strip_prefix(b"refs/heads/"), newref.strip_prefix(b"refs/heads/"))
    else {
        BUG!("expected prefix missing for refs");
    };

    let what = if copy { "copied" } else { "renamed" };
    let logmsg = xstrfmt!("Branch: {} {} to {}", what, b(&oldref), b(&newref));

    if !copy && !is_orphan && refs.rename_ref(&oldref, &newref, Some(&logmsg)) != 0 {
        die!("branch rename failed");
    }
    if copy && refs.copy_existing_ref(&oldref, &newref, Some(&logmsg)) != 0 {
        die!("branch copy failed");
    }

    if recovery {
        if copy {
            warning!("created a copy of a misnamed branch '{}'", b(interpreted_oldname));
        } else {
            warning!("renamed a misnamed branch '{}' away", b(interpreted_oldname));
        }
    }

    if !copy && head.is_some() && !replace_each_worktree_head_symref(&worktrees, &oldref, &newref, &logmsg) {
        die!("branch renamed to {}, but HEAD is not updated", b(newname));
    }

    let oldsection = [b"branch.", interpreted_oldname].concat();
    let newsection = [b"branch.", interpreted_newname].concat();
    if !copy && repo_config_rename_section_in_file(r, None, &oldsection, Some(&newsection)) < 0 {
        die!("branch is renamed, but update of config-file failed");
    }
    if copy
        && interpreted_oldname != interpreted_newname
        && repo_config_copy_section_in_file(r, None, &oldsection, &newsection) < 0
    {
        die!("branch is copied, but update of config-file failed");
    }
}

/// The short name of the local branch that is the upstream of `branch`.
fn local_upstream(branch: Option<BranchRef>) -> Option<Vec<u8>> {
    let upstream = branch_get_upstream(branch).ok()?;
    upstream.strip_prefix(b"refs/heads/").map(<[u8]>::to_vec)
}

fn protect_stacked_branch_bases(refs: Refs, deletable: &mut StrMap<()>, protected: &mut StrMap<()>) {
    let opts = RefsForEachRefOptions { prefix: Some(b"refs/heads/"), ..Default::default() };
    refs.for_each_ref_ext(&opts, &mut |ref_| {
        let Some(branch_name) = ref_.name.strip_prefix(b"refs/heads/") else {
            BUG!("expected local branch ref, got '{}'", b(ref_.name));
        };
        if !deletable.contains(branch_name)
            && let Some(upstream) = local_upstream(branch_get(Some(branch_name)))
            && deletable.contains(&upstream)
        {
            protected.put(&upstream, ());
        }
        0
    });
    for name in protected.keys() {
        deletable.remove(name);
    }
}

fn clear_deleted_upstreams(protected: &StrMap<()>, deletable: &StrMap<()>) {
    for name in protected.keys() {
        let branch = branch_get(Some(name));
        if local_upstream(branch).is_some_and(|upstream| deletable.contains(&upstream)) {
            for key in [&b".merge"[..], b".remote"] {
                repo_config_set_gently(the_repository(), &[b"branch.", name, key].concat(), None);
            }
        }
    }
}

fn branch_pushes_to_upstream(branch: BranchRef, upstream: &[u8]) -> bool {
    let Some(remote) = remote_get(Some(&remote_for_branch(Some(branch)).0)) else { return false };
    let push = remote.push.borrow();
    let push_refname = if push.items.is_empty() { Some(branch.refname.to_vec()) } else { push.apply(branch.refname) };
    let tracking = push_refname.and_then(|name| remote.fetch.borrow().apply(&name));
    tracking.as_deref() == Some(upstream)
}

fn delete_merged_branches(upstreams: &[Vec<u8>], args: Vec<Vec<u8>>, flags: u32, head_oid: &ObjectId) -> i32 {
    let r = the_repository();
    let mut filter = RefFilter::default();
    for upstream in upstreams {
        if !filter.forked_add(upstream) {
            die!("'{}' is not a valid branch or pattern", b(upstream));
        }
    }

    filter.kind = FILTER_REFS_BRANCHES;
    filter.name_patterns = args;
    let mut candidates = RefArray::default();
    filter_refs(&mut candidates, &mut filter, FILTER_REFS_BRANCHES);

    let refs = get_main_ref_store(r);
    let mut deletable = StrMap::new();
    for candidate in &candidates.items {
        let Some(branch_name) = candidate.refname.strip_prefix(b"refs/heads/") else {
            BUG!("filter returned non-branch ref '{}'", b(&candidate.refname));
        };
        if branch_checked_out(&candidate.refname).is_some() {
            continue;
        }

        let Some(branch) = branch_get(Some(branch_name)) else { continue };
        let Ok(upstream) = branch_get_upstream(Some(branch)) else { continue };
        if !refs.ref_exists(&upstream) || branch_pushes_to_upstream(branch, &upstream) {
            continue;
        }
        let (kinds, check_flags) = (FILTER_REFS_BRANCHES, DELETE_BRANCH_SKIP_UNMERGED);
        if !check_branch_commit(branch_name, branch_name, &candidate.objectname, None, kinds, check_flags) {
            continue;
        }

        let key = [b"branch.", branch_name, b".deletemerged"].concat();
        if let Some(value) = r.config().get_last(&key)
            && !git_config_bool(&key, value.value.as_deref())
        {
            if flags & DELETE_BRANCH_QUIET == 0 {
                eprintf!(_("Skipping '{}' (branch.{}.deleteMerged is false)\n"), b(branch_name), b(branch_name));
            }
            continue;
        }
        deletable.put(branch_name, ());
    }

    let mut protected = StrMap::new();
    protect_stacked_branch_bases(refs, &mut deletable, &mut protected);

    let mut ret = 0;
    let branches_to_delete = deletable.collect_keys();
    if !branches_to_delete.is_empty() {
        let flags = DELETE_BRANCH_SKIP_UNMERGED | DELETE_BRANCH_NO_HEAD_FALLBACK | flags;
        ret = delete_branches(&branches_to_delete, FILTER_REFS_BRANCHES, flags, head_oid);
    }
    if ret == 0 && flags & DELETE_BRANCH_DRY_RUN == 0 {
        clear_deleted_upstreams(&protected, &deletable);
    }
    ret
}

fn edit_branch_description(branch_name: &[u8]) -> bool {
    let r = the_repository();
    let path = repo_git_path(r, "EDIT_DESCRIPTION");
    let comment = comment_line_str();
    let description = read_branch_desc(branch_name);
    let exists = description.is_some();
    let mut buf = description.unwrap_or_default();
    if !buf.ends_with(b"\n") {
        buf.push(b'\n');
    }
    strbuf::commented_addf(
        &mut buf,
        &comment,
        fmt!(
            _("Please edit the description for the branch\n  {}\nLines starting with '{}' will be stripped.\n"),
            b(branch_name),
            b(&comment)
        ),
    );
    write_file_buf(&path, &buf);
    buf.clear();
    if launch_editor(&path, Some(&mut buf), &[]) != 0 {
        return false;
    }
    strbuf::stripspace(&mut buf, Some(&comment));

    if !buf.is_empty() || exists {
        let name = [b"branch.", branch_name, b".description"].concat();
        repo_config_set(r, &name, (!buf.is_empty()).then(|| strbuf::until_nul(&buf)));
    }
    true
}

fn die_if_upstream_looks_like_remote(new_upstream: &[u8], branch_name: &[u8]) {
    let is_remote = || remote_get(Some(new_upstream)).is_some_and(|remote| remote.is_configured(false));
    if new_upstream.contains(&b'/') || !is_remote() {
        return;
    }
    let remote_ref = [b"refs/remotes/", new_upstream, b"/", branch_name].concat();
    if !get_main_ref_store(the_repository()).ref_exists(&remote_ref) {
        return;
    }

    let code = die_message!("--set-upstream-to takes a single <remote>/<branch> argument");
    advise_if_enabled!(
        Advice::SetUpstreamFailure,
        "Did you mean to use: git branch --set-upstream-to={}/{}?",
        b(new_upstream),
        b(branch_name)
    );
    exit(code);
}

/// The branch that the only argument names, or else the current one.
fn branch_of_args(args: &[Vec<u8>], too_many: impl FnOnce() -> Infallible) -> Option<BranchRef> {
    match args {
        [] => branch_get(None),
        [arg] => {
            let mut buf = Vec::new();
            copy_branchname(the_repository(), &mut buf, arg, INTERPRET_BRANCH_LOCAL);
            branch_get(Some(&buf))
        }
        _ => match too_many() {},
    }
}

pub fn cmd_branch(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    // possible actions
    let (delete, rename, copy) = (Cell::new(0i32), Cell::new(0i32), Cell::new(0i32));
    let (list, unset_upstream) = (Cell::new(false), Cell::new(false));
    let (show_current, edit_description) = (Cell::new(false), Cell::new(false));
    let delete_merged: RefCell<Vec<Vec<u8>>> = RefCell::default();
    let dry_run = Cell::new(false);
    let new_upstream: RefCell<OptString> = RefCell::default();
    // possible options
    let (reflog, quiet, icase) = (Cell::new(false), Cell::new(false), Cell::new(false));
    let (force, recurse_submodules_explicit) = (Cell::new(false), Cell::new(false));
    let track = Cell::new(BranchTrack::Unspecified);
    let filter = RefCell::new(RefFilter::default());
    let (kind, verbose, abbrev) = (Cell::new(FILTER_REFS_BRANCHES), Cell::new(0i32), Cell::new(-1i32));
    let points_at = RefCell::default();
    let sorting_options: RefCell<StringList> = RefCell::default();
    let (format_arg, omit_empty): (RefCell<OptString>, _) = (RefCell::default(), Cell::new(false));
    let use_color = Cell::new(GitColorbool::Unknown);
    let colopts = Cell::new(0u32);

    let options = [
        opt_group("Generic options"),
        opt_verbose(&verbose, "show hash and subject, give twice for upstream branch"),
        opt_quiet(&quiet, "suppress informational messages"),
        opt_callback(
            b't',
            "track",
            "(direct|inherit)",
            "set branch tracking configuration",
            parse_opt_tracking_mode(&track, [BranchTrack::Never, BranchTrack::Explicit, BranchTrack::Inherit]),
        )
        .flags(PARSE_OPT_OPTARG),
        opt_callback(0, "set-upstream", "", "do not use", |_, _, unset| {
            track.set(if unset { BranchTrack::Unspecified } else { BranchTrack::Override });
            0
        })
        .flags(PARSE_OPT_HIDDEN | PARSE_OPT_NOARG),
        opt_string(b'u', "set-upstream-to", &new_upstream, "upstream", "change the upstream info"),
        opt_bool(0, "unset-upstream", &unset_upstream, "unset the upstream info"),
        opt_color(&use_color, "use colored output", parse_color_option),
        opt_set(b'r', "remotes", &kind, "act on remote-tracking branches", FILTER_REFS_REMOTES),
        opt_contains("print only branches that contain the commit", |arg| add_with_commit(&filter, arg)),
        opt_no_contains("print only branches that don't contain the commit", |arg| add_no_commit(&filter, arg)),
        opt_with("print only branches that contain the commit", |arg| add_with_commit(&filter, arg)),
        opt_without("print only branches that don't contain the commit", |arg| add_no_commit(&filter, arg)),
        opt_abbrev(&abbrev, || DEFAULT_ABBREV.get()),
        opt_group("Specific git-branch actions:"),
        opt_set(
            b'a',
            "all",
            &kind,
            "list both remote-tracking and local branches",
            FILTER_REFS_REMOTES | FILTER_REFS_BRANCHES,
        ),
        opt_bit(b'd', "delete", &delete, "delete fully merged branch", 1),
        opt_bit(b'D', "", &delete, "delete branch (even if not merged)", 2),
        opt_bit(b'm', "move", &rename, "move/rename a branch and its reflog", 1),
        opt_bit(b'M', "", &rename, "move/rename a branch, even if target exists", 2),
        opt_bool(0, "omit-empty", &omit_empty, "do not output a newline after empty formatted refs"),
        opt_bit(b'c', "copy", &copy, "copy a branch and its reflog", 1),
        opt_bit(b'C', "", &copy, "copy a branch, even if target exists", 2),
        opt_bool(b'l', "list", &list, "list branch names"),
        opt_bool(0, "show-current", &show_current, "show current branch name"),
        opt_bool(0, "create-reflog", &reflog, "create the branch's reflog"),
        opt_bool(0, "edit-description", &edit_description, "edit the description for the branch"),
        opt_strvec(
            0,
            "delete-merged",
            &delete_merged,
            "pattern",
            "delete merged branches whose upstream matches <pattern> (repeatable)",
        )
        .flags(PARSE_OPT_NONEG),
        opt_bool(0, "dry-run", &dry_run, "with --delete-merged, only print which branches would be deleted"),
        opt_force(&force, "force creation, move/rename, deletion", PARSE_OPT_NOCOMPLETE),
        opt_merged(&filter, "print only branches that are merged"),
        opt_no_merged(&filter, "print only branches that are not merged"),
        opt_callback(
            0,
            "forked",
            "branch",
            "print only branches whose upstream matches <branch> (repeatable)",
            |_, arg, unset| {
                bug_on_opt_neg(unset);
                let arg = arg.unwrap_or_default();
                if !filter.borrow_mut().forked_add(arg) {
                    die!("'{}' is not a valid branch or pattern", b(arg));
                }
                0
            },
        )
        .flags(PARSE_OPT_NONEG),
        opt_column(0, "column", "list branches in columns", |_, arg, unset| {
            let mut value = colopts.get();
            let ret = parseopt_column_callback(&mut value, arg, unset);
            colopts.set(value);
            ret
        }),
        opt_ref_sort(&sorting_options),
        opt_callback(0, "points-at", "object", "print only branches of the object", |_, arg, unset| {
            parse_opt_object_name(&points_at, arg, unset)
        }),
        opt_bool(b'i', "ignore-case", &icase, "sorting and filtering are case insensitive"),
        opt_bool(0, "recurse-submodules", &recurse_submodules_explicit, "recurse through submodules"),
        opt_string(0, "format", &format_arg, "format", "format to use for the output"),
    ];

    setup_ref_filter_porcelain_msg();

    show_usage_with_options_if_asked(&args, BUILTIN_BRANCH_USAGE, &options);

    // Try to set sort keys from config. If config does not set any,
    // fall back on default (refname) sorting.
    let (mut recurse_submodules, mut submodule_propagate_branches) = (false, false);
    let mut colors = BranchColors {
        use_color: GitColorbool::Unknown,
        colors: [
            GIT_COLOR_RESET,
            GIT_COLOR_NORMAL, // PLAIN
            GIT_COLOR_RED,    // REMOTE
            GIT_COLOR_NORMAL, // LOCAL
            GIT_COLOR_GREEN,  // CURRENT
            GIT_COLOR_BLUE,   // UPSTREAM
            GIT_COLOR_CYAN,   // WORKTREE
        ]
        .map(<[u8]>::to_vec),
    };
    repo_config(Some(r), &mut |var, value, kvi| {
        match var {
            b"branch.sort" => {
                let Some(value) = value else { return config_error_nonbool(var) };
                sorting_options.borrow_mut().append(value);
            }
            b"color.branch" => use_color.set(git_config_colorbool(Some(var), value, git_config_bool)),
            b"submodule.recurse" => recurse_submodules = git_config_bool(var, value),
            b"submodule.propagatebranches" => submodule_propagate_branches = git_config_bool(var, value),
            _ if var.starts_with(b"column.") => {
                let mut opts = colopts.get();
                let ret = git_column_config(var, value, Some(b"branch"), &mut opts);
                colopts.set(opts);
                return ret;
            }
            _ => {
                if let Some(slot_name) = var.strip_prefix(b"color.branch.") {
                    let Some(slot) = lookup_config(&COLOR_BRANCH_SLOTS, slot_name) else { return 0 };
                    let Some(value) = value else { return config_error_nonbool(var) };
                    let Some(color) = color_parse(value) else { return -1 };
                    colors.colors[slot] = color;
                    return 0;
                }
                if git_color_config(var, value, git_config_bool) < 0 {
                    return -1;
                }
                return git_default_config(var, value, kvi);
            }
        }
        0
    });
    if sorting_options.borrow().is_empty() {
        sorting_options.borrow_mut().append("refname");
    }

    track.set(r.cfg().branch_track.get());

    let refs = get_main_ref_store(r);
    let Ok(resolved_head) = refs.resolve_ref_unsafe(b"HEAD", 0) else {
        die!("failed to resolve HEAD as a valid ref");
    };
    let head_oid = resolved_head.oid;
    let detached = resolved_head.name == b"HEAD";
    let head = match resolved_head.name.strip_prefix(b"refs/heads/") {
        Some(head) => head,
        None if detached => b"HEAD",
        None => die!("HEAD not found below refs/heads!"),
    };

    parse_options(&mut args, prefix, &options, BUILTIN_BRANCH_USAGE, 0);

    let filter = &mut *filter.borrow_mut();
    filter.points_at = points_at.take();
    filter.detached = detached;
    filter.kind = kind.get();
    filter.verbose = verbose.get();
    let delete_merged = delete_merged.take();
    let new_upstream = new_upstream.take();
    let actions = [
        delete.get() != 0,
        rename.get() != 0,
        copy.get() != 0,
        new_upstream.is_some(),
        show_current.get(),
        edit_description.get(),
        unset_upstream.get(),
        !delete_merged.is_empty(),
    ];
    let actions = actions.iter().filter(|&&action| action).count();
    let listing = list.get()
        || (actions == 0 && args.is_empty())
        || !filter.with_commit.is_empty()
        || !filter.no_commit.is_empty()
        || !filter.reachable_from.is_empty()
        || !filter.unreachable_from.is_empty()
        || !filter.points_at.is_empty()
        || !filter.forked.is_empty();
    let noncreate_actions = actions + usize::from(listing);
    if noncreate_actions > 1 {
        usage_with_options(BUILTIN_BRANCH_USAGE, &options);
    }

    if dry_run.get() && delete_merged.is_empty() {
        die!("--dry-run requires --delete-merged");
    }

    if recurse_submodules_explicit.get() {
        if !submodule_propagate_branches {
            die!("branch with --recurse-submodules can only be used if submodule.propagateBranches is enabled");
        }
        if noncreate_actions != 0 {
            die!("--recurse-submodules can only be used to create branches");
        }
    }
    recurse_submodules = (recurse_submodules || recurse_submodules_explicit.get()) && submodule_propagate_branches;

    filter.abbrev = if abbrev.get() == -1 { DEFAULT_ABBREV.get() } else { abbrev.get() };
    filter.ignore_case = icase.get();

    let mut colopts = colopts.get();
    finalize_colopts(&mut colopts, -1, pager_in_use);
    if filter.verbose != 0 {
        if explicitly_enable_column(colopts) {
            die!("options '{}' and '{}' cannot be used together", "--column", "--verbose");
        }
        colopts = 0;
    }

    let force_factor = if force.get() { 2 } else { 1 };
    let (delete, rename, copy) = (delete.get() * force_factor, rename.get() * force_factor, copy.get() * force_factor);
    let quiet_flag = if quiet.get() { DELETE_BRANCH_QUIET } else { 0 };

    if listing {
        setup_auto_pager("branch", true);
    }

    if delete != 0 {
        if args.is_empty() {
            die!("branch name required");
        }
        let force = if delete > 1 { DELETE_BRANCH_FORCE } else { 0 };
        return delete_branches(&args, filter.kind, force | quiet_flag, &head_oid);
    } else if !delete_merged.is_empty() {
        let dry_run = if dry_run.get() { DELETE_BRANCH_DRY_RUN } else { 0 };
        return delete_merged_branches(&delete_merged, args, quiet_flag | dry_run, &head_oid);
    } else if show_current.get() {
        print_current_branch_name();
    } else if listing {
        // git branch --list also shows HEAD when it is detached
        if filter.kind & FILTER_REFS_BRANCHES != 0 && filter.detached {
            filter.kind |= FILTER_REFS_DETACHED_HEAD;
        }
        filter.name_patterns = args;
        // If no sorting parameter is given then we default to sorting
        // by 'refname'. This would give us an alphabetically sorted
        // array with the 'HEAD' ref at the beginning followed by
        // local branches 'refs/heads/...' and finally remote-tracking
        // branches 'refs/remotes/...'.
        let mut sorting = ref_sorting_options(&sorting_options.borrow());
        ref_sorting_set_sort_flags_all(&mut sorting, REF_SORTING_ICASE, icase.get());
        ref_sorting_set_sort_flags_all(&mut sorting, REF_SORTING_DETACHED_HEAD_FIRST, true);
        colors.use_color = use_color.get();
        let format = RefFormat { omit_empty: omit_empty.get(), ..RefFormat::default() };
        print_ref_list(filter, &sorting, format_arg.take(), format, &colors, colopts);
    } else if edit_description.get() {
        let mut buf = Vec::new();
        let branch_name = match &args[..] {
            [] if filter.detached => die!("cannot give description to detached HEAD"),
            [] => head,
            [arg] => {
                copy_branchname(r, &mut buf, arg, INTERPRET_BRANCH_LOCAL);
                &buf
            }
            _ => die!("cannot edit description of more than one branch"),
        };

        let branch_ref = [b"refs/heads/", branch_name].concat();
        if !refs.ref_exists(&branch_ref) {
            if args.is_empty() || branch_checked_out(&branch_ref).is_some() {
                error!("no commit on branch '{}' yet", b(branch_name));
            } else {
                error!("no branch named '{}'", b(branch_name));
            }
            return 1;
        }
        return i32::from(!edit_branch_description(branch_name));
    } else if copy != 0 || rename != 0 {
        let is_copy = copy != 0;
        let force = copy + rename > 1;
        match &args[..] {
            [] => die!("branch name required"),
            [_] if filter.detached => {
                if is_copy {
                    die!("cannot copy the current branch while not on any");
                }
                die!("cannot rename the current branch while not on any");
            }
            [new] => copy_or_rename_branch(head, new, is_copy, force),
            [old, new] => copy_or_rename_branch(old, new, is_copy, force),
            _ if is_copy => die!("too many branches for a copy operation"),
            _ => die!("too many arguments for a rename operation"),
        }
    } else if let Some(new_upstream) = new_upstream {
        let Some(branch) = branch_of_args(&args, || die!("too many arguments to set new upstream")) else {
            match args.first() {
                Some(name) if name != b"HEAD" => die!("no such branch '{}'", b(name)),
                _ => {
                    die!("could not set upstream of HEAD to {} when it does not point to any branch", b(&new_upstream))
                }
            }
        };

        if !refs.ref_exists(branch.refname) {
            if args.is_empty() || branch_checked_out(branch.refname).is_some() {
                die!("no commit on branch '{}' yet", b(branch.name));
            }
            // Check the advice up front to avoid the ref
            // lookups when the hint is off. The helper still
            // calls advise_if_enabled() so the hint carries the
            // standard "disable this message" instructions.
            if advice_enabled(Advice::SetUpstreamFailure) {
                die_if_upstream_looks_like_remote(&new_upstream, &args[0]);
            }
            die!("branch '{}' does not exist", b(branch.name));
        }

        if dwim_and_setup_tracking(r, branch.name, &new_upstream, BranchTrack::Override, quiet.get()) != 0 {
            return 1;
        }
    } else if unset_upstream.get() {
        let Some(branch) = branch_of_args(&args, || die!("too many arguments to unset upstream")) else {
            match args.first() {
                Some(name) if name != b"HEAD" => die!("no such branch '{}'", b(name)),
                _ => die!("could not unset upstream of HEAD when it does not point to any branch"),
            }
        };
        if !branch_has_merge_config(Some(branch)) {
            die!("branch '{}' has no upstream information", b(branch.name));
        }
        for key in [&b".remote"[..], b".merge"] {
            repo_config_set_multivar(r, &[b"branch.", branch.name, key].concat(), None, ValuePattern::Any, true);
        }
    } else if noncreate_actions == 0 && (1..=2).contains(&args.len()) {
        let branch_name = &args[0];
        let start_name = args.get(1).map_or(head, |arg| arg);
        if filter.kind != FILTER_REFS_BRANCHES {
            die!(
                "the -a, and -r, options to 'git branch' do not take a branch name.\n\
                 Did you mean to use: -a|-r --list <pattern>?"
            );
        }
        if track.get() == BranchTrack::Override {
            die!(
                "the '--set-upstream' option is no longer supported. Please use '--track' or '--set-upstream-to' instead"
            );
        }

        let create = CreateBranch {
            force: force.get(),
            clobber_head_ok: false,
            reflog: reflog.get(),
            quiet: quiet.get(),
            track: track.get(),
            dry_run: false,
        };
        if recurse_submodules {
            create_branches_recursively(r, branch_name, start_name, None, &create);
        } else if create_branch(r, branch_name, start_name, &create) != 0 {
            return 1;
        }
    } else {
        usage_with_options(BUILTIN_BRANCH_USAGE, &options);
    }
    0
}
