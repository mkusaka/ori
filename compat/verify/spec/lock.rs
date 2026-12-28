//! M01, for S01, S02 and S03 of docs/verification.md: a lock file, and a file that is replaced by it. Run by run.py.
//!
//! The protocol is that of lockfile.c and tempfile.c: create `<target>.lock` with `O_EXCL`, write the new contents into it, close it, and
//! rename it to the target, or remove it. The index, `packed-refs`, loose references, `config` and `tables.list` are replaced in this way.
//!
//! What it guarantees:
//!
//! * At most one process holds the lock, also if processes stop at any point.
//! * The target changes by `commit` only. At every moment it does not exist as before the first commit, or has the complete contents of
//!   the last one. A lock file is all that remains of a process that was stopped.
//! * After the machine stopped, the target has the complete contents of the last commit or of one before it, **if the lock file was
//!   synchronized before the rename**.
//!
//! What it does not:
//!
//! * `core.fsync` decides about the synchronization. For the index and references it has to have `index` and `reference`, which its
//!   default does not have. Without them the target can have anything after the machine stopped. (`synchronized` is false
//!   then, and `torn` says that it happened.) Other files that are replaced by a lock file, such as `config`, are never synchronized.
//! * The commit is not durable when it returns: the directory is not synchronized, see A1 in fs.rs.
//! * The lock of a stopped process stays until a person removes it. If it is removed while its owner still lives, nothing holds.
//!
//! Assumption **A2**: a process removes or renames the lock file only while it holds the lock. Signals are not part of the model, see S14.

#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

mod fs;
use fs::Fs;

verus! {

pub enum Name {
    Target,
    Lock,
}

pub enum Contents {
    /// Anything that is not complete.
    Part,
    Whole(int),
}

/// Who holds the lock; whoever is not in the map does not.
pub struct Holder {
    pub file: int,
    pub open: bool,
}

/// The value of the target in one state of the directory: `None` if there is no target.
pub open spec fn target_is(dir: Map<Name, int>, data: Map<int, Contents>, value: Option<int>) -> bool {
    match value {
        None => !dir.dom().contains(Name::Target),
        Some(v) => dir.dom().contains(Name::Target) && data.dom().contains(dir[Name::Target]) && data[dir[Name::Target]] == Contents::Whole(v),
    }
}

state_machine!{ Locking {
    fields {
        pub fs: Fs<Name, Contents>,
        pub holders: Map<int, Holder>,
        /// The value of the last commit.
        pub value: Option<int>,
        /// `values[k]` is the value of the target in the state `fs.dirs[k]`.
        pub values: Seq<Option<int>>,
        pub synchronized: bool,
        pub torn: bool,
    }

    init!{ start(synchronized: bool) {
        init fs = Fs::empty();
        init holders = Map::empty();
        init value = None;
        init values = Seq::empty().push(None);
        init synchronized = synchronized;
        init torn = false;
    } }

    /// `hold_lock_file_for_update()` that succeeds.
    transition!{ hold(p: int, file: int) {
        require(pre.fs.can_create(Name::Lock, file));
        update fs = pre.fs.create(Name::Lock, file, Contents::Part);
        update holders = pre.holders.insert(p, Holder { file, open: true });
        update values = pre.values.push(pre.value);
    } }

    transition!{ write(p: int, contents: Contents) {
        require(pre.holders.dom().contains(p) && pre.holders[p].open);
        update fs = pre.fs.write(pre.holders[p].file, contents);
    } }

    transition!{ fsync(p: int) {
        require(pre.holders.dom().contains(p) && pre.holders[p].open);
        update fs = pre.fs.fsync(pre.holders[p].file);
    } }

    transition!{ close(p: int) {
        require(pre.holders.dom().contains(p) && pre.holders[p].open);
        update holders = pre.holders.insert(p, Holder { open: false, ..pre.holders[p] });
    } }

    /// `reopen_lock_file()`, which empties the file.
    transition!{ reopen(p: int) {
        require(pre.holders.dom().contains(p) && !pre.holders[p].open);
        update fs = pre.fs.write(pre.holders[p].file, Contents::Part);
        update holders = pre.holders.insert(p, Holder { open: true, ..pre.holders[p] });
    } }

    /// `commit_lock_file()`, which closes the file if it is open. The caller has written everything.
    transition!{ commit(p: int, v: int) {
        require(pre.holders.dom().contains(p));
        let file = pre.holders[p].file;
        require(pre.fs.data[file] == Contents::Whole(v));
        require(pre.synchronized ==> pre.fs.synced.contains(file));
        update fs = pre.fs.rename(Name::Lock, Name::Target);
        update holders = pre.holders.remove(p);
        update value = Some(v);
        update values = pre.values.push(Some(v));
        update torn = false;
    } }

    /// `rollback_lock_file()`, or the end of the process with its handlers.
    transition!{ rollback(p: int) {
        require(pre.holders.dom().contains(p));
        update fs = pre.fs.unlink(Name::Lock);
        update holders = pre.holders.remove(p);
        update values = pre.values.push(pre.value);
        assert(!pre.fs.unlink(Name::Lock).has(Name::Lock));
    } }

    /// A process that ends without its handlers.
    transition!{ stop(p: int) {
        update holders = pre.holders.remove(p);
    } }

    /// A person removes the lock of a process that is gone.
    transition!{ clear_up() {
        require(pre.holders.dom() =~= Set::empty());
        update fs = pre.fs.unlink(Name::Lock);
        update values = pre.values.push(pre.value);
    } }

    transition!{ crash(k: int, data: Map<int, Contents>) {
        require(pre.fs.can_find(k, data));
        update fs = pre.fs.after_crash(k, data);
        update holders = Map::empty();
        update value = pre.values[k];
        update values = Seq::empty().push(pre.values[k]);
        update torn = !pre.synchronized;
    } }

    /// S02.
    #[invariant]
    pub open spec fn one_holder(&self) -> bool {
        forall|p: int, q: int| self.holders.dom().contains(p) && self.holders.dom().contains(q) ==> p == q
    }

    #[invariant]
    pub open spec fn holder_has_the_file(&self) -> bool {
        forall|p: int| #[trigger] self.holders.dom().contains(p) ==> {
            &&& self.fs.has(Name::Lock)
            &&& self.fs.file(Name::Lock) == self.holders[p].file
            &&& self.fs.data.dom().contains(self.holders[p].file)
        }
    }

    /// S01 and S03 while the machine runs, and as long as it was not stopped before something was synchronized.
    #[invariant]
    pub open spec fn target_is_complete(&self) -> bool {
        !self.torn ==> target_is(self.fs.now(), self.fs.data, self.value)
    }

    /// S03: whatever state the disk is found in.
    #[invariant]
    pub open spec fn target_was_complete(&self) -> bool {
        self.synchronized ==> !self.torn && forall|k: int| 0 <= k < self.fs.dirs.len() ==> {
            &&& target_is(#[trigger] self.fs.dirs[k], self.fs.data, self.values[k])
            &&& self.values[k].is_some() ==> self.fs.synced.contains(self.fs.dirs[k][Name::Target])
        }
    }

    /// Whatever was the target once is not written any more.
    #[invariant]
    pub open spec fn targets_stay(&self) -> bool {
        &&& self.fs.dirs.len() == self.values.len()
        &&& self.fs.dirs.len() > 0
        &&& self.values.last() == self.value
        &&& forall|k: int, n: Name| 0 <= k < self.fs.dirs.len() && #[trigger] self.fs.dirs[k].dom().contains(n)
            ==> self.fs.data.dom().contains(self.fs.dirs[k][n])
        &&& forall|k: int, p: int| 0 <= k < self.fs.dirs.len() && self.holders.dom().contains(p) && (#[trigger] self.fs.dirs[k]).dom().contains(Name::Target)
            ==> self.fs.dirs[k][Name::Target] != (#[trigger] self.holders[p]).file
        &&& forall|k: int| 0 <= k < self.fs.dirs.len() && (#[trigger] self.fs.dirs[k]).dom().contains(Name::Target) && self.fs.dirs[k].dom().contains(Name::Lock)
            ==> self.fs.dirs[k][Name::Target] != self.fs.dirs[k][Name::Lock]
    }

    #[inductive(start)] fn start_holds(post: Self, synchronized: bool) { }
    #[inductive(hold)] fn hold_holds(pre: Self, post: Self, p: int, file: int) { }
    #[inductive(write)] fn write_holds(pre: Self, post: Self, p: int, contents: Contents) { }
    #[inductive(fsync)] fn fsync_holds(pre: Self, post: Self, p: int) { }
    #[inductive(close)] fn close_holds(pre: Self, post: Self, p: int) { }
    #[inductive(reopen)] fn reopen_holds(pre: Self, post: Self, p: int) { }
    #[inductive(commit)] fn commit_holds(pre: Self, post: Self, p: int, v: int) { }
    #[inductive(rollback)] fn rollback_holds(pre: Self, post: Self, p: int) { }
    #[inductive(stop)] fn stop_holds(pre: Self, post: Self, p: int) { }
    #[inductive(clear_up)] fn clear_up_holds(pre: Self, post: Self) { }
    #[inductive(crash)] fn crash_holds(pre: Self, post: Self, k: int, data: Map<int, Contents>) { }
}}

}
