//! F17: index name spans and row boundaries.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/name.rs"]
mod name;
use vstd::prelude::*;

verus! {
fn plain(data: &[u8], header: usize, len: usize)
    requires header + data@.len() <= usize::MAX,
{
    if let Some(rest) = name::next(data, header, len) {
        let ghost end = data@.len() - rest@.len();
        assert(len < end <= len + 8);
        assert((header + end) % 8 == 0);
        assert((header + len) % 8 == 0 ==> end == len + 8);
        assert(data@[len as int] == 0);
        let path = name::path(data, 0, len);
        assert(path is Some);
        assert((path->Some_0)@ + data@.subrange(len as int, end) + rest@ == data@);
    }
}

fn unpadded(data: &[u8], header: usize, len: usize, at: usize)
    requires
        header + data@.len() <= usize::MAX,
        len <= at < data@.len(), at < len + 8 - (header + len) % 8,
        data@[at as int] != 0,
{
    let rest = name::next(data, header, len);
    assert(rest is None);
}

fn compressed(names: &[u8], previous: usize, strip: usize, suffix: &[u8], limit: usize)
    requires strip <= previous <= names@.len() <= limit, limit <= u32::MAX,
{
    let used = names.len();
    let keep = previous - strip;
    if let Ok((prefix, len)) = name::expanded(used, previous, keep, suffix.len(), limit) {
        let bytes = name::path(names, prefix.start, keep);
        assert(prefix.end == used - strip);
        assert(bytes is Some);
        assert((bytes->Some_0)@ == names@.subrange(used - previous, used - strip));
        assert(((bytes->Some_0)@ + suffix@).len() == len);
        assert(used + len <= u32::MAX);
    }
}
}
