//! F29: index extension payload framing and admission.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
use extension::Failure;
use vstd::prelude::*;

verus! {
fn frame(body: &[u8], offset: usize, len: usize)
    requires offset <= body@.len(),
{
    let (_, mut rest) = body.split_at(offset);
    let result = extension::payload(&mut rest, body.len(), len);
    proof {
        if let Some(range) = &result {
            assert(range.start == offset && range.end == offset + len);
            assert(body@.subrange(range.start as int, range.end as int) =~=
                body@.skip(offset as int).take(len as int));
            assert(rest@ =~= body@.skip(range.end as int));
            assert(body@.take(range.end as int) + rest@ =~= body@);
        } else {
            assert(offset + len > body@.len());
            assert(rest@ =~= body@.skip(offset as int));
        }
    }
}

fn following(body: &[u8], first: usize, second: usize)
    requires first + 8 + second <= body@.len(),
{
    let mut rest = body;
    let Some(a) = extension::payload(&mut rest, body.len(), first) else { assert(false); return };
    let (_, mut next) = rest.split_at(8);
    let Some(b) = extension::payload(&mut next, body.len(), second) else { assert(false); return };
    assert(a.end + 8 == b.start);
    assert(b.end == first + 8 + second);
    assert(next@ =~= body@.skip(b.end as int));
}

fn link(bytes: &[u8], width: usize, sparse: bool, marker: &[u8])
    requires width == 20 || width == 32, marker@.len() == 0,
{
    let result = extension::admit(true, sparse, Some(bytes), Some(marker), width);
    if bytes.len() < width {
        assert(result == Err(Failure::Invalid));
    } else {
        assert(result == Ok(false));
        let (id, maps) = bytes.split_at(width);
        assert(id@.len() == width && id@ + maps@ =~= bytes@);
    }
}

fn plain(marker: Option<&[u8]>, sparse: bool, unnamed: bool)
{
    let result = extension::admit(unnamed, sparse, None, marker, 20);
    assert(result != Ok(false));
    assert(unnamed ==> result == Err(Failure::Invalid));
    assert(result == Ok(true) <==> !unnamed && (!sparse || marker is Some) &&
        (marker is None || marker->Some_0@.len() == 0));
}

fn precedence(link: &[u8], marker: &[u8], width: usize)
    requires link@.len() < width, marker@.len() > 0,
{
    let unsupported = extension::admit(true, true, Some(link), Some(marker), width);
    let missing = extension::admit(true, true, None, Some(marker), width);
    assert(unsupported == Err(Failure::SparsePayload));
    assert(missing == Err(Failure::Invalid));
}
}
