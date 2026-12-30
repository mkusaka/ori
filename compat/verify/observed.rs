//! F125: derive the restart reader's observations from the same scan as the extension cut.
use super::{envelope, metadata, partition, plain_projection, restart_lookup, retained_rows,
    storage, v4_fields, Row};
use vstd::prelude::*;

verus! {

spec fn measured(body: Seq<u8>, input: &[u8], width: u8, version: u32, limit: usize,
    offsets: Seq<usize>, rest: &[u8]) -> bool {
    if version == 4 {
        v4_fields::measured(input, width, limit, offsets, rest)
    } else {
        exists|rows: Seq<Row>| #[trigger] partition(input@, width, rows, rest@) && rows.len() == offsets.len() &&
            forall|j: int| 0 <= j < offsets.len() ==> #[trigger] offsets[j] == body.len() - rows[j].1
    }
}

fn image(bytes: &[u8], width: u8) {
    let Ok(e) = envelope::read(bytes, width as usize) else { return };
    let Some(limit) = storage::budget(e.body.len()) else { return };
    assert(e.rows@ =~= e.body@.skip(12));
    let scan = if e.version == 4 {
        v4_fields::positions(e.rows, width, e.count, limit)
    } else {
        plain_projection::positions(e.body, e.rows, width, e.count)
    };
    let Some((offsets, rest)) = scan else { return };
    let body = e.body.len();
    let Ok((cut, rows)) = envelope::finish(body, rest) else { return };
    let tag = [b'I', b'E', b'O', b'T'];
    let selected = metadata::get(bytes, &rows, &tag);
    proof {
        assert(rest@ =~= bytes@.subrange(cut as int, body as int));
        retained_rows::resolve(bytes@, body, rest@, Seq::empty(), rows@, tag);
        assert(metadata::view(selected) == retained_rows::find(rest@, tag));
    }
    let Some(data) = selected else { return };
    let Some(starts) = restart_lookup::checked(data, &offsets) else { return };
    assert(offsets.len() == envelope::be(bytes@, 8));
    assert(measured(e.body@, e.rows, width, e.version, limit, offsets@, rest));
    assert(restart_lookup::aligned(retained_rows::find(rest@, tag)->Some_0, offsets@, starts@));
}
}
