//! E28 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source file.

#![feature(proc_macro_hygiene)]

use vstd::prelude::*;

#[path = "../../crates/gitcore/src/object_file/decimal.rs"]
mod decimal;

verus! {

pub open spec fn is_digit(c: u8) -> bool {
    48 <= c <= 57
}

pub open spec fn all_digits(s: Seq<u8>) -> bool {
    forall|i: int| 0 <= i < s.len() ==> is_digit(#[trigger] s[i])
}

/// At least one digit, and no zero in front of others: what the reader asks for before it takes the value.
pub open spec fn starts_well(s: Seq<u8>) -> bool {
    s.len() > 0 && (s[0] == 48 ==> s.len() == 1)
}

/// The number that has the digits of `high` and then these.
pub open spec fn value_from(high: int, s: Seq<u8>) -> int
    decreases s.len(),
{
    if s.len() == 0 { high } else { value_from(high * 10 + (s[0] - 48), s.skip(1)) }
}

pub open spec fn number(s: Seq<u8>) -> int {
    value_from(0, s)
}

/// The largest number with so many digits.
pub open spec fn largest(digits: int) -> int
    decreases digits,
{
    if digits <= 0 { 0 } else { largest(digits - 1) * 10 + 9 }
}

proof fn value_with_one_more(high: int, s: Seq<u8>, i: int)
    requires
        0 <= i < s.len(),
    ensures
        value_from(high, s.take(i + 1)) == value_from(high, s.take(i)) * 10 + (s[i] - 48),
    decreases i,
{
    let next = high * 10 + (s[0] - 48);
    if i == 0 {
        assert(s.take(1).skip(1) =~= Seq::<u8>::empty());
        assert(value_from(next, s.take(1).skip(1)) == next);
    } else {
        value_with_one_more(next, s.skip(1), i - 1);
        assert(s.take(i + 1).skip(1) =~= s.skip(1).take(i));
        assert(s.take(i).skip(1) =~= s.skip(1).take(i - 1));
    }
}

/// The reader goes from the first digit to the last.
pub broadcast proof fn number_goes_on(s: Seq<u8>, i: int, j: int)
    requires
        0 <= i < s.len(),
        j == i + 1,
    ensures
        #![trigger number(s.take(i)), number(s.take(j))]
        number(s.take(j)) == number(s.take(i)) * 10 + (s[i] - 48),
{
    value_with_one_more(0, s, i);
}

proof fn value_grows(high: int, s: Seq<u8>)
    requires
        0 <= high,
        all_digits(s),
    ensures
        high <= value_from(high, s),
    decreases s.len(),
{
    if s.len() > 0 {
        assert(is_digit(s[0]));
        assert forall|i: int| 0 <= i < s.skip(1).len() implies is_digit(#[trigger] s.skip(1)[i]) by {
            assert(is_digit(s[i + 1]));
        }
        value_grows(high * 10 + (s[0] - 48), s.skip(1));
    }
}

proof fn value_of_parts(high: int, s: Seq<u8>, i: int)
    requires
        0 <= i <= s.len(),
    ensures
        value_from(high, s) == value_from(value_from(high, s.take(i)), s.skip(i)),
    decreases i,
{
    if i == 0 {
        assert(s.skip(0) =~= s);
    } else {
        value_of_parts(high * 10 + (s[0] - 48), s.skip(1), i - 1);
        assert(s.take(i).skip(1) =~= s.skip(1).take(i - 1));
        assert(s.skip(1).skip(i - 1) =~= s.skip(i));
    }
}

/// The whole is at least as large as what the first digits and one more make.
pub broadcast proof fn number_is_not_less(s: Seq<u8>, i: int)
    requires
        0 <= i < s.len(),
        all_digits(s),
    ensures
        #![trigger number(s.take(i)), all_digits(s)]
        0 <= number(s.take(i)),
        number(s.take(i)) * 10 + (s[i] - 48) <= number(s),
{
    let (first, rest) = (s.take(i + 1), s.skip(i + 1));
    assert forall|k: int| 0 <= k < s.take(i).len() implies is_digit(#[trigger] s.take(i)[k]) by {
        assert(is_digit(s[k]));
    }
    value_grows(0, s.take(i));
    value_with_one_more(0, s, i);
    assert(is_digit(s[i]));
    assert forall|k: int| 0 <= k < rest.len() implies is_digit(#[trigger] rest[k]) by {
        assert(is_digit(s[i + 1 + k]));
    }
    value_of_parts(0, s, i + 1);
    value_grows(value_from(0, first), rest);
}

pub broadcast proof fn whole_number(s: Seq<u8>)
    ensures
        #[trigger] number(s.take(s.len() as int)) == number(s),
{
    assert(s.take(s.len() as int) =~= s);
}

pub broadcast proof fn no_digits()
    ensures
        #[trigger] number(Seq::<u8>::empty()) == 0,
{
}

/// The digits from `start` on are the end of `value`, and `rest` is what stands in front of them.
pub open spec fn written(s: Seq<u8>, start: int, rest: int, value: int) -> bool {
    &&& 0 <= start <= s.len()
    &&& all_digits(s.skip(start))
    &&& value_from(rest, s.skip(start)) == value
    &&& 0 <= rest <= largest(start)
    &&& start < s.len() && rest == 0 ==> starts_well(s.skip(start))
}

pub broadcast proof fn nothing_written(s: Seq<u8>, value: int)
    requires
        s.len() == 20,
        0 <= value <= u64::MAX,
    ensures
        #[trigger] written(s, 20, value, value),
{
    reveal_with_fuel(largest, 21);
}

/// The writer goes from the last digit to the first.
pub broadcast proof fn digit_in_front(s: Seq<u8>, start: int, rest: int, value: int, c: u8)
    requires
        written(s, start, rest, value),
        0 < rest || start == s.len(),
        0 < start,
        c == 48 + rest % 10,
    ensures
        #![trigger written(s, start, rest, value), s.update(start - 1, c)]
        written(s.update(start - 1, c), start - 1, rest / 10, value),
{
    let new = s.update(start - 1, c).skip(start - 1);
    assert(new.skip(1) =~= s.skip(start));
    assert(new[0] == c);
    assert forall|i: int| 0 <= i < new.len() implies is_digit(#[trigger] new[i]) by {
        if i > 0 {
            assert(new[i] == s.skip(start)[i - 1]);
        }
    }
    assert(rest / 10 * 10 + rest % 10 == rest);
}

pub broadcast proof fn there_is_room(s: Seq<u8>, start: int, rest: int, value: int)
    requires
        #[trigger] written(s, start, rest, value),
        0 < rest,
    ensures
        0 < start,
{
}

/// `t` has the digits from `from` on.
pub broadcast proof fn all_written(s: Seq<u8>, start: int, rest: int, value: int, t: Seq<u8>, from: int)
    requires
        written(s, start, rest, value),
        rest == 0,
        0 <= from <= t.len(),
        t.len() - from == s.len() - start,
        forall|i: int| from <= i < t.len() ==> #[trigger] t[i] == s[i - from + start],
    ensures
        #![trigger written(s, start, rest, value), number(t.skip(from))]
        number(t.skip(from)) == value,
{
    assert(t.skip(from) =~= s.skip(start));
}

pub broadcast proof fn appended(a: Seq<u8>, b: Seq<u8>)
    ensures
        #![trigger a + b]
        (a + b).take(a.len() as int) == a,
        (a + b).skip(a.len() as int) == b,
{
    assert((a + b).take(a.len() as int) =~= a);
    assert((a + b).skip(a.len() as int) =~= b);
}

pub broadcast group number_laws {
    number_goes_on,
    number_is_not_less,
    whole_number,
    no_digits,
    nothing_written,
    digit_in_front,
    there_is_room,
    all_written,
    appended,
}

} // verus!
