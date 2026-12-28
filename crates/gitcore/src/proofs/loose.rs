//! Headers of loose objects: E28.

use crate::object::ObjectType;
use crate::object_file::{format_object_header, parse_loose_header};
use crate::proofs::reporting;

/// A header of at most 26 bytes: "commit" and the 20 digits of 2^64 take 27, which stand in `large_header()`.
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

    /// Sizes of up to two digits: longer ones take the formatting of the standard library more memory than there is.
    #[kani::unwind(16)]
    fn e28_loose_header_round_trip() {
        let ty = match kani::any_where(|&ty: &u8| ty < 4) {
            0 => ObjectType::Commit,
            1 => ObjectType::Tree,
            2 => ObjectType::Blob,
            _ => ObjectType::Tag,
        };
        let size: usize = kani::any_where(|&size| size < 100);
        let text = format_object_header(ty, size);
        assert!(text.last() == Some(&0), "a NUL at the end");
        assert!(matches!(parse_loose_header(&text[..text.len() - 1]), Some((Some(got), n)) if got == ty && n == size), "round trip");
        kani::cover!(true, "the end is reached");
    }

    /// Like C, which dies in st_mult() and st_add().
    #[kani::should_panic]
    #[kani::unwind(34)]
    fn e28_loose_header_too_large() {
        loose_header(true);
        kani::cover!(true, "UNREACHABLE");
    }
}
