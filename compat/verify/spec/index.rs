//! M02, for S04 of docs/verification.md: the index with a shared index (`core.splitIndex`). Run by run.py.
//!
//! The protocol is that of `write_locked_index()` in read-cache.c. With the lock of the index held, a new shared index is written to a
//! temporary file and renamed to `sharedindex.<hash>`; shared indexes that nobody has used for a time (`splitIndex.sharedIndexExpire`,
//! two weeks) are removed; then the index that names the new one is committed. Reading an index makes its shared index new again.
//!
//! What it guarantees: at every moment, and in whatever state the disk is found, the shared index that the index names exists and is
//! complete.
//!
//! What it does not:
//!
//! * All this is for the index of the repository. Other index files (`GIT_INDEX_FILE`) can name shared indexes of the same directory, and
//!   lose them if they are not read for the time of `splitIndex.sharedIndexExpire`.
//! * After the machine stopped it needs `index` in `core.fsync`, which is not the default.
//!
//! Assumption **A3**: the time of `splitIndex.sharedIndexExpire` is longer than one command takes.
//!
//! That one process at most is in here, and that a commit is one step, is M01.

#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

mod fs;
use fs::Fs;

verus! {

pub enum Name {
    Index,
    Lock,
    /// A temporary file; the number stands for its random name.
    Temporary(int),
    /// By its hash.
    Shared(int),
}

pub enum Contents {
    Part,
    /// An index and the shared index that it names.
    Index(Option<int>),
    /// A shared index, whose hash follows from its contents.
    Shared(int),
}

pub enum Stage {
    /// The lock is held, and the index was read.
    Read,
    /// The new shared index is written to this file.
    Writing(int),
    /// There is a new shared index of this hash.
    Named(int),
}

pub struct Writer {
    pub lock: int,
    pub stage: Stage,
    pub alive: bool,
}

/// The index in one state of the directory is complete, and so is the shared index that it names.
pub open spec fn is_sound(dir: Map<Name, int>, data: Map<int, Contents>, synced: Set<int>, needed: bool) -> bool {
    dir.dom().contains(Name::Index) ==> {
        let file = dir[Name::Index];
        &&& needed ==> synced.contains(file)
        &&& data[file] is Index
        &&& data[file]->Index_0.is_some() ==> {
            let hash = data[file]->Index_0.unwrap();
            &&& dir.dom().contains(Name::Shared(hash))
            &&& data[dir[Name::Shared(hash)]] == Contents::Shared(hash)
            &&& needed ==> synced.contains(dir[Name::Shared(hash)])
        }
    }
}

/// The hash that the index names now.
pub open spec fn base(fs: Fs<Name, Contents>) -> Option<int> {
    if fs.has(Name::Index) { fs.read(Name::Index)->Index_0 } else { None }
}

state_machine!{ SplitIndex {
    fields {
        pub fs: Fs<Name, Contents>,
        pub writer: Option<Writer>,
        /// The shared indexes that were used lately, by their time of modification.
        pub new: Set<int>,
        /// `core.fsync` has `index`.
        pub synchronized: bool,
        pub torn: bool,
    }

    init!{ start(synchronized: bool) {
        init fs = Fs::empty();
        init writer = None;
        init new = Set::empty();
        init synchronized = synchronized;
        init torn = false;
    } }

    /// Any command that writes the index: it takes the lock and has read the index, if there is one.
    transition!{ hold(file: int) {
        require(pre.writer.is_none() && pre.fs.can_create(Name::Lock, file));
        update fs = pre.fs.create(Name::Lock, file, Contents::Part);
        update writer = Some(Writer { lock: file, stage: Stage::Read, alive: true });
        update new = if base(pre.fs).is_some() { pre.new.insert(base(pre.fs).unwrap()) } else { pre.new };
    } }

    transition!{ create_shared(file: int) {
        require(pre.writer.is_some() && pre.writer.unwrap().alive && pre.writer.unwrap().stage is Read);
        require(pre.fs.can_create(Name::Temporary(file), file));
        update fs = pre.fs.create(Name::Temporary(file), file, Contents::Part);
        update writer = Some(Writer { stage: Stage::Writing(file), ..pre.writer.unwrap() });
    } }

    transition!{ write_shared(contents: Contents) {
        require(pre.writer.is_some() && pre.writer.unwrap().alive && pre.writer.unwrap().stage is Writing);
        update fs = pre.fs.write(pre.writer.unwrap().stage->Writing_0, contents);
    } }

    transition!{ fsync_shared() {
        require(pre.writer.is_some() && pre.writer.unwrap().alive && pre.writer.unwrap().stage is Writing);
        update fs = pre.fs.fsync(pre.writer.unwrap().stage->Writing_0);
    } }

    /// `rename_tempfile()`. There may be a shared index with this hash already.
    transition!{ name_shared(hash: int) {
        require(pre.writer.is_some() && pre.writer.unwrap().alive && pre.writer.unwrap().stage is Writing);
        let file = pre.writer.unwrap().stage->Writing_0;
        require(pre.fs.data[file] == Contents::Shared(hash));
        require(pre.synchronized ==> pre.fs.synced.contains(file));
        update fs = pre.fs.rename(Name::Temporary(file), Name::Shared(hash));
        update writer = Some(Writer { stage: Stage::Named(hash), ..pre.writer.unwrap() });
        update new = pre.new.insert(hash);
    } }

    /// One step of `clean_shared_index_files()`.
    transition!{ clean(hash: int) {
        require(pre.writer.is_some() && pre.writer.unwrap().alive && pre.writer.unwrap().stage is Named);
        require(!pre.new.contains(hash));
        update fs = pre.fs.unlink(Name::Shared(hash));
    } }

    /// The index itself, which names the new shared index, the one that was there before, or none.
    transition!{ write(shared: Option<int>) {
        require(pre.writer.is_some() && pre.writer.unwrap().alive);
        require(shared.is_none() || shared == base(pre.fs) || pre.writer.unwrap().stage == Stage::Named(shared.unwrap()));
        update fs = pre.fs.write(pre.writer.unwrap().lock, Contents::Index(shared));
    } }

    transition!{ fsync() {
        require(pre.writer.is_some() && pre.writer.unwrap().alive);
        update fs = pre.fs.fsync(pre.writer.unwrap().lock);
    } }

    transition!{ commit() {
        require(pre.writer.is_some() && pre.writer.unwrap().alive);
        let file = pre.writer.unwrap().lock;
        require(pre.fs.data[file] is Index);
        require(pre.synchronized ==> pre.fs.synced.contains(file));
        update fs = pre.fs.rename(Name::Lock, Name::Index);
        update writer = None;
    } }

    /// With the temporary file, if there is one.
    transition!{ rollback() {
        require(pre.writer.is_some());
        update fs = pre.fs.unlink(Name::Lock);
        update writer = None;
    } }

    transition!{ remove_temporary(file: int) {
        require(pre.writer.is_none() || pre.writer.unwrap().stage != Stage::Writing(file));
        update fs = pre.fs.unlink(Name::Temporary(file));
    } }

    transition!{ stop() {
        require(pre.writer.is_some());
        update writer = Some(Writer { alive: false, ..pre.writer.unwrap() });
    } }

    /// A3: this much time does not pass while a command runs.
    transition!{ time_passes() {
        require(pre.writer.is_none() || !pre.writer.unwrap().alive);
        update new = Set::empty();
    } }

    transition!{ crash(k: int, data: Map<int, Contents>) {
        require(pre.fs.can_find(k, data));
        update fs = pre.fs.after_crash(k, data);
        update writer = None;
        update new = Set::empty();
        update torn = !pre.synchronized;
    } }

    /// S04 while the machine runs.
    #[invariant]
    pub open spec fn index_is_sound(&self) -> bool {
        !self.torn ==> is_sound(self.fs.now(), self.fs.data, self.fs.synced, self.synchronized)
    }

    /// S04 for every state that the disk can be found in.
    #[invariant]
    pub open spec fn index_was_sound(&self) -> bool {
        self.synchronized ==> !self.torn && forall|k: int| 0 <= k < self.fs.dirs.len()
            ==> is_sound(#[trigger] self.fs.dirs[k], self.fs.data, self.fs.synced, true)
    }

    #[invariant]
    pub open spec fn writer_has_its_files(&self) -> bool {
        &&& self.fs.dirs.len() > 0
        &&& self.writer.is_some() ==> {
            let w = self.writer.unwrap();
            &&& self.fs.has(Name::Lock) && self.fs.file(Name::Lock) == w.lock && self.fs.data.dom().contains(w.lock)
            &&& !self.torn ==> match self.fs.data[w.lock] {
                Contents::Index(Some(hash)) => base(self.fs) == Some(hash) || w.stage == Stage::Named(hash),
                _ => true,
            }
            &&& w.stage is Writing ==> {
                let file = w.stage->Writing_0;
                &&& self.fs.has(Name::Temporary(file)) && self.fs.file(Name::Temporary(file)) == file
                &&& self.fs.data.dom().contains(file) && file != w.lock
            }
            &&& w.alive ==> base(self.fs).is_some() ==> self.new.contains(base(self.fs).unwrap())
            &&& w.stage is Named ==> {
                let hash = w.stage->Named_0;
                &&& w.alive ==> self.new.contains(hash)
                &&& self.fs.has(Name::Shared(hash))
                &&& self.fs.read(Name::Shared(hash)) == Contents::Shared(hash)
                &&& self.synchronized ==> self.fs.synced.contains(self.fs.file(Name::Shared(hash)))
            }
        }
    }

    /// Files under their last names are not written any more.
    #[invariant]
    pub open spec fn files_stay(&self) -> bool {
        forall|k: int, n: Name| 0 <= k < self.fs.dirs.len() && #[trigger] self.fs.dirs[k].dom().contains(n) ==> {
            &&& self.fs.data.dom().contains(self.fs.dirs[k][n])
            &&& (n is Index || n is Shared) && self.writer.is_some() ==> {
                &&& self.fs.dirs[k][n] != self.writer.unwrap().lock
                &&& self.writer.unwrap().stage is Writing ==> self.fs.dirs[k][n] != self.writer.unwrap().stage->Writing_0
            }
        }
    }

    #[inductive(start)] fn start_holds(post: Self, synchronized: bool) { }
    #[inductive(hold)] fn hold_holds(pre: Self, post: Self, file: int) { }
    #[inductive(create_shared)] fn create_shared_holds(pre: Self, post: Self, file: int) { }
    #[inductive(write_shared)] fn write_shared_holds(pre: Self, post: Self, contents: Contents) { }
    #[inductive(fsync_shared)] fn fsync_shared_holds(pre: Self, post: Self) { }
    #[inductive(name_shared)] fn name_shared_holds(pre: Self, post: Self, hash: int) { }
    #[inductive(clean)] fn clean_holds(pre: Self, post: Self, hash: int) { }
    #[inductive(write)] fn write_holds(pre: Self, post: Self, shared: Option<int>) { }
    #[inductive(fsync)] fn fsync_holds(pre: Self, post: Self) { }
    #[inductive(commit)] fn commit_holds(pre: Self, post: Self) { }
    #[inductive(rollback)] fn rollback_holds(pre: Self, post: Self) { }
    #[inductive(remove_temporary)] fn remove_temporary_holds(pre: Self, post: Self, file: int) { }
    #[inductive(stop)] fn stop_holds(pre: Self, post: Self) { }
    #[inductive(time_passes)] fn time_passes_holds(pre: Self, post: Self) { }
    #[inductive(crash)] fn crash_holds(pre: Self, post: Self, k: int, data: Map<int, Contents>) { }
}}

}
