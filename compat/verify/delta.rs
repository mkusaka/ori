//! E29 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source files.

#![feature(proc_macro_hygiene)]

use vstd::prelude::*;

#[path = "../../crates/gitcore/src/patch_delta/apply.rs"]
mod apply;
#[path = "../../crates/gitcore/src/diff_delta/create.rs"]
mod create;
#[path = "../../crates/gitcore/src/diff_delta/index.rs"]
mod index;

verus! {

global size_of usize == 8;

// The header of a delta

/// Reads a size as `hdr_size()` does, of which `size` was read and `i` bits are done. `None` if it does not fit.
pub open spec fn header_from(delta: Seq<u8>, pos: int, size: usize, i: u32) -> Option<(usize, int)>
    decreases delta.len() - pos,
{
    let cmd = if 0 <= pos < delta.len() { delta[pos] as usize } else { 0 };
    let bits = cmd & 0x7f;
    if i >= 64 || (bits << i) >> i != bits {
        None
    } else if cmd & 0x80 == 0 || pos + 1 >= delta.len() {
        Some((size | (bits << i), pos + 1))
    } else {
        header_from(delta, pos + 1, size | (bits << i), (i + 7) as u32)
    }
}

/// Both sizes can be read, and the first one is that of `src`.
pub open spec fn has_header(src: Seq<u8>, delta: Seq<u8>) -> bool {
    match header_from(delta, 0, 0, 0) {
        Some((size, pos)) => size == src.len() && header_from(delta, pos, 0, 0) is Some,
        None => false,
    }
}

// The instructions

/// The bytes that the parameters of a copy take whose bits are below `end`.
pub open spec fn params(cmd: u8, end: int) -> int {
    let here = |bit: u8| if bit < end && cmd & bit != 0 { 1int } else { 0 };
    here(0x01) + here(0x02) + here(0x04) + here(0x08) + here(0x10) + here(0x20) + here(0x40)
}

/// The byte at `at`, if the bit says that it is there.
pub open spec fn param_at(delta: Seq<u8>, cmd: u8, bit: u8, at: int) -> int {
    if cmd & bit == 0 { 0 } else { delta[at] as int }
}

/// The parameters begin at `at`.
pub open spec fn param(delta: Seq<u8>, cmd: u8, bit: u8, at: int) -> int {
    param_at(delta, cmd, bit, at + params(cmd, bit as int))
}

pub open spec fn copy_offset(delta: Seq<u8>, cmd: u8, at: int) -> int {
    param(delta, cmd, 0x01, at) + 0x100 * param(delta, cmd, 0x02, at) + 0x10000 * param(delta, cmd, 0x04, at)
        + 0x1000000 * param(delta, cmd, 0x08, at)
}

pub open spec fn copy_size(delta: Seq<u8>, cmd: u8, at: int) -> int {
    let size = param(delta, cmd, 0x10, at) + 0x100 * param(delta, cmd, 0x20, at) + 0x10000 * param(delta, cmd, 0x40, at);
    if size == 0 { 0x10000 } else { size }
}

/// Where the instruction behind the one at `pos` begins.
pub open spec fn next(delta: Seq<u8>, pos: int) -> int {
    let cmd = delta[pos];
    pos + 1 + if cmd & 0x80 != 0 { params(cmd, 0x80) } else { cmd as int }
}

/// What the instruction at `pos` gives, if it is within `end`. This is the meaning of a delta, see gitformat-pack.
pub open spec fn instruction(src: Seq<u8>, delta: Seq<u8>, pos: int, end: int) -> Option<Seq<u8>> {
    let cmd = delta[pos];
    if next(delta, pos) > end || cmd == 0 {
        None
    } else if cmd & 0x80 != 0 {
        let (offset, size) = (copy_offset(delta, cmd, pos + 1), copy_size(delta, cmd, pos + 1));
        if offset + size > src.len() { None } else { Some(src.subrange(offset, offset + size)) }
    } else {
        Some(delta.subrange(pos + 1, pos + 1 + cmd))
    }
}

/// What the instructions from `pos` to `end` give.
pub open spec fn run(src: Seq<u8>, delta: Seq<u8>, pos: int, end: int) -> Option<Seq<u8>>
    decreases end - pos,
    via next_is_behind
{
    if pos >= end || pos < 0 {
        if pos == end { Some(Seq::empty()) } else { None }
    } else {
        match instruction(src, delta, pos, end) {
            Some(first) => match run(src, delta, next(delta, pos), end) {
                Some(rest) => Some(first + rest),
                None => None,
            },
            None => None,
        }
    }
}

#[via_fn]
proof fn next_is_behind(src: Seq<u8>, delta: Seq<u8>, pos: int, end: int) {
}

pub open spec fn gives(result: Option<Seq<u8>>, size: int) -> bool {
    result is Some && result.unwrap().len() == size
}

/// Between two instructions of `apply()`: `left` bytes are still to come.
pub open spec fn applying(src: Seq<u8>, delta: Seq<u8>, start: int, size: int, old: Seq<u8>, pos: int, left: int, out: Seq<u8>) -> bool {
    let done = out.skip(old.len() as int);
    let (all, rest) = (run(src, delta, start, delta.len() as int), run(src, delta, pos, delta.len() as int));
    &&& out.len() >= old.len()
    &&& out == old + done
    &&& done.len() + left == size
    &&& 0 <= left
    &&& all is Some <==> rest is Some
    &&& all is Some ==> all.unwrap() == done + rest.unwrap()
}

pub broadcast proof fn apply_begins(src: Seq<u8>, delta: Seq<u8>, start: int, size: int, old: Seq<u8>)
    requires
        size >= 0,
    ensures
        #[trigger] applying(src, delta, start, size, old, start, size, old),
{
    assert(old.skip(old.len() as int) =~= Seq::empty());
    assert(old =~= old + Seq::empty());
    let all = run(src, delta, start, delta.len() as int);
    if all is Some {
        assert(all.unwrap() =~= Seq::empty() + all.unwrap());
    }
}

pub broadcast proof fn apply_goes_on(
    src: Seq<u8>, delta: Seq<u8>, start: int, size: int, old: Seq<u8>, pos: int, left: int, out: Seq<u8>, pos2: int, left2: int, out2: Seq<u8>,
)
    requires
        #[trigger] applying(src, delta, start, size, old, pos, left, out),
        0 <= pos < delta.len(),
        pos2 == next(delta, pos),
        instruction(src, delta, pos, delta.len() as int) is Some,
        out2 =~= out + instruction(src, delta, pos, delta.len() as int).unwrap(),
        left2 == left - instruction(src, delta, pos, delta.len() as int).unwrap().len(),
        left2 >= 0,
    ensures
        #[trigger] applying(src, delta, start, size, old, pos2, left2, out2),
{
    let piece = instruction(src, delta, pos, delta.len() as int).unwrap();
    let n = old.len() as int;
    assert(out2.skip(n) =~= out.skip(n) + piece);
    assert(out2 =~= old + out2.skip(n));
    let rest = run(src, delta, pos2, delta.len() as int);
    if rest is Some {
        assert(out.skip(n) + (piece + rest.unwrap()) =~= out2.skip(n) + rest.unwrap());
    }
}

/// A parameter is put in front of the others.
pub broadcast proof fn or_is_sum(a: usize, b: usize, s: usize)
    requires
        b < 0x100,
        s == 8 && a < 0x100 || s == 16 && a < 0x10000 || s == 24 && a < 0x1000000,
    ensures
        #[trigger] (a | (b << s)) == a + b * (if s == 8 { 0x100int } else if s == 16 { 0x10000 } else { 0x1000000 }),
{
    assert(a < 0x100 && b < 0x100 ==> a | (b << 8usize) == a + b * 0x100) by (bit_vector);
    assert(a < 0x10000 && b < 0x100 ==> a | (b << 16usize) == a + b * 0x10000) by (bit_vector);
    assert(a < 0x1000000 && b < 0x100 ==> a | (b << 24usize) == a + b * 0x1000000) by (bit_vector);
}

/// The bits of a command.
pub broadcast proof fn bits_of_command(cmd: u8)
    ensures
        #![trigger cmd & 0x80]
        cmd & 0x80 != 0 <==> cmd >= 0x80,
{
    assert(cmd & 0x80 != 0 <==> cmd >= 0x80) by (bit_vector);
}

pub broadcast group apply_laws {
    apply_begins,
    apply_goes_on,
    or_is_sum,
    bits_of_command,
}

// The encoder

/// A size in the header: seven bits at a time, the lowest ones first.
pub open spec fn encoded(l: usize) -> Seq<u8>
    decreases l,
    via rest_is_less
{
    if l < 0x80 { seq![l as u8] } else { seq![((l & 0x7f) as u8) | 0x80] + encoded(l >> 7usize) }
}

#[via_fn]
proof fn rest_is_less(l: usize) {
    assert(l >= 0x80 ==> l >> 7usize < l) by (bit_vector);
}

pub open spec fn header(src: int, trg: int) -> Seq<u8> {
    encoded(src as usize) + encoded(trg as usize)
}

/// `delta` has the sizes of both, and its instructions give `trg`.
pub open spec fn is_delta(src: Seq<u8>, trg: Seq<u8>, delta: Seq<u8>) -> bool {
    let start = header(src.len() as int, trg.len() as int).len() as int;
    &&& start < delta.len()
    &&& delta.take(start) == header(src.len() as int, trg.len() as int)
    &&& run(src, delta, start, delta.len() as int) == Some(trg)
}

/// The first `data` bytes of `trg` are done, of which the last `inscnt` stand behind a count that is not filled in yet.
pub open spec fn writing(src: Seq<u8>, trg: Seq<u8>, out: Seq<u8>, data: int, inscnt: int) -> bool {
    let start = header(src.len() as int, trg.len() as int).len() as int;
    let end = out.len() - if inscnt > 0 { inscnt + 1 } else { 0 };
    &&& 0 <= inscnt <= data <= trg.len()
    &&& start <= end
    &&& out.take(start) == header(src.len() as int, trg.len() as int)
    &&& run(src, out, start, end) == Some(trg.take(data - inscnt))
    &&& out.skip(out.len() - inscnt) == trg.subrange(data - inscnt, data)
}

/// Snapshot of the encoder's buffer, target cursor and pending literal count at the size check.
pub type Progress = (Seq<u8>, int, int);

pub open spec fn exceeded(src: Seq<u8>, trg: Seq<u8>, limit: usize, progress: Progress) -> bool {
    let (out, data, pending) = progress;
    &&& limit != 0
    &&& out.len() > limit
    &&& pending < 127
    &&& writing(src, trg, out, data, pending)
}

pub open spec fn matched(src: Seq<u8>, trg: Seq<u8>, moff: int, data: int, msize: int) -> bool {
    &&& 0 <= moff && 0 <= data && 0 <= msize
    &&& moff + msize <= src.len()
    &&& data + msize <= trg.len()
    &&& src.subrange(moff, moff + msize) == trg.subrange(data, data + msize)
}

/// `new` has one instruction more, which copies `msize` bytes from `moff`.
pub open spec fn copies(old: Seq<u8>, new: Seq<u8>, moff: int, msize: int) -> bool {
    let (at, end) = (old.len() as int, new.len() as int);
    &&& at < end
    &&& new.take(at) == old
    &&& next(new, at) == end
    &&& new[at] >= 0x80
    &&& copy_offset(new, new[at], at + 1) == moff
    &&& copy_size(new, new[at], at + 1) == msize
}

/// Only the bytes from `pos` to `end` count.
proof fn same_run(src: Seq<u8>, a: Seq<u8>, b: Seq<u8>, pos: int, end: int)
    requires
        0 <= pos <= end <= a.len(),
        end <= b.len(),
        a.subrange(pos, end) == b.subrange(pos, end),
    ensures
        run(src, a, pos, end) == run(src, b, pos, end),
    decreases end - pos,
{
    if pos < end {
        assert forall|i: int| pos <= i < end implies #[trigger] a[i] == b[i] by {
            assert(a.subrange(pos, end)[i - pos] == a[i] && b.subrange(pos, end)[i - pos] == b[i]);
        }
        let cmd = a[pos];
        assert(cmd == b[pos]);
        let n = next(a, pos);
        if n <= end {
            assert(a.subrange(n, end) =~= b.subrange(n, end));
            same_run(src, a, b, n, end);
            if cmd & 0x80 == 0 {
                assert(a.subrange(pos + 1, n) =~= b.subrange(pos + 1, n));
            }
        }
    }
}

/// One instruction more at the end.
proof fn run_and_one(src: Seq<u8>, delta: Seq<u8>, pos: int, mid: int, end: int)
    requires
        0 <= pos <= mid < end <= delta.len(),
        run(src, delta, pos, mid) is Some,
        instruction(src, delta, mid, end) is Some,
        next(delta, mid) == end,
    ensures
        run(src, delta, pos, end) == Some(run(src, delta, pos, mid).unwrap() + instruction(src, delta, mid, end).unwrap()),
    decreases mid - pos,
{
    let last = instruction(src, delta, mid, end).unwrap();
    if pos == mid {
        assert(run(src, delta, end, end) == Some(Seq::<u8>::empty()));
        assert(last + Seq::<u8>::empty() =~= last);
        assert(Seq::<u8>::empty() + last =~= last);
    } else {
        let n = next(delta, pos);
        assert(instruction(src, delta, pos, mid) is Some);
        assert(instruction(src, delta, pos, end) == instruction(src, delta, pos, mid));
        run_and_one(src, delta, n, mid, end);
        let (first, rest) = (instruction(src, delta, pos, mid).unwrap(), run(src, delta, n, mid).unwrap());
        assert(first + (rest + last) =~= (first + rest) + last);
    }
}

pub broadcast proof fn literals_begin(src: Seq<u8>, trg: Seq<u8>, out: Seq<u8>, data: int)
    requires
        0 < data <= trg.len(),
        out =~= header(src.len() as int, trg.len() as int).push(0) + trg.take(data),
    ensures
        #[trigger] writing(src, trg, out, data, data),
{
    let head = header(src.len() as int, trg.len() as int);
    assert(out.take(head.len() as int) =~= head);
    assert(trg.take(0) =~= Seq::empty());
    assert(out.skip(out.len() - data) =~= trg.subrange(0, data));
}

pub broadcast proof fn literal_added(src: Seq<u8>, trg: Seq<u8>, out: Seq<u8>, data: int, inscnt: int, out2: Seq<u8>, data2: int, inscnt2: int)
    requires
        #[trigger] writing(src, trg, out, data, inscnt),
        data < trg.len(),
        data2 == data + 1,
        inscnt2 == inscnt + 1,
        out2 =~= (if inscnt == 0 { out.push(0) } else { out }).push(trg[data]),
    ensures
        #[trigger] writing(src, trg, out2, data2, inscnt2),
{
    let start = header(src.len() as int, trg.len() as int).len() as int;
    let end = out.len() - if inscnt > 0 { inscnt + 1 } else { 0 };
    assert(out2.take(start) =~= out.take(start));
    assert(out.subrange(start, end) =~= out2.subrange(start, end));
    same_run(src, out, out2, start, end);
    assert(out2.skip(out2.len() - inscnt2) =~= out.skip(out.len() - inscnt).push(trg[data]));
    assert(trg.subrange(data - inscnt, data2) =~= trg.subrange(data - inscnt, data).push(trg[data]));
}

pub broadcast proof fn literals_ended(src: Seq<u8>, trg: Seq<u8>, out: Seq<u8>, data: int, inscnt: int, out2: Seq<u8>)
    requires
        #[trigger] writing(src, trg, out, data, inscnt),
        0 < inscnt <= 0x7f,
        out2 == out.update(out.len() - inscnt - 1, inscnt as u8),
    ensures
        #[trigger] writing(src, trg, out2, data, 0),
{
    let start = header(src.len() as int, trg.len() as int).len() as int;
    let end = out.len() - inscnt - 1;
    let cmd = inscnt as u8;
    assert(out2.take(start) =~= out.take(start));
    assert(out.subrange(start, end) =~= out2.subrange(start, end));
    same_run(src, out, out2, start, end);
    bits_of_command(cmd);
    assert(out2.subrange(end + 1, out2.len() as int) =~= out.skip(out.len() - inscnt));
    run_and_one(src, out2, start, end, out2.len() as int);
    assert(trg.take(data) =~= trg.take(data - inscnt) + trg.subrange(data - inscnt, data));
    assert(out2.skip(out2.len() as int) =~= trg.subrange(data, data));
}

pub broadcast proof fn one_byte_back(src: Seq<u8>, trg: Seq<u8>, out: Seq<u8>, data: int, inscnt: int, out2: Seq<u8>, data2: int, inscnt2: int)
    requires
        #[trigger] writing(src, trg, out, data, inscnt),
        0 < inscnt,
        data2 == data - 1,
        inscnt2 == inscnt - 1,
        out2 =~= if inscnt == 1 { out.take(out.len() - 2) } else { out.take(out.len() - 1) },
    ensures
        #[trigger] writing(src, trg, out2, data2, inscnt2),
{
    let start = header(src.len() as int, trg.len() as int).len() as int;
    let end = out.len() - inscnt - 1;
    assert(out2.take(start) =~= out.take(start));
    assert(out.subrange(start, end) =~= out2.subrange(start, end));
    same_run(src, out, out2, start, end);
    if inscnt == 1 {
        assert(out2.skip(out2.len() as int) =~= trg.subrange(data2, data2));
    } else {
        assert(out2.skip(out2.len() - inscnt2) =~= out.skip(out.len() - inscnt).take(inscnt2));
        assert(trg.subrange(data - inscnt, data2) =~= trg.subrange(data - inscnt, data).take(inscnt2));
    }
}

pub broadcast proof fn copy_added(src: Seq<u8>, trg: Seq<u8>, out: Seq<u8>, data: int, out2: Seq<u8>, data2: int, moff: int, msize: int)
    requires
        #[trigger] writing(src, trg, out, data, 0),
        0 < msize,
        data2 == data + msize,
        #[trigger] matched(src, trg, moff, data, msize),
        copies(out, out2, moff, msize),
    ensures
        #[trigger] writing(src, trg, out2, data2, 0),
{
    let start = header(src.len() as int, trg.len() as int).len() as int;
    let (end, end2) = (out.len() as int, out2.len() as int);
    assert(out2.take(start) =~= out2.take(end).take(start));
    assert(out.subrange(start, end) =~= out2.take(end).subrange(start, end));
    assert(out2.subrange(start, end) =~= out2.take(end).subrange(start, end));
    same_run(src, out, out2, start, end);
    bits_of_command(out2[end]);
    run_and_one(src, out2, start, end, end2);
    assert(trg.take(data2) =~= trg.take(data) + trg.subrange(data, data2));
    assert(out2.skip(end2) =~= trg.subrange(data2, data2));
}

pub broadcast proof fn writing_ends(src: Seq<u8>, trg: Seq<u8>, out: Seq<u8>, data: int)
    requires
        #[trigger] writing(src, trg, out, data, 0),
        data == trg.len(),
        data > 0,
    ensures
        #[trigger] is_delta(src, trg, out),
{
    assert(trg.take(data) =~= trg);
}

pub broadcast proof fn nothing_matched(src: Seq<u8>, trg: Seq<u8>, moff: int, data: int, msize: int)
    requires
        0 <= moff <= src.len(),
        0 <= data <= trg.len(),
        msize == 0,
    ensures
        #[trigger] matched(src, trg, moff, data, msize),
{
    assert(src.subrange(moff, moff) =~= trg.subrange(data, data));
}

/// A part of a match, or one byte more in front.
pub broadcast proof fn other_match(src: Seq<u8>, trg: Seq<u8>, moff: int, data: int, msize: int, moff2: int, data2: int, msize2: int)
    requires
        #[trigger] matched(src, trg, moff, data, msize),
        moff2 - moff == data2 - data,
        msize2 >= 0,
        data <= data2 && data2 + msize2 <= data + msize
            || data2 == data - 1 && data2 + msize2 == data + msize && moff2 >= 0 && data2 >= 0 && src[moff2] == trg[data2],
    ensures
        #[trigger] matched(src, trg, moff2, data2, msize2),
{
    let (a, b) = (src.subrange(moff, moff + msize), trg.subrange(data, data + msize));
    let (a2, b2) = (src.subrange(moff2, moff2 + msize2), trg.subrange(data2, data2 + msize2));
    assert forall|i: int| 0 <= i < msize2 implies #[trigger] a2[i] == b2[i] by {
        let k = data2 + i - data;
        if k >= 0 {
            assert(a[k] == b[k]);
        }
    }
    assert(a2 =~= b2);
}

pub proof fn prefix_is_matched(src: Seq<u8>, trg: Seq<u8>, moff: int, data: int, size: int, msize: int)
    requires
        0 <= moff && moff + size <= src.len(),
        0 <= data && data + size <= trg.len(),
        0 <= msize <= size,
        src.subrange(moff, moff + size).take(msize) == trg.subrange(data, data + size).take(msize),
    ensures
        matched(src, trg, moff, data, msize),
{
    assert(src.subrange(moff, moff + msize) =~= src.subrange(moff, moff + size).take(msize));
    assert(trg.subrange(data, data + msize) =~= trg.subrange(data, data + size).take(msize));
}

// The bytes of a copy

pub open spec fn byte_of(x: usize, shift: usize) -> u8 {
    ((x >> shift) & 0xff) as u8
}

pub broadcast proof fn bit_of_param(cmd: u8, bit: u8)
    requires
        bit == 0x01 || bit == 0x02 || bit == 0x04 || bit == 0x08 || bit == 0x10 || bit == 0x20,
    ensures
        #![trigger cmd | bit]
        (cmd | bit) & 0x01 != 0 <==> cmd & 0x01 != 0 || bit == 0x01,
        (cmd | bit) & 0x02 != 0 <==> cmd & 0x02 != 0 || bit == 0x02,
        (cmd | bit) & 0x04 != 0 <==> cmd & 0x04 != 0 || bit == 0x04,
        (cmd | bit) & 0x08 != 0 <==> cmd & 0x08 != 0 || bit == 0x08,
        (cmd | bit) & 0x10 != 0 <==> cmd & 0x10 != 0 || bit == 0x10,
        (cmd | bit) & 0x20 != 0 <==> cmd & 0x20 != 0 || bit == 0x20,
        (cmd | bit) & 0x40 != 0 <==> cmd & 0x40 != 0,
        (cmd | bit) & 0x80 != 0 <==> cmd & 0x80 != 0,
{
    assert(bit == 0x01 || bit == 0x02 || bit == 0x04 || bit == 0x08 || bit == 0x10 || bit == 0x20 ==> {
        &&& ((cmd | bit) & 0x01 != 0 <==> cmd & 0x01 != 0 || bit == 0x01)
        &&& ((cmd | bit) & 0x02 != 0 <==> cmd & 0x02 != 0 || bit == 0x02)
        &&& ((cmd | bit) & 0x04 != 0 <==> cmd & 0x04 != 0 || bit == 0x04)
        &&& ((cmd | bit) & 0x08 != 0 <==> cmd & 0x08 != 0 || bit == 0x08)
        &&& ((cmd | bit) & 0x10 != 0 <==> cmd & 0x10 != 0 || bit == 0x10)
        &&& ((cmd | bit) & 0x20 != 0 <==> cmd & 0x20 != 0 || bit == 0x20)
        &&& ((cmd | bit) & 0x40 != 0 <==> cmd & 0x40 != 0)
        &&& ((cmd | bit) & 0x80 != 0 <==> cmd & 0x80 != 0)
    }) by (bit_vector);
}

pub broadcast proof fn fits_a_byte(x: usize)
    ensures
        #[trigger] (x & 0xff) <= 0xff,
{
    assert(x & 0xff <= 0xff) by (bit_vector);
}

pub broadcast proof fn fits_seven_bits(x: usize)
    ensures
        #[trigger] (x & 0x7f) <= 0x7f,
{
    assert(x & 0x7f <= 0x7f) by (bit_vector);
}

pub broadcast proof fn rest_of_size(x: usize)
    ensures
        #![trigger x >> 7usize]
        x >= 0x80 ==> x >> 7usize < x,
{
    assert(x >= 0x80 ==> x >> 7usize < x) by (bit_vector);
}

pub broadcast proof fn low_32_bits(x: usize)
    ensures
        #[trigger] (x & 0xffff_ffff) <= x,
{
    assert(x & 0xffff_ffff <= x) by (bit_vector);
}

proof fn bytes_of_offset(x: usize)
    requires
        x <= 0xffff_ffff,
    ensures
        (x & 0xff) + 0x100 * ((x >> 8usize) & 0xff) + 0x10000 * ((x >> 16usize) & 0xff) + 0x1000000 * ((x >> 24usize) & 0xff) == x,
{
    assert(x <= 0xffff_ffff ==> add(add(add(x & 0xff, mul(0x100, (x >> 8usize) & 0xff)), mul(0x10000, (x >> 16usize) & 0xff)),
        mul(0x1000000, (x >> 24usize) & 0xff)) == x) by (bit_vector);
    assert(x & 0xff <= 0xff && (x >> 8usize) & 0xff <= 0xff && (x >> 16usize) & 0xff <= 0xff && (x >> 24usize) & 0xff <= 0xff) by (bit_vector);
}

proof fn bytes_of_size(x: usize)
    requires
        x <= 0x10000,
    ensures
        (x & 0xff) + 0x100 * ((x >> 8usize) & 0xff) == if x == 0x10000 { 0 } else { x as int },
{
    assert(x <= 0x10000 ==> add(x & 0xff, mul(0x100, (x >> 8usize) & 0xff)) == if x == 0x10000 { 0 } else { x }) by (bit_vector);
    assert(x & 0xff <= 0xff && (x >> 8usize) & 0xff <= 0xff) by (bit_vector);
}

/// `out` with one more parameter, if it is not zero.
pub open spec fn with_param(out: Seq<u8>, byte: u8) -> Seq<u8> {
    if byte != 0 { out.push(byte) } else { out }
}

pub proof fn copy_is_right(old: Seq<u8>, new: Seq<u8>, cmd: u8, moff: usize, msize: usize)
    requires
        moff <= 0xffff_ffff,
        1 <= msize <= 0x10000,
        ({
            let (b0, b1, b2, b3) = ((moff & 0xff) as u8, byte_of(moff, 8), byte_of(moff, 16), byte_of(moff, 24));
            let (s0, s1) = ((msize & 0xff) as u8, byte_of(msize, 8));
            &&& new =~= with_param(with_param(with_param(with_param(with_param(with_param(old.push(0), b0), b1), b2), b3), s0), s1).update(
                old.len() as int,
                cmd,
            )
            &&& cmd & 0x01 != 0 <==> b0 != 0
            &&& cmd & 0x02 != 0 <==> b1 != 0
            &&& cmd & 0x04 != 0 <==> b2 != 0
            &&& cmd & 0x08 != 0 <==> b3 != 0
            &&& cmd & 0x10 != 0 <==> s0 != 0
            &&& cmd & 0x20 != 0 <==> s1 != 0
            &&& cmd & 0x40 == 0
            &&& cmd & 0x80 != 0
        }),
    ensures
        copies(old, new, moff as int, msize as int),
{
    broadcast use {bits_of_command, fits_a_byte};

    bytes_of_offset(moff);
    bytes_of_size(msize);
    assert(new.take(old.len() as int) =~= old);
}

pub broadcast group create_laws {
    literals_begin,
    literal_added,
    literals_ended,
    one_byte_back,
    copy_added,
    writing_ends,
    nothing_matched,
    other_match,
    bit_of_param,
    fits_a_byte,
    fits_seven_bits,
    rest_of_size,
    low_32_bits,
    bucket_is_there,
}

// Trusted here, and shown with Kani: `e29_hash_has_31_bits`.

#[verifier::external_body]
pub fn rabin(val: u32, c: u8) -> (ret: u32)
    requires
        val < 0x8000_0000,
    ensures
        ret < 0x8000_0000,
{
    unimplemented!()
}

#[verifier::external_body]
pub fn rabin_without(val: u32, c: u8) -> (ret: u32)
    requires
        val < 0x8000_0000,
    ensures
        ret < 0x8000_0000,
{
    unimplemented!()
}

// The index

pub type Unpacked = Seq<index::UnpackedIndexEntry>;

/// The end of a list, or an entry.
pub open spec fn inside(u: Unpacked, e: u32) -> bool {
    e == index::NONE || e < u.len()
}

pub open spec fn bucket_of(u: Unpacked, e: u32, mask: u32) -> u32 {
    u[e as int].entry.val & mask
}

/// Each entry is linked to an earlier one of the same bucket, or is the last one.
pub open spec fn linked(u: Unpacked, mask: u32) -> bool {
    &&& u.len() < 0x1000_0000
    &&& forall|k: u32| k < u.len() ==> {
        let next = (#[trigger] u[k as int]).next;
        next == index::NONE || next < k && bucket_of(u, next, mask) == bucket_of(u, k, mask)
    }
}

/// The number of entries in the list that begins at `e`.
pub open spec fn chain(u: Unpacked, e: u32) -> int
    decreases e,
{
    if e >= u.len() {
        0
    } else {
        let next = u[e as int].next;
        if next < e { 1 + chain(u, next) } else { 1 }
    }
}

/// `e` is in the list that begins at `h`, or its end.
pub open spec fn reaches(u: Unpacked, h: u32, e: u32) -> bool
    decreases h,
{
    h == e || h < u.len() && {
        let next = u[h as int].next;
        if next < h { reaches(u, next, e) } else { next == e }
    }
}

pub open spec fn buckets(u: Unpacked, hash: Seq<u32>, mask: u32) -> bool {
    forall|i: int| 0 <= i < hash.len() ==> (#[trigger] hash[i] == index::NONE || hash[i] < u.len() && bucket_of(u, hash[i], mask) == i)
}

pub open spec fn entries_fit(u: Unpacked, len: int) -> bool {
    forall|k: int| 0 <= k < u.len() ==> (#[trigger] u[k]).entry.ptr <= len
}

/// The number of entries in the first `n` buckets.
pub open spec fn total(u: Unpacked, hash: Seq<u32>, n: int) -> int
    decreases n,
{
    if n <= 0 { 0 } else { total(u, hash, n - 1) + chain(u, hash[n - 1]) }
}

/// Only links in the bucket of `head` are changed.
pub open spec fn culled(old: Unpacked, new: Unpacked, mask: u32, head: u32) -> bool {
    &&& linked(new, mask)
    &&& new.len() == old.len()
    &&& head < old.len()
    &&& forall|k: int| 0 <= k < old.len() ==> (#[trigger] new[k]).entry == old[k].entry
    &&& forall|k: u32| k < old.len() && bucket_of(old, k, mask) != bucket_of(old, head, mask) ==> #[trigger] new[k as int] == old[k as int]
}

/// Of `count` entries those in front of `entry` are done: `kept` are still in the list, and `gone` are not.
pub open spec fn balanced(count: int, kept: int, gone: int, acc: int) -> bool {
    0 <= kept && 0 <= gone && acc == (count - 64) * kept - 64 * gone
}

pub open spec fn culling(u: Unpacked, head: u32, entry: u32, count: int, acc: int) -> bool {
    let kept = chain(u, head) - chain(u, entry);
    &&& inside(u, entry)
    &&& head < u.len()
    &&& reaches(u, head, entry)
    &&& balanced(count, kept, count - kept - chain(u, entry), acc)
}

/// `keep` is the last one that is kept, and all behind it up to and with `entry` are left out.
pub open spec fn kept(u: Unpacked, head: u32, keep: u32, entry: u32, count: int, acc: int) -> bool {
    let kept = chain(u, head) - chain(u, keep) + 1;
    &&& head < u.len()
    &&& keep < u.len()
    &&& entry <= keep
    &&& entry == keep ==> acc > 0
    &&& reaches(u, head, keep)
    &&& kept <= 64
    &&& chain(u, entry) <= chain(u, keep)
    &&& balanced(count, kept, count - kept - (chain(u, entry) - 1), acc)
}

/// The first `n` buckets are in place.
pub open spec fn packing(hash: Seq<u32>, packed: Seq<index::IndexEntry>, n: int, len: int) -> bool {
    &&& hash.len() == n
    &&& forall|i: int, j: int| 0 <= i <= j < n ==> #[trigger] hash[i] <= #[trigger] hash[j]
    &&& forall|i: int| 0 <= i < n ==> #[trigger] hash[i] <= packed.len()
    &&& forall|k: int| 0 <= k < packed.len() ==> (#[trigger] packed[k]).ptr <= len
}

proof fn chain_is_long(u: Unpacked, mask: u32, h: u32, e: u32)
    requires
        linked(u, mask),
        reaches(u, h, e),
        inside(u, h),
    ensures
        chain(u, h) >= chain(u, e) >= 0,
        h != e ==> h < u.len() && chain(u, h) > chain(u, e) && (e == index::NONE || e < h),
        e < u.len() ==> h < u.len() && bucket_of(u, h, mask) == bucket_of(u, e, mask),
    decreases h,
{
    chain_counts(u, mask, e);
    if h != e {
        let _ = u[h as int];
        let next = u[h as int].next;
        if next < h {
            chain_is_long(u, mask, next, e);
        }
    }
}

pub proof fn chain_counts(u: Unpacked, mask: u32, e: u32)
    requires
        linked(u, mask),
    ensures
        chain(u, e) >= 0,
        e < u.len() ==> chain(u, e) == 1 + chain(u, u[e as int].next) && inside(u, u[e as int].next),
        e < u.len() ==> chain(u, u[e as int].next) >= 0,
        chain(u, e) == 0 <==> e >= u.len(),
    decreases e,
{
    if e < u.len() {
        let next = u[e as int].next;
        if next < e {
            chain_counts(u, mask, next);
        }
    }
}

/// The step from `e` to the next entry.
proof fn reaches_next(u: Unpacked, mask: u32, h: u32, e: u32)
    requires
        linked(u, mask),
        reaches(u, h, e),
        inside(u, h),
        e < u.len(),
    ensures
        reaches(u, h, u[e as int].next),
    decreases h,
{
    let _ = u[h as int];
    if h == e {
        let next = u[e as int].next;
        assert(reaches(u, next, next));
    } else {
        reaches_next(u, mask, u[h as int].next, e);
    }
}

pub proof fn reaches_one_more(u: Unpacked, mask: u32, h: u32, e: u32)
    requires
        linked(u, mask),
        inside(u, h),
        e < u.len(),
    ensures
        reaches(u, h, e) ==> reaches(u, h, u[e as int].next),
{
    if reaches(u, h, e) {
        reaches_next(u, mask, h, e);
    }
}

/// Entries up to `e` are the same in both.
proof fn same_chain(a: Unpacked, b: Unpacked, e: u32)
    requires
        a.len() <= b.len(),
        inside(a, e),
        b.len() < 0x1000_0000,
        forall|k: int| 0 <= k < a.len() && k <= e ==> #[trigger] a[k].next == b[k].next,
    ensures
        chain(a, e) == chain(b, e),
    decreases e,
{
    if e < a.len() {
        assert(a[e as int].next == b[e as int].next);
        let next = a[e as int].next;
        if next < e {
            same_chain(a, b, next);
        }
    }
}

proof fn same_chain_in_bucket(a: Unpacked, b: Unpacked, mask: u32, head: u32, e: u32)
    requires
        linked(a, mask),
        culled(a, b, mask, head),
        inside(a, e),
        e < a.len() ==> bucket_of(a, e, mask) != bucket_of(a, head, mask),
    ensures
        chain(a, e) == chain(b, e),
    decreases e,
{
    if e < a.len() {
        assert(b[e as int] == a[e as int]);
        let next = a[e as int].next;
        if next < e {
            same_chain_in_bucket(a, b, mask, head, next);
        }
    }
}

/// `keep` is linked to a later part of its list.
proof fn relinked(u: Unpacked, v: Unpacked, mask: u32, h: u32, keep: u32, next: u32)
    requires
        linked(u, mask),
        linked(v, mask),
        reaches(u, h, keep),
        inside(u, h),
        keep < u.len(),
        inside(u, next),
        next == index::NONE || next < keep,
        v.len() == u.len(),
        v[keep as int].next == next,
        forall|k: int| 0 <= k < u.len() && k != keep ==> #[trigger] v[k] == u[k],
    ensures
        chain(v, h) == chain(u, h) - chain(u, keep) + 1 + chain(u, next),
        chain(v, next) == chain(u, next),
        reaches(v, h, next),
    decreases h,
{
    if next < keep {
        same_chain(u, v, next);
    }
    if h == keep {
        assert(reaches(v, next, next));
    } else {
        chain_is_long(u, mask, h, keep);
        assert(v[h as int] == u[h as int]);
        relinked(u, v, mask, u[h as int].next, keep, next);
    }
}

pub proof fn culling_begins(u: Unpacked, mask: u32, head: u32, count: int)
    requires
        linked(u, mask),
        head < u.len(),
        chain(u, head) == count,
    ensures
        culling(u, head, head, count, 0),
        culled(u, u, mask, head),
{
}

/// Not more than 64 are kept as long as there is another one.
pub proof fn few_are_kept(count: int, kept: int, gone: int, rest: int, acc: int)
    requires
        count > 64,
        balanced(count, kept, gone, acc),
        acc <= 0,
        rest >= 1,
        kept + gone + rest == count,
    ensures
        kept < 64,
{
    if kept >= 64 {
        assert((count - 64) * kept >= (count - 64) * 64) by (nonlinear_arith)
            requires kept >= 64, count > 64;
    }
}

/// The next entry is kept without a change.
pub proof fn culling_goes_on(u: Unpacked, mask: u32, head: u32, entry: u32, count: int, acc: int)
    requires
        linked(u, mask),
        culling(u, head, entry, count, acc),
        entry < u.len(),
    ensures
        culling(u, head, u[entry as int].next, count, acc + count - 64),
{
    chain_counts(u, mask, entry);
    reaches_next(u, mask, head, entry);
    chain_is_long(u, mask, head, entry);
    let kept = chain(u, head) - chain(u, entry);
    assert((count - 64) * (kept + 1) == (count - 64) * kept + (count - 64)) by (nonlinear_arith);
}

pub proof fn culling_leaves_out(u: Unpacked, mask: u32, head: u32, entry: u32, count: int, acc: int)
    requires
        linked(u, mask),
        culling(u, head, entry, count, acc),
        entry < u.len(),
        count > 64,
        acc <= 0,
        acc + count - 64 > 0,
    ensures
        kept(u, head, entry, entry, count, acc + count - 64),
{
    chain_counts(u, mask, entry);
    chain_is_long(u, mask, head, entry);
    let kept = chain(u, head) - chain(u, entry);
    few_are_kept(count, kept, count - kept - chain(u, entry), chain(u, entry), acc);
    assert((count - 64) * (kept + 1) == (count - 64) * kept + (count - 64)) by (nonlinear_arith);
}

/// There is another entry to leave out.
pub proof fn leaves_out_one_more(u: Unpacked, mask: u32, head: u32, keep: u32, entry: u32, count: int, acc: int)
    requires
        linked(u, mask),
        kept(u, head, keep, entry, count, acc),
        count > 64,
        acc > 0,
    ensures
        u[entry as int].next < entry,
        kept(u, head, keep, u[entry as int].next, count, acc - 64),
{
    chain_counts(u, mask, entry);
    let next = u[entry as int].next;
    let kept = chain(u, head) - chain(u, keep) + 1;
    if next == index::NONE {
        assert(chain(u, entry) == 1);
        assert((count - 64) * kept - 64 * (count - kept) == count * (kept - 64)) by (nonlinear_arith);
        assert(count * (kept - 64) <= 0) by (nonlinear_arith)
            requires count > 64, kept <= 64;
    }
}

pub proof fn culling_after(old: Unpacked, u: Unpacked, v: Unpacked, mask: u32, head: u32, keep: u32, entry: u32, count: int, acc: int)
    requires
        linked(old, mask),
        culled(old, u, mask, head),
        kept(u, head, keep, entry, count, acc),
        acc <= 0,
        v.len() == u.len(),
        v[keep as int].entry == u[keep as int].entry,
        v[keep as int].next == u[entry as int].next,
        forall|k: int| 0 <= k < u.len() && k != keep ==> #[trigger] v[k] == u[k],
        reaches(u, keep, entry),
    ensures
        culled(old, v, mask, head),
        culling(v, head, u[entry as int].next, count, acc),
        0 <= chain(v, u[entry as int].next) < chain(u, keep),
        v[entry as int].next == u[entry as int].next,
{
    let next = u[entry as int].next;
    chain_counts(u, mask, entry);
    chain_is_long(u, mask, keep, entry);
    chain_is_long(u, mask, head, keep);
    assert(old[keep as int].entry == u[keep as int].entry);
    assert(u[head as int].entry == old[head as int].entry);
    assert forall|k: u32| k < v.len() implies {
        let n = (#[trigger] v[k as int]).next;
        n == index::NONE || n < k && bucket_of(v, n, mask) == bucket_of(v, k, mask)
    } by {
        let _ = u[k as int];
        let _ = u[entry as int];
        let n = v[k as int].next;
        if n != index::NONE {
            assert(v[n as int].entry == u[n as int].entry);
        }
    }
    relinked(u, v, mask, head, keep, next);
}

/// 64 are left.
pub proof fn culling_ends(u: Unpacked, head: u32, count: int, acc: int)
    requires
        culling(u, head, index::NONE, count, acc),
        u.len() < 0x1000_0000,
        count > 64,
        -64 < acc <= 0,
    ensures
        chain(u, head) == 64,
{
    let kept = chain(u, head);
    assert((count - 64) * kept - 64 * (count - kept) == count * (kept - 64)) by (nonlinear_arith);
    if kept > 64 {
        assert(count * (kept - 64) >= count) by (nonlinear_arith)
            requires kept > 64, count > 64;
    } else if kept < 64 {
        assert(count * (kept - 64) <= -count) by (nonlinear_arith)
            requires kept < 64, count > 64;
    }
}

/// Only one bucket differs.
proof fn total_changes(a: Unpacked, hash_a: Seq<u32>, b: Unpacked, hash_b: Seq<u32>, i: int, n: int)
    requires
        0 <= i,
        forall|j: int| 0 <= j < n && j != i ==> chain(a, #[trigger] hash_a[j]) == chain(b, hash_b[j]),
    ensures
        total(b, hash_b, n) == total(a, hash_a, n) + if i < n { chain(b, hash_b[i]) - chain(a, hash_a[i]) } else { 0 },
    decreases n,
{
    if n > 0 {
        total_changes(a, hash_a, b, hash_b, i, n - 1);
        if n - 1 != i {
            let _ = hash_a[n - 1];
        }
    }
}

pub proof fn total_grows(u: Unpacked, mask: u32, hash: Seq<u32>, n: int, all: int)
    requires
        linked(u, mask),
        0 <= n <= all,
    ensures
        0 <= total(u, hash, n) <= total(u, hash, all),
    decreases all,
{
    if n < all {
        total_grows(u, mask, hash, n, all - 1);
        chain_counts(u, mask, hash[all - 1]);
    } else if n > 0 {
        total_grows(u, mask, hash, n - 1, n - 1);
        chain_counts(u, mask, hash[n - 1]);
    }
}

/// A bucket does not have more entries than all of them.
pub proof fn one_bucket(u: Unpacked, mask: u32, hash: Seq<u32>, i: int, all: int)
    requires
        linked(u, mask),
        0 <= i < all,
    ensures
        0 <= chain(u, hash[i]) <= total(u, hash, all),
{
    chain_counts(u, mask, hash[i]);
    total_grows(u, mask, hash, i, i);
    total_grows(u, mask, hash, i + 1, all);
}

pub proof fn index_begins(u: Unpacked, hash: Seq<u32>, mask: u32, n: int)
    requires
        u.len() == 0,
    ensures
        linked(u, mask),
        total(u, hash, n) == 0,
    decreases n,
{
    if n > 0 {
        index_begins(u, hash, mask, n - 1);
    }
}

/// The block is the same as the last one.
pub proof fn block_moved(u: Unpacked, v: Unpacked, hash: Seq<u32>, mask: u32)
    requires
        linked(u, mask),
        buckets(u, hash, mask),
        u.len() == v.len(),
        forall|k: int| 0 <= k < u.len() ==> (#[trigger] v[k]).next == u[k].next && v[k].entry.val == u[k].entry.val,
    ensures
        linked(v, mask),
        buckets(v, hash, mask),
        total(v, hash, hash.len() as int) == total(u, hash, hash.len() as int),
        forall|i: int| 0 <= i < hash.len() ==> chain(v, #[trigger] hash[i]) == chain(u, hash[i]),
{
    assert forall|k: u32| k < v.len() implies {
        let n = (#[trigger] v[k as int]).next;
        n == index::NONE || n < k && bucket_of(v, n, mask) == bucket_of(v, k, mask)
    } by {
        let n = u[k as int].next;
        if n != index::NONE {
            let _ = v[n as int];
        }
    }
    assert forall|i: int| 0 <= i < hash.len() implies {
        &&& #[trigger] hash[i] == index::NONE || hash[i] < v.len() && bucket_of(v, hash[i], mask) == i
        &&& chain(v, hash[i]) == chain(u, hash[i])
    } by {
        same_chain(u, v, hash[i]);
        if hash[i] != index::NONE {
            let _ = v[hash[i] as int];
        }
    }
    total_changes(u, hash, v, hash, hash.len() as int, hash.len() as int);
}

pub proof fn block_added(u: Unpacked, v: Unpacked, hash: Seq<u32>, hash2: Seq<u32>, mask: u32, i: int)
    requires
        linked(u, mask),
        buckets(u, hash, mask),
        0 <= i < hash.len(),
        u.len() + 1 < 0x1000_0000,
        v == u.push(v.last()),
        v.len() == u.len() + 1,
        v.last().next == hash[i],
        v.last().entry.val & mask == i,
        hash2 == hash.update(i, u.len() as u32),
    ensures
        linked(v, mask),
        buckets(v, hash2, mask),
        total(v, hash2, hash.len() as int) == total(u, hash, hash.len() as int) + 1,
        forall|j: int| 0 <= j < hash.len() ==> chain(v, #[trigger] hash2[j]) == chain(u, hash[j]) + if j == i { 1int } else { 0 },
{
    let new = u.len() as u32;
    assert(v[new as int] == v.last());
    assert forall|k: u32| k < v.len() implies {
        let n = (#[trigger] v[k as int]).next;
        n == index::NONE || n < k && bucket_of(v, n, mask) == bucket_of(v, k, mask)
    } by {
        let _ = hash[i];
        if k < new {
            assert(v[k as int] == u[k as int]);
        }
        let n = v[k as int].next;
        if n != index::NONE {
            assert(v[n as int] == u[n as int]);
        }
    }
    chain_counts(v, mask, new);
    assert forall|j: int| 0 <= j < hash.len() implies {
        &&& #[trigger] hash2[j] == index::NONE || hash2[j] < v.len() && bucket_of(v, hash2[j], mask) == j
        &&& chain(v, hash2[j]) == chain(u, hash[j]) + if j == i { 1int } else { 0 }
    } by {
        let h = hash[j];
        same_chain(u, v, h);
        if h != index::NONE {
            assert(v[h as int] == u[h as int]);
        }
    }
    assert forall|j: int| 0 <= j < hash.len() && j != i implies chain(u, #[trigger] hash[j]) == chain(v, hash2[j]) by {}
    total_changes(u, hash, v, hash2, i, hash.len() as int);
}

pub proof fn bucket_culled(u: Unpacked, v: Unpacked, hash: Seq<u32>, mask: u32, i: int, len: int)
    requires
        linked(u, mask),
        buckets(u, hash, mask),
        entries_fit(u, len),
        0 <= i < hash.len(),
        hash[i] < u.len(),
        culled(u, v, mask, hash[i]),
    ensures
        buckets(v, hash, mask),
        entries_fit(v, len),
        total(v, hash, hash.len() as int) == total(u, hash, hash.len() as int) + chain(v, hash[i]) - chain(u, hash[i]),
        forall|j: int| 0 <= j < hash.len() && j != i ==> chain(v, #[trigger] hash[j]) == chain(u, hash[j]),
{
    assert forall|j: int| 0 <= j < hash.len() implies {
        &&& #[trigger] hash[j] == index::NONE || hash[j] < v.len() && bucket_of(v, hash[j], mask) == j
        &&& j != i ==> chain(v, hash[j]) == chain(u, hash[j])
    } by {
        let _ = hash[i];
        if hash[j] != index::NONE {
            assert(v[hash[j] as int].entry == u[hash[j] as int].entry);
        }
        if j != i {
            same_chain_in_bucket(u, v, mask, hash[i], hash[j]);
        }
    }
    assert forall|k: int| 0 <= k < v.len() implies (#[trigger] v[k]).entry.ptr <= len by {
        assert(v[k].entry == u[k].entry);
    }
    total_changes(u, hash, v, hash, i, hash.len() as int);
}

impl index::Index {
    /// The buckets are parts of the entries, whose blocks end within a source of `len` bytes.
    pub open spec fn fits(self, len: int) -> bool {
        &&& self.hash.len() == self.hash_mask + 2
        &&& forall|i: int, j: int| 0 <= i <= j < self.hash.len() ==> #[trigger] self.hash[i] <= #[trigger] self.hash[j]
        &&& self.hash[self.hash.len() - 1] <= self.entries.len()
        &&& forall|k: int| 0 <= k < self.entries.len() ==> (#[trigger] self.entries[k]).ptr <= len
    }
}

pub broadcast proof fn bucket_is_there(val: u32, mask: u32)
    ensures
        #[trigger] (val & mask) <= mask,
{
    assert(val & mask <= mask) by (bit_vector);
}


// Both together

/// What is read of the header.
proof fn header_is_read(delta: Seq<u8>, pos: int, size: usize, i: u32, rest: usize)
    requires
        0 <= pos,
        pos + encoded(rest).len() < delta.len(),
        delta.subrange(pos, pos + encoded(rest).len()) == encoded(rest),
        i < 64,
        (rest << i) >> i == rest,
    ensures
        header_from(delta, pos, size, i) == Some((size | (rest << i), pos + encoded(rest).len())),
    decreases rest,
{
    let all = encoded(rest);
    let n = all.len() as int;
    assert(delta.subrange(pos, pos + n)[0] == delta[pos]);
    if rest < 0x80 {
        assert(rest < 0x80 ==> (rest as u8) as usize & 0x7f == rest && (rest as u8) as usize & 0x80 == 0) by (bit_vector);
    } else {
        let more = rest >> 7usize;
        let cmd = ((rest & 0x7f) as u8) | 0x80;
        let bits = rest & 0x7f;
        assert(cmd == ((rest & 0x7f) as u8) | 0x80 ==> cmd as usize & 0x7f == rest & 0x7f && cmd as usize & 0x80 != 0) by (bit_vector);
        assert(rest >= 0x80 && i < 64 && (rest << i) >> i == rest ==> i < 57 && ((rest & 0x7f) << i) >> i == rest & 0x7f) by (bit_vector);
        let j = (i + 7) as u32;
        assert(j == add(i, 7) && i < 57 && more == rest >> 7usize && (rest << i) >> i == rest ==> (more << j) >> j == more
            && (size | ((rest & 0x7f) << i)) | (more << j) == size | (rest << i)) by (bit_vector);
        assert(more < rest) by (bit_vector)
            requires more == rest >> 7usize, rest >= 0x80;
        assert(all.subrange(1, n) =~= encoded(more));
        assert(delta.subrange(pos + 1, pos + n) =~= delta.subrange(pos, pos + n).subrange(1, n));
        header_is_read(delta, pos + 1, size | (bits << i), j, more);
    }
}

proof fn size_is_read(delta: Seq<u8>, pos: int, size: usize)
    requires
        0 <= pos,
        pos + encoded(size).len() < delta.len(),
        delta.subrange(pos, pos + encoded(size).len()) == encoded(size),
    ensures
        header_from(delta, pos, 0, 0) == Some((size, pos + encoded(size).len())),
{
    assert((size << 0u32) >> 0u32 == size && 0usize | (size << 0u32) == size) by (bit_vector);
    header_is_read(delta, pos, 0, 0, size);
}

/// Sizes from 2^14 on take three bytes.
proof fn length_of_size(size: usize)
    ensures
        encoded(size).len() >= 1,
        size >= 0x4000 ==> encoded(size).len() >= 3,
{
    reveal_with_fuel(encoded, 3);
    assert(size >= 0x4000 ==> size >> 7usize >= 0x80) by (bit_vector);
}

/// A delta has at least 4 bytes, without which `begin()` would refuse it.
proof fn delta_is_long_enough(src: Seq<u8>, trg: Seq<u8>, delta: Seq<u8>)
    requires
        is_delta(src, trg, delta),
        trg.len() > 0,
        src.len() <= usize::MAX,
    ensures
        delta.len() >= 4,
{
    let start = header(src.len() as int, trg.len() as int).len() as int;
    length_of_size(src.len() as usize);
    length_of_size(trg.len() as usize);
    if delta.len() == start + 1 {
        let cmd = delta[start];
        bits_of_command(cmd);
        // Only a copy without parameters has one byte, which copies 64 KiB.
        assert(copy_size(delta, cmd, start + 1) == 0x10000);
    }
}

pub proof fn delta_is_read(src: Seq<u8>, trg: Seq<u8>, delta: Seq<u8>)
    requires
        is_delta(src, trg, delta),
        0 < trg.len() <= isize::MAX,
        src.len() <= isize::MAX,
    ensures
        delta.len() >= 4,
        ({
            let pos = encoded(src.len() as usize).len() as int;
            &&& header_from(delta, 0, 0, 0) == Some((src.len() as usize, pos))
            &&& header_from(delta, pos, 0, 0) == Some((trg.len() as usize, header(src.len() as int, trg.len() as int).len() as int))
        }),
{
    delta_is_long_enough(src, trg, delta);
    let (a, b) = (encoded(src.len() as usize), encoded(trg.len() as usize));
    let all = a + b;
    assert(delta.subrange(0, a.len() as int) =~= delta.take(all.len() as int).subrange(0, a.len() as int));
    assert(delta.subrange(0, a.len() as int) =~= a);
    assert(delta.subrange(a.len() as int, all.len() as int) =~= delta.take(all.len() as int).subrange(a.len() as int, all.len() as int));
    assert(delta.subrange(a.len() as int, all.len() as int) =~= b);
    size_is_read(delta, 0, src.len() as usize);
    size_is_read(delta, a.len() as int, trg.len() as usize);
}

/// The property: whatever `diff_delta()` returns, `patch_delta()` makes the target of it. Both call the same functions in this order.
fn round_trip(src: &[u8], trg: &[u8], max_size: usize, progress: &mut Ghost<Progress>) -> (ret: Option<Vec<u8>>)
    requires
        old(progress)@.0.len() == 0,
        0 < src.len() <= isize::MAX,
        trg.len() <= isize::MAX,
    ensures
        match ret {
            Some(out) => out@ == trg@ && is_delta(src@, trg@, final(progress)@.0)
                && (max_size == 0 || final(progress)@.0.len() <= max_size),
            None => trg.len() == 0 || exceeded(src@, trg@, max_size, final(progress)@),
        },
{
    let index = index::create_index(src);
    let delta = create::create(src, &index, trg, max_size, progress)?;
    // No vector is longer (T2).
    assume(delta.len() <= isize::MAX);
    proof {
        if trg.len() > 0 {
            delta_is_read(src@, trg@, delta@);
        }
    }
    let Ok(Some((pos, size))) = apply::begin(src, &delta) else {
        assert(false);
        return None;
    };
    let mut out = Vec::new();
    let done = apply::apply(src, &delta, pos, size, &mut out);
    assert(done is Ok);
    assert(out@ =~= trg@);
    Some(out)
}

} // verus!
