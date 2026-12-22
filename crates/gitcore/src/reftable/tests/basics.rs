// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

// Not ported, because Vec replaces the allocation macros and there is no
// replaceable allocator: alloc_grow, alloc_grow_or_null.

use crate::reftable::Error;
use crate::reftable::basics::*;

#[test]
fn binsearch_finds_lower_bound() {
    let haystack = [2, 4, 6, 8, 10];
    for (needle, expected) in
        [(-9000, 0), (-1, 0), (0, 0), (2, 0), (3, 1), (4, 1), (7, 3), (9, 4), (10, 4), (11, 5), (9000, 5)]
    {
        assert_eq!(binsearch(haystack.len(), |i| Ok(needle <= haystack[i])), Ok(expected));
    }
}

#[test]
fn binsearch_empty() {
    assert_eq!(binsearch(0, |_| panic!("comparison function called for empty range")), Ok(0));
}

/// names_length() and names_equal() are Vec's len() and ==.
#[test]
fn names_length() {
    assert_eq!(parse_names(b"a\nb\n").unwrap().len(), 2);
}

#[test]
fn names_equal() {
    let [a, b, c] = [&b"a\nb\nc\n"[..], b"a\nb\nd\n", b"a\nb\n"].map(|s| parse_names(s).unwrap());
    assert_eq!(a, a.clone());
    assert_ne!(a, b);
    assert_ne!(a, c);
}

#[test]
fn parse_names_basic() {
    assert_eq!(parse_names(b"line\n").unwrap(), [b"line"]);
    assert_eq!(parse_names(b"a\nb\nc\n").unwrap(), [b"a", b"b", b"c"]);
}

#[test]
fn parse_names_missing_newline() {
    assert_eq!(parse_names(b"line\nline2"), Err(Error::Format));
}

#[test]
fn parse_names_drop_empty_string() {
    assert_eq!(parse_names(b"a\n\nb\n").unwrap(), [b"a", b"b"]);
}

#[test]
fn common_prefix_size_cases() {
    for (a, b, want) in [("abcdef", "abc", 3), ("abc", "ab", 2), ("", "abc", 0), ("abc", "abd", 2), ("abc", "pqr", 0)] {
        assert_eq!(common_prefix_size(a.as_bytes(), b.as_bytes()), want);
    }
}

#[test]
fn put_get_be64() {
    let mut dest = [0; 8];
    put_be64(&mut dest, 0x1122334455667788);
    assert_eq!(get_be64(&dest), Ok(0x1122334455667788));
}

#[test]
fn put_get_be32() {
    let mut dest = [0; 4];
    put_be32(&mut dest, 0x11223344);
    assert_eq!(get_be32(&dest), Ok(0x11223344));
}

#[test]
fn put_get_be24() {
    let mut dest = [0; 3];
    put_be24(&mut dest, 0x112233);
    assert_eq!(get_be24(&dest), Ok(0x112233));
}

#[test]
fn put_get_be16() {
    let mut dest = [0; 3];
    put_be16(&mut dest, 0xfef1);
    assert_eq!(get_be16(&dest), Ok(0xfef1));
}
