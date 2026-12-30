//! F66: split-index rollover and framing of the selected delta.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/frame.rs"]
mod frame;
#[path = "../../crates/fori/index/src/split/delta.rs"]
mod delta;
#[path = "../../crates/fori/index/src/split/link.rs"]
mod link;
#[path = "../../crates/fori/index/src/split/policy.rs"]
mod policy;
use vstd::prelude::*;
verus! {
// A comparison error is not permission to discard changes and rebuild.
fn select(changes: &mut delta::Changes, base: Option<u64>, rows: usize, percent: u8,
    invalid: bool, replacement: Result<(u64, u32), u8>) -> (r: Result<(u64, Option<u32>), u8>)
    requires rows <= u32::MAX, percent <= 100,
    ensures ({
        let compare = base is Some && percent != 0;
        if compare && invalid {
            r == Err(1u8) && *final(changes) == *old(changes)
        } else if compare && old(changes).added * 100 <= rows * percent {
            r == Ok((base->Some_0, None)) && *final(changes) == *old(changes)
        } else {
            delta::empty(*final(changes)) && r == match replacement {
                Ok((id, index)) => Ok((id, Some(index))),
                Err(e) => Err(e),
            }
        }
    }),
{
    let added = changes.added;
    let choice = policy::select(base, rows, percent, |id: u64| -> (r: Result<(u64, u32), u8>)
        requires percent != 0 && base is Some,
        ensures r == if invalid { Err(1u8) } else { Ok((id, added)) },
    { if invalid { Err(1) } else { Ok((id, added)) } })?;
    delta::resolve(changes, choice, || -> (r: Result<(u64, u32), u8>)
        requires choice is None,
        ensures r == replacement,
    { replacement })
}

// The bitmap writer supplies the bytes of each frame. The identifier
// must not be part of either frame, and deletion precedes replacement.
fn pair<E>(id: &[u8], changes: &delta::Changes, deleted: &[u8], replaced: &[u8],
    write: impl Fn(Vec<u8>, &Vec<u64>) -> Result<Vec<u8>, E>)
    requires forall|v: Vec<u8>, map: &Vec<u64>| #[trigger] write.requires((v, map)),
        forall|v: Vec<u8>, out: Vec<u8>| #[trigger] write.ensures((v, &changes.deleted), Ok(out)) ==>
            out@ == v@ + deleted@,
        forall|v: Vec<u8>, out: Vec<u8>| #[trigger] write.ensures((v, &changes.replaced), Ok(out)) ==>
            out@ == v@ + replaced@,
{
    if let Ok(payload) = delta::payload(id, changes, write) {
        assert(payload@ == id@ + deleted@ + replaced@);
        let parts = link::parts(&payload, id.len());
        assert(parts is Some);
        assert(parts->Some_0.0@ =~= id@);
        assert(parts->Some_0.1@ =~= deleted@ + replaced@);
    }
}

// Decode the emitted lengths rather than assuming that a zero count
// implies empty row buffers, or that the link starts at a fixed offset.
fn check(mut changes: delta::Changes, id: u64, rows: usize, percent: u8, version: u32,
    link: &[u8], field: impl Fn(u32) -> [u8; 4] + Copy)
    requires rows <= u32::MAX, 0 < percent <= 100, link.len() <= u32::MAX,
        forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> frame::be(b@, 0) == n,
{
    let ghost original = changes;
    let result = select(&mut changes, Some(id), rows, percent, false, Ok((id, version)));
    assert(result is Ok);
    let fresh = result.unwrap().1.is_some();
    assert(fresh <==> original.added * 100 > rows * percent);
    let out = delta::entries(version, &changes, link, field).unwrap();
    let start = out.len() - link.len() - 8;
    assert(start == if fresh { 12nat } else { 12 + original.replacements@.len() + original.additions@.len() });
    let (header, ext) = out.split_at(start);
    let (_, mut fields) = header.split_at(4);
    assert(frame::be(fields@, 0) == frame::be(header@, 4));
    let v = frame::field(&mut fields);
    assert(v == Some(version as usize));
    assert(frame::be(fields@, 0) == frame::be(header@, 8));
    let count = frame::field(&mut fields);
    assert(count == Some(if fresh { 0usize } else { original.count as usize }));
    assert(fields@ =~= header@.skip(12));
    if fresh {
        assert(fields.len() == 0);
        assert(changes.deleted@.len() == 0 && changes.replaced@.len() == 0);
    } else {
        assert(fields@ == original.replacements@ + original.additions@);
        assert(changes.deleted == original.deleted && changes.replaced == original.replaced);
    }
    let (_, mut payload) = ext.split_at(4);
    assert(frame::be(payload@, 0) == frame::be(ext@, 4));
    let size = frame::field(&mut payload);
    assert(size == Some(link.len()));
    assert(payload@ =~= link@);
}
}
