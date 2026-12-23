//! Expiry of reflogs. Ported from reflog.c.

use crate::alloc::CommitRef;
use crate::commit::*;
use crate::config::{KeyValueInfo, git_config_expiry_date, parse_config_key};
use crate::date::approxidate;
use crate::environment::git_default_config;
use crate::hash::ObjectId;
use crate::object::s_isdir;
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use crate::parse::strtoumax;
use crate::refs::*;
use crate::repository::Repository;
use crate::tree::lookup_tree;
use crate::tree_walk::TreeDesc;
use crate::usage::b;
use crate::wildmatch::wildmatch;
use std::cell::Cell;

pub const REFLOG_EXPIRE_TOTAL: u32 = 1 << 0;
pub const REFLOG_EXPIRE_UNREACH: u32 = 1 << 1;

#[derive(Clone, Debug)]
pub struct ReflogExpireEntryOption {
    pub pattern: Vec<u8>,
    pub expire_total: u64,
    pub expire_unreachable: u64,
}

#[derive(Clone, Default, Debug)]
pub struct ReflogExpireOptions {
    pub entries: Vec<ReflogExpireEntryOption>,
    pub stalefix: bool,
    /// Which of `REFLOG_EXPIRE_*` were given explicitly.
    pub explicit_expiry: u32,
    pub default_expire_total: u64,
    pub expire_total: u64,
    pub default_expire_unreachable: u64,
    pub expire_unreachable: u64,
    pub recno: i32,
}

impl ReflogExpireOptions {
    pub fn new(now: u64) -> ReflogExpireOptions {
        ReflogExpireOptions {
            default_expire_total: now.wrapping_sub(90 * 24 * 3600),
            default_expire_unreachable: now.wrapping_sub(30 * 24 * 3600),
            ..Default::default()
        }
    }

    fn find_cfg_ent(&mut self, pattern: &[u8]) -> &mut ReflogExpireEntryOption {
        let idx = self.entries.iter().position(|ent| ent.pattern == pattern).unwrap_or_else(|| {
            let pattern = pattern.to_vec();
            self.entries.push(ReflogExpireEntryOption { pattern, expire_total: 0, expire_unreachable: 0 });
            self.entries.len() - 1
        });
        &mut self.entries[idx]
    }

    /// `reflog_expire_config()`: parses the configuration of the expiry; for
    /// `repo_config()`.
    pub fn config(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        let (pattern, slot) = match parse_config_key(var, b"gc") {
            Some((pattern, b"reflogexpire")) => (pattern, REFLOG_EXPIRE_TOTAL),
            Some((pattern, b"reflogexpireunreachable")) => (pattern, REFLOG_EXPIRE_UNREACH),
            _ => return git_default_config(var, value, kvi),
        };
        let mut expire = 0;
        if git_config_expiry_date(&mut expire, var, value) != 0 {
            return -1;
        }
        *match (pattern, slot) {
            (None, REFLOG_EXPIRE_TOTAL) => &mut self.default_expire_total,
            (None, _) => &mut self.default_expire_unreachable,
            (Some(pattern), REFLOG_EXPIRE_TOTAL) => &mut self.find_cfg_ent(pattern).expire_total,
            (Some(pattern), _) => &mut self.find_cfg_ent(pattern).expire_unreachable,
        } = expire;
        0
    }

    /// `reflog_expire_options_set_refname()`: applies any per-reference expiry
    /// configuration that may exist.
    pub fn set_refname(&mut self, ref_: &[u8]) {
        let (total, unreachable) = match self.entries.iter().find(|ent| wildmatch(&ent.pattern, ref_, 0)) {
            Some(ent) => (ent.expire_total, ent.expire_unreachable),
            // If unconfigured, make stash never expire.
            None if ref_ == b"refs/stash" => (0, 0),
            None => (self.default_expire_total, self.default_expire_unreachable),
        };
        if self.explicit_expiry & REFLOG_EXPIRE_TOTAL == 0 {
            self.expire_total = total;
        }
        if self.explicit_expiry & REFLOG_EXPIRE_UNREACH == 0 {
            self.expire_unreachable = unreachable;
        }
    }

    /// `count_reflog_ent()`
    fn count_reflog_ent(&mut self, ent: &ReflogEnt<'_>) {
        if self.expire_total == 0 || ent.timestamp < self.expire_total {
            self.recno += 1;
        }
    }
}

/// `SEEN` of revision.h
const SEEN: u32 = 1 << 0;
const INCOMPLETE: u32 = 1 << 10;
const STUDYING: u32 = 1 << 11;
const REACHABLE: u32 = 1 << 12;

fn tree_is_complete(r: &'static Repository, oid: &ObjectId) -> bool {
    let Some(tree) = lookup_tree(r, oid) else { return false };
    if tree.object.has(SEEN) {
        return true;
    }
    if tree.object.has(INCOMPLETE) {
        return false;
    }
    let buffer = tree.buffer().or_else(|| r.objects().read_object(oid).map(|(_, data)| data.into()));
    let Some(buffer) = buffer else {
        tree.object.set_flags(INCOMPLETE);
        return false;
    };
    let mut desc = TreeDesc::new(oid.algo(), &buffer);
    let mut complete = true;
    while let Some(entry) = desc.next_entry() {
        let flags = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;
        if !r.objects().has_object(&entry.oid, flags) || s_isdir(entry.mode) && !tree_is_complete(r, &entry.oid) {
            tree.object.set_flags(INCOMPLETE);
            complete = false;
        }
    }
    tree.free_buffer();
    if complete {
        tree.object.set_flags(SEEN);
    }
    complete
}

fn commit_is_complete(r: &'static Repository, commit: CommitRef) -> bool {
    // Early return.
    if commit.object.has(SEEN) {
        return true;
    }
    if commit.object.has(INCOMPLETE) {
        return false;
    }
    // Find all commits that are reachable and are not marked as SEEN. Then
    // make sure the trees and blobs contained are complete. After that, mark
    // these commits also as SEEN. If some of the objects that are needed to
    // complete this commit are missing, mark this commit as INCOMPLETE.
    let mut is_incomplete = false;
    let mut study = vec![commit];
    let mut found = vec![commit];
    commit.object.set_flags(STUDYING);
    while let Some(c) = study.pop() {
        if !c.object.parsed() && r.parse_object(&c.object.oid).is_none() {
            c.object.set_flags(INCOMPLETE);
        }
        if c.object.has(INCOMPLETE) {
            is_incomplete = true;
            break;
        }
        if c.object.has(SEEN) {
            continue;
        }
        for p in list_iter(c.parents()).filter(|p| !p.object.has(STUDYING)) {
            p.object.set_flags(STUDYING);
            study.push(p);
            found.push(p);
        }
    }
    if !is_incomplete {
        // Make sure all commits in "found" have all the necessary objects.
        for c in &found {
            if !c.tree_oid(r).is_some_and(|oid| tree_is_complete(r, &oid)) {
                is_incomplete = true;
                c.object.set_flags(INCOMPLETE);
            }
        }
    }
    // Clear flags from the objects we traversed.
    for c in &found {
        c.object.clear_flags(STUDYING);
        if !is_incomplete {
            // We have (1) traversed the ancestry chain from the "commit" until
            // we reach SEEN commits (which are known to be complete), and (2)
            // made sure that the commits encountered during the above traversal
            // refer to trees that are complete. Which means that we know *all*
            // the commits we have seen during this process are complete.
            c.object.set_flags(SEEN);
        }
    }
    if is_incomplete {
        commit.object.set_flags(INCOMPLETE);
    }
    !is_incomplete
}

/// Whether to keep the entry, and the commit if there is one.
fn keep_entry(r: &'static Repository, oid: &ObjectId) -> Option<Option<CommitRef>> {
    if oid.is_null() {
        return Some(None);
    }
    let commit = lookup_commit_reference_gently(r, oid, true)?;
    // Make sure everything in this commit exists.
    //
    // We have walked all the objects reachable from the refs and cache
    // earlier. The commits reachable by this commit must meet SEEN commits --
    // and then we should mark them as SEEN as well.
    commit_is_complete(r, commit).then_some(Some(commit))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnreachableExpireKind {
    Normal,
    Always,
    Head,
}

/// `struct expire_reflog_policy_cb`
pub struct ExpireReflogPolicy {
    repo: &'static Repository,
    unreachable_expire_kind: UnreachableExpireKind,
    mark_list: Cell<CommitList>,
    mark_limit: u64,
    pub opts: ReflogExpireOptions,
    tip_commit: Option<CommitRef>,
    tips: Vec<CommitRef>,
    dry_run: bool,
    verbose: bool,
}

impl ExpireReflogPolicy {
    pub fn new(
        repo: &'static Repository,
        opts: ReflogExpireOptions,
        dry_run: bool,
        verbose: bool,
    ) -> ExpireReflogPolicy {
        ExpireReflogPolicy {
            repo,
            unreachable_expire_kind: UnreachableExpireKind::Normal,
            mark_list: Cell::new(None),
            mark_limit: 0,
            opts,
            tip_commit: None,
            tips: Vec::new(),
            dry_run,
            verbose,
        }
    }

    /// Starting from the commits in the mark list, marks commits that are
    /// reachable from them. Stops the traversal at commits older than the limit
    /// and queues them back, so that the caller can call us again to restart
    /// the traversal with a longer one.
    fn mark_reachable(&self) {
        let leftover = Cell::new(None);
        for commit in list_iter(self.mark_list.get()) {
            commit.object.clear_flags(REACHABLE);
        }
        while let Some(commit) = pop_commit(&self.mark_list) {
            if commit.object.has(REACHABLE) || commit.parse(self.repo) != 0 {
                continue;
            }
            commit.object.set_flags(REACHABLE);
            if commit.date() < self.mark_limit {
                list_insert(commit, &leftover);
                continue;
            }
            for parent in list_iter(commit.parents()).filter(|p| !p.object.has(REACHABLE)) {
                list_insert(parent, &self.mark_list);
            }
        }
        self.mark_list.set(leftover.get());
    }

    fn is_unreachable(&mut self, commit: Option<CommitRef>, oid: &ObjectId) -> bool {
        // We may or may not have the commit yet - if not, look it up.
        let commit =
            commit.or_else(|| if oid.is_null() { None } else { lookup_commit_reference_gently(self.repo, oid, true) });
        // Not a commit -- keep it.
        let Some(commit) = commit else { return false };
        // Reachable from the current ref? Don't prune.
        if commit.object.has(REACHABLE) {
            return false;
        }
        if self.mark_list.get().is_some() && self.mark_limit != 0 {
            self.mark_limit = 0; // dig down to the root
            self.mark_reachable();
        }
        !commit.object.has(REACHABLE)
    }

    /// `should_expire_reflog_ent()`
    pub fn should_expire(&mut self, ent: &ReflogEnt<'_>) -> bool {
        if ent.timestamp < self.opts.expire_total {
            return true;
        }
        let (mut old_commit, mut new_commit) = (None, None);
        if self.opts.stalefix {
            let Some(commit) = keep_entry(self.repo, &ent.old_oid) else { return true };
            old_commit = commit;
            let Some(commit) = keep_entry(self.repo, &ent.new_oid) else { return true };
            new_commit = commit;
        }
        if ent.timestamp < self.opts.expire_unreachable
            && (self.unreachable_expire_kind == UnreachableExpireKind::Always
                || self.is_unreachable(old_commit, &ent.old_oid)
                || self.is_unreachable(new_commit, &ent.new_oid))
        {
            return true;
        }
        if self.opts.recno != 0 {
            self.opts.recno -= 1;
            return self.opts.recno == 0;
        }
        false
    }
}

fn is_head(refname: &[u8]) -> bool {
    parse_worktree_ref(refname).2 == b"HEAD"
}

impl ReflogExpiryPolicy for ExpireReflogPolicy {
    fn prepare(&mut self, refname: &[u8], oid: &ObjectId) {
        let mut commit = None;
        self.unreachable_expire_kind = if self.opts.expire_unreachable == 0 || is_head(refname) {
            UnreachableExpireKind::Head
        } else {
            commit = lookup_commit_reference_gently(self.repo, oid, true).filter(|c| !c.object.oid.is_null());
            if commit.is_some() { UnreachableExpireKind::Normal } else { UnreachableExpireKind::Always }
        };
        if self.opts.expire_unreachable <= self.opts.expire_total {
            self.unreachable_expire_kind = UnreachableExpireKind::Always;
        }
        match (self.unreachable_expire_kind, commit) {
            (UnreachableExpireKind::Always, _) => return,
            (UnreachableExpireKind::Normal, Some(commit)) => {
                list_insert(commit, &self.mark_list);
                // For cleanup() below.
                self.tip_commit = Some(commit);
            }
            _ => {
                get_main_ref_store(self.repo).for_each_ref(&mut |ref_| {
                    if ref_.flags & REF_ISSYMREF == 0 {
                        self.tips.extend(lookup_commit_reference_gently(self.repo, &ref_.oid, true));
                    }
                    0
                });
                for tip in self.tips.iter().rev() {
                    list_insert(*tip, &self.mark_list);
                }
            }
        }
        self.mark_limit = self.opts.expire_total;
        self.mark_reachable();
    }

    fn should_prune(&mut self, ent: &ReflogEnt<'_>) -> bool {
        let expire = self.should_expire(ent);
        if self.verbose {
            let action = match (expire, self.dry_run) {
                (false, _) => "keep",
                (true, true) => "would prune",
                (true, false) => "prune",
            };
            printf!("{} {}", action, b(ent.msg));
        }
        expire
    }

    fn cleanup(&mut self) {
        if self.unreachable_expire_kind == UnreachableExpireKind::Always {
            return;
        }
        for commit in self.tips.drain(..).chain(self.tip_commit.take()).chain(list_iter(self.mark_list.get())) {
            clear_commit_marks(commit, REACHABLE);
        }
        list_free(self.mark_list.take());
    }
}

/// Deletes the entries that `rev`, like `HEAD@{1}`, stands for; `flags` are
/// `EXPIRE_REFLOGS_*`.
pub fn reflog_delete(repo: &'static Repository, rev: &[u8], flags: u32, verbose: bool) -> i32 {
    let Some(spec) = rev.windows(2).position(|w| w == b"@{") else {
        return error!("not a reflog: {}", b(rev));
    };
    let (_, Some((_, ref_))) = repo_dwim_log(repo, &rev[..spec]) else {
        return error!("no reflog for '{}'", b(rev));
    };
    let mut opts = ReflogExpireOptions::default();
    let spec = &rev[spec + 2..];
    let (recno, len) = strtoumax(spec, 10);
    if spec.get(len) == Some(&b'}') {
        opts.recno = (recno as i32).wrapping_neg();
    } else {
        opts.expire_total = approxidate(spec);
    }
    let refs = get_main_ref_store(repo);
    refs.for_each_reflog_ent(&ref_, &mut |ent| {
        opts.count_reflog_ent(ent);
        0
    });
    opts.expire_total = 0;
    let mut policy = ExpireReflogPolicy::new(repo, opts, flags & EXPIRE_REFLOGS_DRY_RUN != 0, verbose);
    refs.reflog_expire(&ref_, flags, &mut policy)
}
