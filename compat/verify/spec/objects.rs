//! M03, for S13 of docs/verification.md: loose objects and packs get their names when they are complete. Run by run.py.
//!
//! The protocol is that of `write_loose_object()`, `finalize_object_file()` and `stage_tmp_packfiles()`: write a temporary file, close it,
//! and link or rename it to its name; for a pack the `.pack` first (with `.rev`, `.mtimes`), and the `.idx` last. Packs are removed in the
//! opposite order (`unlink_pack_path()`). Any number of processes do so at the same time.
//!
//! What it guarantees:
//!
//! * A name of an object always stands for the complete object.
//! * Whoever finds an `.idx` finds its pack, unless the pack is removed in between; and an `.idx` whose pack is gone never appears.
//! * Both hold in whatever state the disk is found after the machine stopped, for what was synchronized before it got its name.
//!
//! What it does not:
//!
//! * The default of `core.fsync` leaves loose objects out. After the machine stopped, a loose object can have its name and be broken; the
//!   next writer of the same object sees the name and does not write it again. (`sync_loose` is false.)
//! * That the `.pack` is there before its `.idx` rests on A1 in fs.rs.
//! * Files of `.rev`, `.bitmap`, `.mtimes` and `.keep` do not come into it. They are not needed to read an object.

#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

mod fs;
use fs::Fs;

verus! {

pub enum Name {
    Temporary(int),
    Loose(int),
    Pack(int),
    Idx(int),
}

/// Contents that are not complete, or the file that a name has to stand for.
pub enum Contents {
    Part,
    Whole(Name),
}

pub open spec fn is_final(name: Name) -> bool {
    !(name is Temporary)
}

state_machine!{ Objects {
    fields {
        pub fs: Fs<Name, Contents>,
        /// Files that a process still writes.
        pub open: Set<int>,
        /// `core.fsync` has `loose-object`; `pack` and `pack-metadata`.
        pub sync_loose: bool,
        pub sync_packs: bool,
        /// The machine stopped without them.
        pub torn_loose: bool,
        pub torn_packs: bool,
    }

    init!{ start(sync_loose: bool, sync_packs: bool) {
        init fs = Fs::empty();
        init open = Set::empty();
        init sync_loose = sync_loose;
        init sync_packs = sync_packs;
        init torn_loose = false;
        init torn_packs = false;
    } }

    transition!{ create(file: int) {
        require(pre.fs.can_create(Name::Temporary(file), file));
        update fs = pre.fs.create(Name::Temporary(file), file, Contents::Part);
        update open = pre.open.insert(file);
    } }

    transition!{ write(file: int, contents: Contents) {
        require(pre.open.contains(file));
        update fs = pre.fs.write(file, contents);
    } }

    transition!{ fsync(file: int) {
        require(pre.open.contains(file));
        update fs = pre.fs.fsync(file);
    } }

    /// Also for a process that stops: its files stay.
    transition!{ close(file: int) {
        update open = pre.open.remove(file);
    } }

    /// `finalize_object_file()` if the name is free. With `core.createObject=link` the temporary name is removed in a step of its own.
    transition!{ name_loose(file: int, object: int, link: bool) {
        require(pre.fs.has(Name::Temporary(file)) && pre.fs.file(Name::Temporary(file)) == file && !pre.open.contains(file));
        require(!pre.fs.has(Name::Loose(object)));
        require(pre.fs.data[file] == Contents::Whole(Name::Loose(object)));
        require(pre.sync_loose ==> pre.fs.synced.contains(file));
        update fs = if link { pre.fs.link(Name::Temporary(file), Name::Loose(object)) } else { pre.fs.rename(Name::Temporary(file), Name::Loose(object)) };
    } }

    transition!{ name_pack(file: int, pack: int, link: bool) {
        require(pre.fs.has(Name::Temporary(file)) && pre.fs.file(Name::Temporary(file)) == file && !pre.open.contains(file));
        require(!pre.fs.has(Name::Pack(pack)));
        require(pre.fs.data[file] == Contents::Whole(Name::Pack(pack)));
        require(pre.sync_packs ==> pre.fs.synced.contains(file));
        update fs = if link { pre.fs.link(Name::Temporary(file), Name::Pack(pack)) } else { pre.fs.rename(Name::Temporary(file), Name::Pack(pack)) };
    } }

    transition!{ name_idx(file: int, pack: int, link: bool) {
        require(pre.fs.has(Name::Temporary(file)) && pre.fs.file(Name::Temporary(file)) == file && !pre.open.contains(file));
        require(!pre.fs.has(Name::Idx(pack)));
        // This process gave the pack its name before, or found it.
        require(pre.fs.has(Name::Pack(pack)));
        require(pre.fs.data[file] == Contents::Whole(Name::Idx(pack)));
        require(pre.sync_packs ==> pre.fs.synced.contains(file));
        update fs = if link { pre.fs.link(Name::Temporary(file), Name::Idx(pack)) } else { pre.fs.rename(Name::Temporary(file), Name::Idx(pack)) };
    } }

    /// A temporary file that is not needed (any more), or that `prune` finds.
    transition!{ remove_temporary(file: int) {
        update fs = pre.fs.unlink(Name::Temporary(file));
    } }

    transition!{ remove_loose(object: int) {
        update fs = pre.fs.unlink(Name::Loose(object));
    } }

    transition!{ remove_idx(pack: int) {
        update fs = pre.fs.unlink(Name::Idx(pack));
    } }

    transition!{ remove_pack(pack: int) {
        // unlink_pack_path() removes the .idx first.
        require(!pre.fs.has(Name::Idx(pack)));
        update fs = pre.fs.unlink(Name::Pack(pack));
    } }

    transition!{ crash(k: int, data: Map<int, Contents>) {
        require(pre.fs.can_find(k, data));
        update fs = pre.fs.after_crash(k, data);
        update open = Set::empty();
        update torn_loose = !pre.sync_loose;
        update torn_packs = !pre.sync_packs;
    } }

    #[invariant]
    pub open spec fn names_are_complete(&self) -> bool {
        forall|k: int, n: Name| 0 <= k < self.fs.dirs.len() && #[trigger] self.fs.dirs[k].dom().contains(n) && is_final(n) ==> {
            let (synchronized, torn) = if n is Loose { (self.sync_loose, self.torn_loose) } else { (self.sync_packs, self.torn_packs) };
            &&& !torn ==> self.fs.data[self.fs.dirs[k][n]] == Contents::Whole(n)
            &&& synchronized ==> !torn && self.fs.synced.contains(self.fs.dirs[k][n])
        }
    }

    #[invariant]
    pub open spec fn index_of_a_pack_comes_last(&self) -> bool {
        forall|k: int, pack: int| 0 <= k < self.fs.dirs.len() && #[trigger] self.fs.dirs[k].dom().contains(Name::Idx(pack))
            ==> self.fs.dirs[k].dom().contains(Name::Pack(pack))
    }

    #[invariant]
    pub open spec fn files_stay(&self) -> bool {
        &&& self.fs.dirs.len() > 0
        &&& self.sync_loose ==> !self.torn_loose
        &&& self.sync_packs ==> !self.torn_packs
        &&& forall|f: int| #[trigger] self.open.contains(f) ==> self.fs.data.dom().contains(f)
        &&& forall|k: int, n: Name| 0 <= k < self.fs.dirs.len() && #[trigger] self.fs.dirs[k].dom().contains(n) ==> {
            &&& self.fs.data.dom().contains(self.fs.dirs[k][n])
            &&& is_final(n) ==> !self.open.contains(self.fs.dirs[k][n])
        }
    }

    #[inductive(start)] fn start_holds(post: Self, sync_loose: bool, sync_packs: bool) { }
    #[inductive(create)] fn create_holds(pre: Self, post: Self, file: int) { }
    #[inductive(write)] fn write_holds(pre: Self, post: Self, file: int, contents: Contents) { }
    #[inductive(fsync)] fn fsync_holds(pre: Self, post: Self, file: int) { }
    #[inductive(close)] fn close_holds(pre: Self, post: Self, file: int) { }
    #[inductive(name_loose)] fn name_loose_holds(pre: Self, post: Self, file: int, object: int, link: bool) { }
    #[inductive(name_pack)] fn name_pack_holds(pre: Self, post: Self, file: int, pack: int, link: bool) { }
    #[inductive(name_idx)] fn name_idx_holds(pre: Self, post: Self, file: int, pack: int, link: bool) { }
    #[inductive(remove_temporary)] fn remove_temporary_holds(pre: Self, post: Self, file: int) { }
    #[inductive(remove_loose)] fn remove_loose_holds(pre: Self, post: Self, object: int) { }
    #[inductive(remove_idx)] fn remove_idx_holds(pre: Self, post: Self, pack: int) { }
    #[inductive(remove_pack)] fn remove_pack_holds(pre: Self, post: Self, pack: int) { }
    #[inductive(crash)] fn crash_holds(pre: Self, post: Self, k: int, data: Map<int, Contents>) { }
}}

}
