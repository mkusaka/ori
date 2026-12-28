//! M04, for S10 and S11 of docs/verification.md: the stack of tables of reftable. Run by run.py.
//!
//! The protocol is that of reftable/stack.c. `tables.list` names the tables in their order and is replaced with its lock held. A table is
//! written to a temporary file, renamed to a new name with the lock held, and never changed. A compaction locks its tables, gives up the
//! lock of the list while it writes the new table, takes it again, looks for its tables in the list as it is then, and replaces them; it
//! removes the old tables last. Readers and writers that load the list again also remove the tables that they had and that are gone from
//! it, and `clean` removes all that are not in the list.
//!
//! What it guarantees:
//!
//! * S10: in every state that the disk can be found in, `tables.list` names only tables that exist.
//! * S11: a reader that could open all tables of the list that it read has the state of one moment. If a table is missing, the list has
//!   changed since, so that reading it again is the right answer, and an error if it is the same is one of the repository.
//!
//! What it does not:
//!
//! * After the machine stopped it needs `reference` in `core.fsync`, for tables and for the list; the default does not have it. And it
//!   needs A1 in fs.rs: the order of names is all that keeps a table before the list that names it.
//! * A reader is not sure to come to an end while others write. After three seconds and more than three attempts it gives up.
//! * Tables that a stopped process has left are removed by `clean` only.
//!
//! Assumption **A4**: a new table gets a name that no table ever had. The name has the update indexes and 32 random bits, and the rename
//! does not look whether there is such a file.
//!
//! That the list is replaced in one step is M01, that tables are complete when they get their name is as in M03.

#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

verus! {

broadcast use {vstd::seq_lib::group_seq_properties, vstd::seq_lib::group_to_multiset_ensures};

pub struct Store {
    pub list: Seq<int>,
    pub tables: Set<int>,
}

pub open spec fn names_only_tables(store: Store) -> bool {
    forall|i: int| 0 <= i < store.list.len() ==> store.tables.contains(#[trigger] store.list[i])
}

/// `tables.list` after the tables from `first` to `end` were replaced by one, or by none if nothing is left.
pub open spec fn replaced(list: Seq<int>, first: int, end: int, table: Option<int>) -> Seq<int> {
    list.subrange(0, first) + (if table.is_some() { seq![table.unwrap()] } else { Seq::empty() }) + list.subrange(end, list.len() as int)
}

/// Who holds the lock of the list, and why.
pub enum Holder {
    /// An addition, with its new tables.
    Adding(Seq<int>),
    /// A compaction that found its tables from here on, with the new table once it has its name.
    Replacing(int, Option<int>),
    Cleaning,
}

pub struct Reader {
    pub names: Seq<int>,
    /// That many of them are open. An open file stays what it is, also after its name is gone.
    pub opened: nat,
}

state_machine!{ Stack {
    fields {
        pub stores: Seq<Store>,
        pub lock: Option<(int, Holder)>,
        /// Tables that a compaction has locked, by process.
        pub compacting: Map<int, Seq<int>>,
        pub readers: Map<int, Reader>,
        /// All names that were ever used.
        pub used: Set<int>,
        /// Tables that were in the list, and are not any more.
        pub gone: Set<int>,
        pub lists: Set<Seq<int>>,
    }

    init!{ start() {
        init stores = Seq::empty().push(Store { list: Seq::empty(), tables: Set::empty() });
        init lock = None;
        init compacting = Map::empty();
        init readers = Map::empty();
        init used = Set::empty();
        init gone = Set::empty();
        init lists = Set::empty().insert(Seq::empty());
    } }

    transition!{ begin(p: int) {
        require(pre.lock.is_none());
        update lock = Some((p, Holder::Adding(Seq::empty())));
    } }

    /// A4: the name is new.
    transition!{ add(p: int, table: int) {
        require(pre.lock.is_some() && pre.lock.unwrap().0 == p && pre.lock.unwrap().1 is Adding);
        require(!pre.used.contains(table));
        update stores = pre.stores.push(Store { tables: pre.stores.last().tables.insert(table), ..pre.stores.last() });
        update used = pre.used.insert(table);
        update lock = Some((p, Holder::Adding(pre.lock.unwrap().1->Adding_0.push(table))));
    } }

    transition!{ commit(p: int) {
        require(pre.lock.is_some() && pre.lock.unwrap().0 == p && pre.lock.unwrap().1 is Adding);
        let list = pre.stores.last().list + pre.lock.unwrap().1->Adding_0;
        update stores = pre.stores.push(Store { list, ..pre.stores.last() });
        update lists = pre.lists.insert(list);
        update lock = None;
    } }

    /// `reftable_addition_close()` without a commit removes the new tables one by one.
    transition!{ take_back(p: int) {
        require(pre.lock.is_some() && pre.lock.unwrap().0 == p && pre.lock.unwrap().1 is Adding && pre.lock.unwrap().1->Adding_0.len() > 0);
        let new = pre.lock.unwrap().1->Adding_0;
        update stores = pre.stores.push(Store { tables: pre.stores.last().tables.remove(new.last()), ..pre.stores.last() });
        update lock = Some((p, Holder::Adding(new.drop_last())));
    } }

    /// The lock of the list is given up, at any point: also by a person after the process was stopped.
    transition!{ release(p: int) {
        require(pre.lock.is_some() && pre.lock.unwrap().0 == p);
        update lock = None;
    } }

    /// The first half of `stack_compact_range()`, for which others see one step, since it holds the lock of the list.
    transition!{ lock_tables(p: int, first: int, end: int) {
        require(pre.lock.is_none() && !pre.compacting.dom().contains(p));
        let list = pre.stores.last().list;
        require(0 <= first < end <= list.len());
        update compacting = pre.compacting.insert(p, list.subrange(first, end));
    } }

    /// The new table is written, and the list is locked and read again.
    transition!{ find_tables(p: int, first: int) {
        require(pre.lock.is_none() && pre.compacting.dom().contains(p));
        let list = pre.stores.last().list;
        let tables = pre.compacting[p];
        require(0 <= first && first + tables.len() <= list.len());
        require(list.subrange(first, first + tables.len()) =~= tables);
        update lock = Some((p, Holder::Replacing(first, None)));
    } }

    transition!{ name_table(p: int, table: int) {
        require(pre.lock.is_some() && pre.lock.unwrap().0 == p && pre.lock.unwrap().1 is Replacing);
        require(pre.lock.unwrap().1->Replacing_1.is_none() && !pre.used.contains(table));
        update stores = pre.stores.push(Store { tables: pre.stores.last().tables.insert(table), ..pre.stores.last() });
        update used = pre.used.insert(table);
        update lock = Some((p, Holder::Replacing(pre.lock.unwrap().1->Replacing_0, Some(table))));
    } }

    transition!{ replace(p: int) {
        require(pre.lock.is_some() && pre.lock.unwrap().0 == p && pre.lock.unwrap().1 is Replacing);
        let first = pre.lock.unwrap().1->Replacing_0;
        let old = pre.compacting[p];
        let list = replaced(pre.stores.last().list, first, first + old.len(), pre.lock.unwrap().1->Replacing_1);
        update stores = pre.stores.push(Store { list, ..pre.stores.last() });
        update lists = pre.lists.insert(list);
        update gone = pre.gone.union(old.to_set());
        update lock = None;
    } }

    /// By the compaction itself, or by a process that had the table and reads a list without it.
    transition!{ remove_table(table: int) {
        require(pre.gone.contains(table));
        update stores = pre.stores.push(Store { tables: pre.stores.last().tables.remove(table), ..pre.stores.last() });
    } }

    /// Also when it is given up.
    transition!{ unlock_tables(p: int) {
        require(!(pre.lock.is_some() && pre.lock.unwrap().0 == p));
        update compacting = pre.compacting.remove(p);
    } }

    transition!{ begin_clean(p: int) {
        require(pre.lock.is_none());
        update lock = Some((p, Holder::Cleaning));
    } }

    /// `reftable_stack_clean()`, for what processes that were stopped have left.
    transition!{ clean(p: int, table: int) {
        require(pre.lock.is_some() && pre.lock.unwrap() == (p, Holder::Cleaning));
        require(!pre.stores.last().list.contains(table));
        update stores = pre.stores.push(Store { tables: pre.stores.last().tables.remove(table), ..pre.stores.last() });
    } }

    transition!{ read_list(p: int) {
        update readers = pre.readers.insert(p, Reader { names: pre.stores.last().list, opened: 0 });
    } }

    transition!{ open_table(p: int) {
        require(pre.readers.dom().contains(p));
        let r = pre.readers[p];
        require(r.opened < r.names.len() && pre.stores.last().tables.contains(r.names[r.opened as int]));
        update readers = pre.readers.insert(p, Reader { opened: r.opened + 1, ..r });
    } }

    /// S11: a table is missing only if the list is another one.
    transition!{ miss_table(p: int) {
        require(pre.readers.dom().contains(p));
        let r = pre.readers[p];
        require(r.opened < r.names.len() && !pre.stores.last().tables.contains(r.names[r.opened as int]));
        assert(pre.stores.last().list != r.names);
        update readers = pre.readers.remove(p);
    } }

    transition!{ crash(k: int) {
        require(0 <= k < pre.stores.len());
        update stores = Seq::empty().push(pre.stores[k]);
        update lock = None;
        update compacting = Map::empty();
        update readers = Map::empty();
        update gone = pre.used.difference(pre.stores[k].list.to_set());
    } }

    /// S10.
    #[invariant]
    pub open spec fn lists_name_only_tables(&self) -> bool {
        &&& self.stores.len() > 0
        &&& forall|k: int| 0 <= k < self.stores.len() ==> names_only_tables(#[trigger] self.stores[k])
    }

    /// S11: what a reader opens belongs to one list that there was.
    #[invariant]
    pub open spec fn readers_have_one_list(&self) -> bool {
        &&& forall|k: int| 0 <= k < self.stores.len() ==> self.lists.contains((#[trigger] self.stores[k]).list)
        &&& forall|p: int| #[trigger] self.readers.dom().contains(p) ==> self.lists.contains(self.readers[p].names) && self.readers[p].opened <= self.readers[p].names.len()
    }

    #[invariant]
    pub open spec fn names_are_used_once(&self) -> bool {
        &&& forall|k: int| 0 <= k < self.stores.len() ==> (#[trigger] self.stores[k]).list.no_duplicates()
        &&& forall|i: int| 0 <= i < self.stores.last().list.len() ==> !self.gone.contains(#[trigger] self.stores.last().list[i])
        &&& forall|k: int, i: int| 0 <= k < self.stores.len() && 0 <= i < self.stores[k].list.len() ==> self.used.contains(#[trigger] self.stores[k].list[i])
        &&& forall|t: int| #[trigger] self.gone.contains(t) ==> self.used.contains(t)
    }

    #[invariant]
    pub open spec fn holder_has_its_tables(&self) -> bool {
        let list = self.stores.last().list;
        let tables = self.stores.last().tables;
        self.lock.is_some() ==> match self.lock.unwrap().1 {
            Holder::Adding(new) => {
                &&& new.no_duplicates()
                &&& forall|i: int| 0 <= i < new.len() ==> {
                    &&& tables.contains(#[trigger] new[i])
                    &&& self.used.contains(new[i])
                    &&& !self.gone.contains(new[i])
                    &&& !list.contains(new[i])
                }
            },
            Holder::Replacing(first, table) => {
                &&& self.compacting.dom().contains(self.lock.unwrap().0)
                &&& 0 <= first && first + self.compacting[self.lock.unwrap().0].len() <= list.len()
                &&& list.subrange(first, first + self.compacting[self.lock.unwrap().0].len()) =~= self.compacting[self.lock.unwrap().0]
                &&& table.is_some() ==> {
                    &&& tables.contains(table.unwrap())
                    &&& self.used.contains(table.unwrap())
                    &&& !self.gone.contains(table.unwrap())
                    &&& !list.contains(table.unwrap())
                }
            },
            Holder::Cleaning => true,
        }
    }

    #[inductive(start)] fn start_holds(post: Self) { }
    #[inductive(begin)] fn begin_holds(pre: Self, post: Self, p: int) { }
    #[inductive(add)] fn add_holds(pre: Self, post: Self, p: int, table: int) { }
    #[inductive(commit)] fn commit_holds(pre: Self, post: Self, p: int) { }
    #[inductive(take_back)] fn take_back_holds(pre: Self, post: Self, p: int) { }
    #[inductive(release)] fn release_holds(pre: Self, post: Self, p: int) { }
    #[inductive(lock_tables)] fn lock_tables_holds(pre: Self, post: Self, p: int, first: int, end: int) { }
    #[inductive(find_tables)] fn find_tables_holds(pre: Self, post: Self, p: int, first: int) { }
    #[inductive(name_table)] fn name_table_holds(pre: Self, post: Self, p: int, table: int) { }
    #[inductive(replace)] fn replace_holds(pre: Self, post: Self, p: int) { }
    #[inductive(remove_table)] fn remove_table_holds(pre: Self, post: Self, table: int) { }
    #[inductive(unlock_tables)] fn unlock_tables_holds(pre: Self, post: Self, p: int) { }
    #[inductive(begin_clean)] fn begin_clean_holds(pre: Self, post: Self, p: int) { }
    #[inductive(clean)] fn clean_holds(pre: Self, post: Self, p: int, table: int) { }
    #[inductive(read_list)] fn read_list_holds(pre: Self, post: Self, p: int) { }
    #[inductive(open_table)] fn open_table_holds(pre: Self, post: Self, p: int) { }
    #[inductive(miss_table)] fn miss_table_holds(pre: Self, post: Self, p: int) { }
    #[inductive(crash)] fn crash_holds(pre: Self, post: Self, k: int) { }
}}

}
