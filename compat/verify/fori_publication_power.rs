//! Crash masks for a new object generation and the metadata that names it.
use vstd::prelude::*;

verus! {
#[derive(PartialEq, Eq)]
enum File { Loose, Pack, PackIndex, Ref, Table, TableList, Index }
enum Directory { Fanout, Pack, Ref, Table, Index }
enum Call { Write(File), FlushFile(File), Publish(File), FlushDirectory(Directory) }
struct Disk { bytes: Set<File>, names: Set<File> }
struct Machine { visible: Disk, durable: Disk }

spec fn directory(f: File) -> Directory {
    match f {
        File::Loose => Directory::Fanout,
        File::Pack | File::PackIndex => Directory::Pack,
        File::Ref => Directory::Ref,
        File::Table | File::TableList => Directory::Table,
        File::Index => Directory::Index,
    }
}
spec fn complete(s: Disk, f: File) -> bool { s.bytes.contains(f) && s.names.contains(f) }
spec fn object(s: Disk) -> bool {
    complete(s,File::Loose) || (complete(s,File::Pack) && complete(s,File::PackIndex))
}
spec fn table_ref(s: Disk) -> bool { complete(s,File::TableList) && complete(s,File::Table) }
spec fn objects_for_names(s: Disk) -> bool {
    (complete(s,File::Ref) || table_ref(s) || complete(s,File::Index)) ==> object(s)
}
spec fn ordered(s: Disk, f: File) -> bool {
    match f {
        File::PackIndex => complete(s,File::Pack),
        File::TableList => complete(s,File::Table) && object(s),
        File::Ref | File::Index => object(s),
        _ => true,
    }
}
spec fn start() -> Machine {
    let empty = Disk { bytes: Set::empty(), names: Set::empty() };
    Machine { visible: empty, durable: empty }
}
spec fn step(s: Machine, c: Call) -> Machine {
    match c {
        Call::Write(f) => Machine { visible: Disk { bytes: s.visible.bytes.insert(f), ..s.visible }, ..s },
        Call::FlushFile(f) if s.visible.bytes.contains(f) =>
            Machine { durable: Disk { bytes: s.durable.bytes.insert(f), ..s.durable }, ..s },
        Call::Publish(f) if s.visible.bytes.contains(f) && ordered(s.visible,f) =>
            Machine { visible: Disk { names: s.visible.names.insert(f), ..s.visible }, ..s },
        Call::FlushDirectory(d) => Machine { durable: Disk { names: s.durable.names.union(
            s.visible.names.filter(|f: File| directory(f) == d)), ..s.durable }, ..s },
        _ => s,
    }
}

// Any combination of unflushed components may persist. The proof does not
// equate a file flush to a directory flush, or assume prefix writeback.
spec fn recovers(s: Machine, r: Disk) -> bool {
    s.durable.bytes.subset_of(r.bytes) && r.bytes.subset_of(s.visible.bytes)
        && s.durable.names.subset_of(r.names) && r.names.subset_of(s.visible.names)
}
spec fn closed(s: Disk) -> bool {
    objects_for_names(s) && s.names.subset_of(s.bytes)
        && (complete(s,File::TableList) ==> complete(s,File::Table))
}
proof fn initial()
    ensures closed(start().visible),
{}
proof fn syscall_preserves_live_closure(s: Machine, c: Call)
    requires closed(s.visible),
    ensures closed(step(s,c).visible),
{}

proof fn flushed_object_survives(s: Machine, r: Disk)
    requires object(s.durable), recovers(s,r),
    ensures objects_for_names(r),
{}

// Default loose objects need not flush; a reference may persist anyway.
proof fn loose_bytes_lost() {
    let o = step(step(start(),Call::Write(File::Loose)),Call::Publish(File::Loose));
    let s = step(step(o,Call::Write(File::Ref)),Call::Publish(File::Ref));
    let r = Disk { bytes: set![File::Ref], names: s.visible.names };
    assert(recovers(s,r) && complete(r,File::Ref) && !object(r));
}

// Even with the pack and its index data flushed, one new name can be lost.
proof fn pack_name_lost() {
    let p = step(step(step(start(),Call::Write(File::Pack)),Call::FlushFile(File::Pack)),Call::Publish(File::Pack));
    let i = step(step(step(p,Call::Write(File::PackIndex)),Call::FlushFile(File::PackIndex)),Call::Publish(File::PackIndex));
    let s = step(step(i,Call::Write(File::Index)),Call::Publish(File::Index));
    let r = Disk { bytes: s.visible.bytes, names: s.visible.names.remove(File::Pack) };
    assert(recovers(s,r) && complete(r,File::Index) && !object(r));
}

proof fn durable_table_can_name_missing_object() {
    let o = step(step(start(),Call::Write(File::Loose)),Call::Publish(File::Loose));
    let t = step(step(step(o,Call::Write(File::Table)),Call::FlushFile(File::Table)),Call::Publish(File::Table));
    let l = step(step(step(t,Call::Write(File::TableList)),Call::FlushFile(File::TableList)),Call::Publish(File::TableList));
    let s = step(l,Call::FlushDirectory(Directory::Table));
    let r = Disk { bytes: s.visible.bytes, names: s.visible.names.remove(File::Loose) };
    assert(recovers(s,r) && table_ref(r) && !object(r));
}
}
