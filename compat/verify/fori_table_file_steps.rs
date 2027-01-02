//! Immutable table names and one manifest, below the logical transaction model.
#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]
#[path = "../../crates/fori/refs/src/table/write/publication.rs"]
mod publication;

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

verus! {
state_machine! { TableFiles {
    fields {
        pub lock: Option<bool>, // false: fori, true: Git
        pub stopped: Set<bool>,
        pub list: Set<nat>,
        pub files: Set<nat>,
        pub used: Set<nat>,
        pub staged: Map<bool, nat>,
        pub synced: Set<nat>,
        pub installing: Set<nat>,
        pub draft: Option<Set<nat>>,
        pub checked: bool,
        pub draft_synced: bool,
        pub list_synced: bool,
    }
    init! { start() {
        init lock = None;
        init stopped = Set::empty();
        init list = Set::empty().insert(0nat);
        init files = Set::empty().insert(0nat);
        init used = Set::empty().insert(0nat);
        init staged = Map::empty();
        init synced = Set::empty().insert(0nat);
        init installing = Set::empty();
        init draft = None;
        init checked = false;
        init draft_synced = false;
        init list_synced = true;
    } }
    transition! { create_lock(p: bool) {
        require(pre.lock is None && !pre.stopped.contains(p));
        update lock = Some(p);
    } }
    transition! { write_table(p: bool, name: nat) {
        require(!pre.stopped.contains(p) && !pre.used.contains(name));
        update staged = pre.staged.insert(p, name);
        update used = pre.used.insert(name);
    } }
    transition! { flush_table(p: bool, name: nat) {
        require(!pre.stopped.contains(p) && pre.staged.dom().contains(p) && pre.staged[p] == name);
        update synced = pre.synced.insert(name);
    } }
    // fori links a completed temp file; Git renames a completed temp file.
    transition! { install_table(p: bool, name: nat) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p));
        require(pre.staged.dom().contains(p) && pre.staged[p] == name);
        update files = pre.files.insert(name);
        update installing = pre.installing.insert(name);
        update staged = pre.staged.remove(p);
    } }
    // A completed write of the private list, not a publication.
    transition! { write_list(p: bool, names: Set<nat>) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p));
        update draft = Some(names);
        update checked = false;
        update draft_synced = false;
    } }
    transition! { flush_list(p: bool) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p) && pre.draft is Some);
        update draft_synced = true;
    } }
    // The current list is stable under the lock; fresh names belong to its owner.
    transition! { check_list(p: bool, names: Set<nat>) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p));
        require(pre.draft == Some(names) && names.subset_of(pre.list.union(pre.installing)));
        update checked = true;
    } }
    transition! { rename_list(p: bool, names: Set<nat>) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p));
        require(pre.draft == Some(names) && pre.checked);
        update list = names;
        update list_synced = pre.draft_synced;
        update draft = None;
        update checked = false;
        update installing = Set::empty();
        update lock = None;
    } }
    transition! { unlink_lock(p: bool) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p));
        update lock = None;
        update draft = None;
        update checked = false;
        update installing = Set::empty();
    } }
    // Unlisted inputs can be retired, except fresh names owned by the list writer.
    transition! { unlink_table(p: bool, name: nat) {
        require(!pre.stopped.contains(p) && !pre.list.contains(name));
        require(!pre.installing.contains(name) || (pre.lock == Some(p) && !pre.checked));
        update files = pre.files.remove(name);
        update installing = pre.installing.remove(name);
    } }
    transition! { stop(p: bool) { update stopped = pre.stopped.insert(p); } }

    #[invariant]
    pub open spec fn published_files_present(&self) -> bool { self.list.subset_of(self.files) }
    #[invariant]
    pub open spec fn installed_files_present(&self) -> bool { self.installing.subset_of(self.files) }
    #[invariant]
    pub open spec fn qualified_draft(&self) -> bool {
        self.checked ==> self.draft is Some && self.draft->Some_0.subset_of(self.list.union(self.installing))
    }

    #[inductive(start)] fn start_ok(post: Self) {}
    #[inductive(create_lock)] fn lock_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(write_table)] fn stage_ok(pre: Self, post: Self, p: bool, name: nat) {}
    #[inductive(flush_table)] fn table_flush_ok(pre: Self, post: Self, p: bool, name: nat) {}
    #[inductive(install_table)] fn install_ok(pre: Self, post: Self, p: bool, name: nat) {}
    #[inductive(write_list)] fn write_ok(pre: Self, post: Self, p: bool, names: Set<nat>) {}
    #[inductive(flush_list)] fn list_flush_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(check_list)] fn verify_ok(pre: Self, post: Self, p: bool, names: Set<nat>) {}
    #[inductive(rename_list)] fn rename_ok(pre: Self, post: Self, p: bool, names: Set<nat>) {}
    #[inductive(unlink_lock)] fn unlock_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(unlink_table)] fn unlink_ok(pre: Self, post: Self, p: bool, name: nat) {}
    #[inductive(stop)] fn stop_ok(pre: Self, post: Self, p: bool) {}
} }

// Map the two results before the real commit callback to rename admission.
fn install(members_present: bool, owns_lock: bool) -> (renamed: Result<(), u8>)
    ensures renamed is Ok <==> members_present && owns_lock,
{
    publication::finish(if members_present { Ok(()) } else { Err(1u8) },
        || -> (r: Result<(), u8>) ensures r is Ok <==> owns_lock { if owns_lock { Ok(()) } else { Err(2) } },
        |error: u8| -> (r: u8) ensures r == error { error },
        || -> (r: Result<(), u8>) ensures r is Ok { Ok(()) })
}

// File data flushes alone do not order distinct directory updates in this
// crash model: a recovered list can mention a table whose new name was lost.
pub open spec fn recovery_keeps_list(s: TableFiles::State, files: Set<nat>) -> bool {
    s.list_synced && files.subset_of(s.files.intersect(s.synced))
        && (s.files.contains(0nat) ==> files.contains(0nat))
}

proof fn unordered_namespace_witness(s: TableFiles::State, new: nat)
    requires s.list_synced, s.list.contains(new), s.synced.contains(new), new != 0,
        s.files.contains(0nat) ==> s.synced.contains(0nat),
    ensures exists|files: Set<nat>| #[trigger] recovery_keeps_list(s, files) && !s.list.subset_of(files),
{
    let files = s.files.intersect(s.synced).remove(new);
    assert(recovery_keeps_list(s, files) && !s.list.subset_of(files));
}
}
