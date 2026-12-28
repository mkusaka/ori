//! Headers of loose objects: E28.

use crate::object::ObjectType;
use crate::object_file::{format_object_header, parse_loose_header};
use crate::proofs::reporting;

/// A header of at most 27 bytes, including "commit" and the 20 digits of 2^64.
fn loose_header(large: bool) -> (Option<(Option<ObjectType>, usize)>, [u8; 28], usize) {
    let buf: [u8; 28] = kani::any();
    let end: usize = kani::any_where(|&end| end <= 27);
    // The number behind the first space, computed in another way.
    let (mut space, mut digits, mut value) = (false, true, 0u128);
    let mut i = 0;
    while i < end {
        if !space {
            space = buf[i] == b' ';
        } else if buf[i].is_ascii_digit() {
            value = value * 10 + u128::from(buf[i] - b'0');
        } else {
            digits = false;
        }
        i += 1;
    }
    let first = buf[..end].iter().position(|&c| c == b' ').map_or(0, |space| buf[space + 1]);
    kani::assume((space && digits && first != b'0' && value > u128::from(u64::MAX)) == large);
    (parse_loose_header(&buf[..end]), buf, end)
}

reporting! {
    #[kani::unwind(34)]
    fn e28_loose_header_is_total() {
        let (got, buf, end) = loose_header(false);
        if let Some((ty, _)) = got {
            assert!(ty.is_none_or(|ty| matches!(ty, ObjectType::Commit | ObjectType::Tree | ObjectType::Blob | ObjectType::Tag)), "type");
            assert!(buf[end - 1].is_ascii_digit(), "the number is at the end");
        }
        kani::cover!(got.is_none(), "refused");
        kani::cover!(got.is_some_and(|(ty, size)| ty.is_some() && size > 1 << 40), "a large size");
        kani::cover!(true, "the end is reached");
    }

    /// What stands around the digits. All sizes are in compat/verify/decimal.rs, so that some do here.
    #[kani::unwind(24)]
    fn e28_loose_header_round_trip() {
        for (ty, size) in [
            (ObjectType::Commit, 0),
            (ObjectType::Tree, 9),
            (ObjectType::Blob, usize::MAX),
            (ObjectType::Tag, 4096),
            (ObjectType::Blob, 10),
        ] {
            let text = format_object_header(ty, size);
            assert!(text.last() == Some(&0), "a NUL at the end");
            let got = parse_loose_header(&text[..text.len() - 1]);
            assert!(matches!(got, Some((Some(got), n)) if got == ty && n == size), "round trip");
        }
        kani::cover!(true, "the end is reached");
    }
}

fn overflow_exit(_: &str, _: std::fmt::Arguments<'_>) -> ! {
    kani::cover!(true, "die! reached on overflow");
    kani::assume(false);
    unreachable!()
}

/// Only die! ends an overflowing path. A fitting size must still return.
#[kani::proof]
#[kani::stub(crate::usage::bug_fl, crate::proofs::reports::bug_fl)]
#[kani::stub(crate::usage::die_fl, overflow_exit)]
#[kani::unwind(34)]
fn e28_loose_header_too_large() {
    if kani::any() {
        loose_header(true);
        panic!("overflow returned");
    }
    assert!(matches!(parse_loose_header(b"blob 18446744073709551615"), Some((_, usize::MAX))));
    kani::cover!(true, "the end is reached");
}
