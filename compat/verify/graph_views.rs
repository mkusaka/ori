//! Supply search callbacks by slicing an arbitrary graph image at its OIDL chunk.
use super::{bounds, row};
use vstd::prelude::*;

verus! {
pub(super) open spec fn image(file: Seq<u8>, base: usize, ids: Seq<u8>) -> bool {
    &&& base + ids.len() <= file.len() <= usize::MAX
    &&& ids == file.subrange(base as int, base + ids.len())
}

pub(super) proof fn fits(i: int, n: int, w: int)
    requires 0 <= i < n, w == 20 || w == 32,
    ensures (i+1)*w <= n*w,
{
    if w == 20 { assert((i+1)*20 <= n*20); } else { assert((i+1)*32 <= n*32); }
}

fn slice(file: &[u8], a: usize, b: usize) -> (r: &[u8])
    requires a <= b <= file@.len(),
    ensures r@ == file@.subrange(a as int,b as int),
{
    let (prefix, _) = file.split_at(b);
    let (_, data) = prefix.split_at(a);
    assert(data@ =~= file@.subrange(a as int,b as int));
    data
}

pub(super) fn window<'a>(file: &'a [u8], base: usize, ids: &[u8], w: usize, l: usize, h: usize, paged: bool)
    -> (r: Option<&'a [u8]>)
    requires image(file@,base,ids@), l < h, h*w <= ids@.len(), w == 20 || w == 32,
    ensures r is Some ==> r->Some_0@ == ids@.subrange(l*w,h*w),
        r is Some <==> !paged || (base+l*w)/4096 == (base+(h-1)*w)/4096,
{
    let chunk = base..base+ids.len();
    assert(0 <= l*w < h*w && (h-1)*w == h*w-w) by {
        if w == 20 { assert(l*20 < h*20); } else { assert(l*32 < h*32); }
    }
    let span = bounds::window(&chunk,l..h,w,paged)?;
    if paged {
        let limit = bounds::record_limit(span.start);
        assert(span.end - span.start <= limit);
    }
    let data = slice(file,span.start,span.end);
    assert(data@ =~= ids@.subrange(l*w,h*w));
    Some(data)
}

pub(super) fn one<'a>(file: &'a [u8], base: usize, ids: &[u8], w: usize, i: usize) -> (data: &'a [u8])
    requires image(file@,base,ids@), (i+1)*w <= ids@.len(), w == 20 || w == 32,
    ensures data@ == row(ids@,w as int,i as int), data@.len() == w,
{
    let chunk = base..base+ids.len();
    assert(0 <= i*w && (i+1)*w == i*w+w);
    let span = bounds::row(&chunk,i,w).unwrap();
    let limit = bounds::record_limit(span.start);
    assert(span.end - span.start <= limit);
    let data = slice(file,span.start,span.end);
    assert(data@ =~= row(ids@,w as int,i as int));
    data
}
}
