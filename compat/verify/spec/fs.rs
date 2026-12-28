//! What the protocols may expect of a file system (T3 of docs/verification.md). Included by the other files here.
//!
//! A directory is a map from names to files, and all names that a protocol uses stand in one map. Each change of it is one step that is
//! seen completely or not at all; `dirs` has the state after each of them. The contents of a file are changed by `write` and are safe
//! after `fsync`.
//!
//! A process can stop between any two steps: nothing is lost, and nothing is cleaned up. When the machine stops, the directory is one of
//! the states that it had, and the contents that were not synchronized are anything.
//!
//! That the directory is one of its former states is an assumption (**A1**): changes of names reach the disk in the order in which they
//! were made. Journaling file systems (APFS, ext4, XFS) keep to it, POSIX does not promise it, and neither upstream nor ori synchronizes
//! a directory. How old the state is remains open: a change that a command has reported can be lost.

use vstd::prelude::*;

verus! {

pub struct Fs<N, C> {
    pub dirs: Seq<Map<N, int>>,
    pub data: Map<int, C>,
    pub synced: Set<int>,
}

impl<N, C> Fs<N, C> {
    pub open spec fn empty() -> Self {
        Fs { dirs: seq![Map::empty()], data: Map::empty(), synced: Set::empty() }
    }

    /// The directory as it is now.
    pub open spec fn now(self) -> Map<N, int> {
        self.dirs.last()
    }

    pub open spec fn has(self, name: N) -> bool {
        self.now().dom().contains(name)
    }

    pub open spec fn file(self, name: N) -> int {
        self.now()[name]
    }

    pub open spec fn read(self, name: N) -> C {
        self.data[self.file(name)]
    }

    pub open spec fn change(self, dir: Map<N, int>) -> Self {
        Fs { dirs: self.dirs.push(dir), ..self }
    }

    pub open spec fn can_create(self, name: N, file: int) -> bool {
        !self.has(name) && !self.data.dom().contains(file)
    }

    /// `open()` with `O_CREAT | O_EXCL`.
    pub open spec fn create(self, name: N, file: int, contents: C) -> Self {
        Fs {
            dirs: self.dirs.push(self.now().insert(name, file)),
            data: self.data.insert(file, contents),
            synced: self.synced.remove(file),
        }
    }

    /// Any change of the contents. A process that stops leaves what the last of these made.
    pub open spec fn write(self, file: int, contents: C) -> Self {
        Fs { data: self.data.insert(file, contents), synced: self.synced.remove(file), ..self }
    }

    pub open spec fn fsync(self, file: int) -> Self {
        Fs { synced: self.synced.insert(file), ..self }
    }

    pub open spec fn rename(self, from: N, to: N) -> Self {
        self.change(self.now().remove(from).insert(to, self.file(from)))
    }

    pub open spec fn link(self, from: N, to: N) -> Self {
        self.change(self.now().insert(to, self.file(from)))
    }

    pub open spec fn unlink(self, name: N) -> Self {
        self.change(self.now().remove(name))
    }

    /// What the disk may have after the machine stopped: the directory `dirs[k]`, and `data`.
    pub open spec fn can_find(self, k: int, data: Map<int, C>) -> bool {
        &&& 0 <= k < self.dirs.len()
        &&& data.dom() =~= self.data.dom()
        &&& forall|f: int| self.synced.contains(f) && self.data.dom().contains(f) ==> data[f] == self.data[f]
    }

    pub open spec fn after_crash(self, k: int, data: Map<int, C>) -> Self {
        Fs { dirs: seq![self.dirs[k]], data, synced: data.dom() }
    }
}

}
