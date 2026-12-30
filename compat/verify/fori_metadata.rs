//! F81: post-parse extension selection and split monitor deferral.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
#[path = "../../crates/fori/index/src/sections.rs"]
mod sections;
#[path = "../../crates/fori/index/src/envelope.rs"]
mod envelope;
#[path = "../../crates/fori/index/src/metadata.rs"]
mod metadata;
#[path = "../../crates/fori/index/src/bitmap/marker.rs"]
mod marker;
#[path = "../../crates/fori/index/src/bitmap/frame.rs"]
mod frame;
#[path = "../../crates/fori/index/src/bitmap/expand.rs"]
mod expand;
#[path = "../../crates/fori/index/src/bitmap/decode.rs"]
mod decode;
#[path = "../../crates/fori/index/src/bitmap/fsmn.rs"]
mod fsmn;
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
mod monitor_admission;
mod retained_rows;
use retained_rows::{find, resolve};
use dispatch::Extension;
use extension::Failure;
use metadata::view;
use vstd::prelude::*;
verus! {
spec fn selected(s: Seq<u8>, width: usize, unnamed: bool, sparse: bool) -> Result<Option<Seq<u8>>, Failure> {
    let link = find(s, [b'l', b'i', b'n', b'k']);
    let marker = find(s, [b's', b'd', b'i', b'r']);
    if (unnamed && link is None) || (sparse && marker is None) { Err(Failure::Invalid) }
    else if marker is Some && marker->Some_0.len() > 0 { Err(Failure::SparsePayload) }
    else if link is Some {
        if link->Some_0.len() < width { Err(Failure::Invalid) } else { Ok(None) }
    } else { Ok(find(s, [b'F', b'S', b'M', b'N'])) }
}

fn select<'a>(image: &'a [u8], body: usize, rest: &[u8], rows: &[Extension],
    width: usize, unnamed: bool, sparse: bool) -> (ret: Result<Option<&'a [u8]>, Failure>)
    requires rest.len() <= body <= image.len(),
        rest@ == image@.subrange(body - rest.len(), body as int),
        sections::parse(rest@, body, Seq::empty()) == Ok(rows@),
    ensures match ret {
        Ok(value) => selected(rest@, width, unnamed, sparse) == Ok(view(value)),
        Err(e) => selected(rest@, width, unnamed, sparse) == Err(e),
    },
{
    let result = metadata::monitor(image, rows, unnamed, sparse, width);
    proof {
        let link = [b'l', b'i', b'n', b'k'];
        let marker = [b's', b'd', b'i', b'r'];
        let monitor = [b'F', b'S', b'M', b'N'];
        resolve(image@, body, rest@, Seq::empty(), rows@, link);
        resolve(image@, body, rest@, Seq::empty(), rows@, marker);
        resolve(image@, body, rest@, Seq::empty(), rows@, monitor);
        let base = find(rest@, link);
        let directory = find(rest@, marker);
        if (unnamed && base is None) || (sparse && directory is None) {
            assert(result == Err(Failure::Invalid));
        } else if directory is Some && directory->Some_0.len() > 0 {
            assert(result == Err(Failure::SparsePayload));
        } else if base is Some {
            assert(result == if base->Some_0.len() < width { Err(Failure::Invalid) } else { Ok(None) });
        } else {
            assert(result is Ok && view(result->Ok_0) == find(rest@, monitor));
        }
    }
    result
}

// Selection alone needs no assumptions about the bitmap callbacks.
fn check(image: &[u8], width: usize, consumed: usize, unnamed: bool, sparse: bool) {
    let Ok(e) = envelope::read(image, width) else { return };
    let Some((_, rest)) = e.rows.split_at_checked(consumed) else { return };
    let body = e.body.len();
    let Ok((end, rows)) = envelope::finish(body, rest) else { return };
    assert(rest@ =~= image@.subrange(end as int, body as int));
    let _ = select(image, body, rest, &rows, width, unnamed, sparse);
}
}
