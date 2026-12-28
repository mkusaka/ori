//! Names of objects as text: E27.

use crate::hash::{HashAlgo, ObjectId};
use crate::hex::{get_oid_hex, hexval, to_hex};

/// Stands for `str::from_utf8()`, whose loops over words are slow to follow: text in ASCII is valid (T2), and that it is ASCII is
/// shown here.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) fn from_utf8(text: &[u8]) -> Result<&str, std::str::Utf8Error> {
    let i: usize = kani::any();
    assert!(i >= text.len() || text[i].is_ascii(), "ASCII");
    // SAFETY: each byte is ASCII, as `i` stands for every position.
    Ok(unsafe { std::str::from_utf8_unchecked(text) })
}

fn hex(algo: HashAlgo) {
    let raw: [u8; 32] = kani::any();
    let mut text = [0; 64];
    let size = algo.hexsz();
    assert!(to_hex(&raw[..algo.rawsz()], &mut text).len() == size, "length of the text");
    let oid = get_oid_hex(&text[..size], algo);
    let i: usize = kani::any_where(|&i| i < algo.rawsz());
    assert!(oid.is_some_and(|oid: ObjectId| oid.raw()[i] == raw[i] && oid.algo() == algo), "round trip");
}

fn not_hex(algo: HashAlgo) {
    let size = algo.hexsz();
    let any: [u8; 64] = kani::any();
    let end: usize = kani::any_where(|&end| end <= 64);
    let accepted = get_oid_hex(&any[..end], algo).is_some();
    if accepted {
        let i: usize = kani::any_where(|&i| i < size);
        assert!(end >= size && any[i].is_ascii_hexdigit(), "refuses anything else than hex digits");
    }
    kani::cover!(accepted, "accepted");
    kani::cover!(!accepted & (end == 64), "refused");
}

#[kani::proof]
#[kani::unwind(34)]
#[kani::stub(std::str::from_utf8, from_utf8)]
fn e27_hex_sha1() {
    hex(HashAlgo::Sha1);
    kani::cover!(true, "the end is reached");
}

#[kani::proof]
#[kani::unwind(34)]
#[kani::stub(std::str::from_utf8, from_utf8)]
fn e27_hex_sha256() {
    hex(HashAlgo::Sha256);
    kani::cover!(true, "the end is reached");
}

#[kani::proof]
#[kani::unwind(34)]
fn e27_not_hex_sha1() {
    not_hex(HashAlgo::Sha1);
    kani::cover!(true, "the end is reached");
}

#[kani::proof]
#[kani::unwind(34)]
fn e27_not_hex_sha256() {
    not_hex(HashAlgo::Sha256);
    kani::cover!(true, "the end is reached");
}

/// All values of a digit.
#[kani::proof]
fn e27_hexval() {
    let c: u8 = kani::any();
    let want = (c as char).to_digit(16).map(|v| v as u8);
    assert!(hexval(c) == want, "value of a digit");
    kani::cover!(true, "the end is reached");
}
