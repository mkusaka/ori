//! The size in the header of an object, in decimal. compat/verify/decimal.rs proves what the attributes for Verus say, which other
//! compilers do not see.

#[cfg(verus_only)]
use {
    crate::{all_digits, number, starts_well, written},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use crate::number_laws; }

/// The digits of the largest size, 2^64 - 1.
#[cfg_attr(verus_only, verus_verify)]
const MAX_DIGITS: usize = 20;

/// Appends the digits of `value`, without leading zeros.
#[cfg_attr(verus_only, verus_spec(
    ensures
        final(buf)@.len() > old(buf)@.len(),
        final(buf)@.take(old(buf)@.len() as int) == old(buf)@,
        all_digits(final(buf)@.skip(old(buf)@.len() as int)),
        starts_well(final(buf)@.skip(old(buf)@.len() as int)),
        number(final(buf)@.skip(old(buf)@.len() as int)) == value,
))]
pub fn append_decimal(buf: &mut Vec<u8>, value: u64) {
    let mut digits = [0u8; MAX_DIGITS];
    let mut start = MAX_DIGITS;
    let mut rest = value;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            digits.len() == 20,
            written(digits@, start as int, rest as int, value as int),
        invariant_except_break
            start == 20 || rest > 0,
        ensures
            start < 20,
            rest == 0,
        decreases start,
    ))]
    loop {
        start -= 1;
        digits[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    buf.extend_from_slice(&digits[start..]);
}

/// The number does not fit: the step that would leave `usize`, for the message.
#[derive(Debug)]
#[cfg_attr(verus_only, verus_verify)]
pub enum Overflow {
    /// The value so far, times ten.
    Mul(usize),
    /// Ten times the value so far, and the digit.
    Add(usize, usize),
}

/// The value of some digits. The caller has checked that there is nothing else.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires all_digits(digits@),
    ensures match ret {
        Ok(value) => number(digits@) == value,
        Err(_) => number(digits@) > usize::MAX,
    },
))]
pub fn parse_decimal(digits: &[u8]) -> Result<usize, Overflow> {
    let mut value = 0usize;
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= digits.len(),
            all_digits(digits@),
            value == number(digits@.take(i as int)),
        decreases digits.len() - i,
    ))]
    while i < digits.len() {
        let digit = (digits[i] - b'0') as usize;
        let Some(tens) = value.checked_mul(10) else { return Err(Overflow::Mul(value)) };
        let Some(sum) = tens.checked_add(digit) else { return Err(Overflow::Add(tens, digit)) };
        value = sum;
        i += 1;
    }
    Ok(value)
}
