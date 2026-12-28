//! Entries of trees: E09, E10, and for O07 what the harnesses beside the writers use.

use crate::hash::{HashAlgo, ObjectId};
use crate::object::{S_IFDIR, S_IFLNK, S_IFREG, parse_mode};
use crate::proofs::reporting;
use crate::tree::write::append_octal;
use crate::tree::{append_tree_entry, base_name_compare};
use crate::tree_walk::{TREE_DESC_RAW_MODES, TreeDesc};

/// The largest input for a tree entry: a mode, a name and a hash.
const TREE_ROOM: usize = 48;

/// An entry is returned only if it lies in the buffer, with a name that is not empty and has no NUL.
fn tree_entry(algo: HashAlgo) {
    let buf: [u8; TREE_ROOM] = kani::any();
    let end: usize = kani::any_where(|&end| end <= TREE_ROOM);
    let flags = if kani::any() { TREE_DESC_RAW_MODES } else { 0 };
    let desc = TreeDesc::new_gently(algo, &buf[..end], flags);
    if let Some(entry) = desc.as_ref().and_then(|desc| desc.entry()) {
        let start = entry.path.as_ptr() as usize - buf.as_ptr() as usize;
        let len = entry.path.len();
        assert!(len > 0, "a name");
        assert!(start >= 2 && buf[start - 1] == b' ', "the name follows the mode");
        assert!(buf[start + len] == 0, "the name ends with a NUL");
        assert!(start + len + 1 + algo.rawsz() <= end, "the hash is in the buffer");
        let i: usize = kani::any_where(|&i| i < len);
        assert!(buf[start + i] != 0, "no NUL within the name");
        let i: usize = kani::any_where(|&i| i < algo.rawsz());
        assert!(entry.oid.raw()[i] == buf[start + len + 1 + i], "the hash");
    }
    kani::cover!(desc.is_none(), "refused");
    kani::cover!(desc.is_some_and(|desc| desc.entry().is_some_and(|entry| entry.path.len() > 1)), "an entry");
}

reporting! {
    #[kani::unwind(50)]
    #[kani::stub(crate::xdiff::xutils::memchr, crate::proofs::memchr)]
    fn e09_tree_entry_sha1() {
        tree_entry(HashAlgo::Sha1);
        kani::cover!(true, "the end is reached");
    }
}

reporting! {
    #[kani::unwind(50)]
    #[kani::stub(crate::xdiff::xutils::memchr, crate::proofs::memchr)]
    fn e09_tree_entry_sha256() {
        tree_entry(HashAlgo::Sha256);
        kani::cover!(true, "the end is reached");
    }
}

/// Any hash.
fn any_oid(algo: HashAlgo) -> ObjectId {
    ObjectId::from_raw(&kani::any::<[u8; 32]>()[..algo.rawsz()], algo)
}

/// Two entries: the reader gets both and then the end. What it finds first does not depend on what the second one is, so that this holds
/// for lists of any length. Names and modes are fixed, so that the solver knows the sizes, see `e10_any_name()` and `e10_any_mode()`; the
/// modes are those that Git writes.
fn tree_round_trip(algo: HashAlgo, first: (u32, &[u8]), second: (u32, &[u8])) {
    let (oid1, oid2) = (any_oid(algo), any_oid(algo));
    let mut buf = Vec::with_capacity(128);
    append_tree_entry(&mut buf, first.0, first.1, &oid1);
    append_tree_entry(&mut buf, second.0, second.1, &oid2);
    let Some(mut desc) = TreeDesc::new_gently(algo, &buf, TREE_DESC_RAW_MODES) else { panic!("refused") };
    let i: usize = kani::any_where(|&i| i < algo.rawsz());
    let Some(got) = desc.entry() else { panic!("the first entry") };
    assert!(got.mode == first.0 && got.path == first.1 && got.oid.raw()[i] == oid1.raw()[i], "the first entry");
    assert!(desc.update_gently(), "refused");
    let Some(got) = desc.entry() else { panic!("the second entry") };
    assert!(got.mode == second.0 && got.path == second.1 && got.oid.raw()[i] == oid2.raw()[i], "the second entry");
    assert!(desc.update_gently() && desc.entry().is_none(), "the end");
}

/// One entry with any name of `N` bytes.
fn any_name<const N: usize>() {
    let name: [u8; N] = kani::any();
    for c in name {
        kani::assume(c != 0);
    }
    let oid = ObjectId::from_raw(&[7; 20], HashAlgo::Sha1);
    let mut buf = Vec::with_capacity(64);
    append_tree_entry(&mut buf, S_IFDIR, &name, &oid);
    let Some(desc) = TreeDesc::new_gently(HashAlgo::Sha1, &buf, TREE_DESC_RAW_MODES) else { panic!("refused") };
    let Some(got) = desc.entry() else { panic!("the entry") };
    let i: usize = kani::any_where(|&i| i < N);
    assert!(got.mode == S_IFDIR && got.path.len() == N && got.path[i] == name[i], "the name");
}

reporting! {
    #[kani::unwind(50)]
    #[kani::stub(crate::xdiff::xutils::memchr, crate::proofs::memchr)]
    fn e10_tree_sha1() {
        tree_round_trip(HashAlgo::Sha1, (S_IFREG | 0o644, b"a"), (S_IFDIR, b"b c"));
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(50)]
    #[kani::stub(crate::xdiff::xutils::memchr, crate::proofs::memchr)]
    fn e10_tree_sha1_of_other_modes() {
        tree_round_trip(HashAlgo::Sha1, (S_IFDIR, b"a"), (S_IFREG | 0o755, b"a.b"));
        tree_round_trip(HashAlgo::Sha1, (S_IFLNK, b"7"), (0o160000, b"70"));
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(50)]
    #[kani::stub(crate::xdiff::xutils::memchr, crate::proofs::memchr)]
    fn e10_tree_sha256() {
        tree_round_trip(HashAlgo::Sha256, (S_IFREG | 0o644, b"a"), (S_IFDIR, b"b c"));
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(50)]
    #[kani::stub(crate::xdiff::xutils::memchr, crate::proofs::memchr)]
    fn e10_any_name() {
        any_name::<1>();
        any_name::<3>();
        kani::cover!(true, "the end is reached");
    }
}

/// The digits of any mode that the reader can return.
#[kani::proof]
#[kani::unwind(13)]
fn e10_any_mode() {
    let mode: u16 = kani::any();
    let mut buf = Vec::with_capacity(16);
    append_octal(&mut buf, mode.into());
    assert!(buf.len() == 1 || buf[0] != b'0', "no zero in front");
    buf.push(b' ');
    let len = buf.len();
    assert!(matches!(parse_mode(&buf), Some((got, rest)) if got == mode && rest.is_empty() && len <= 7), "round trip");
    kani::cover!(mode == 0, "nothing but a zero");
    kani::cover!(true, "the end is reached");
}

/// A file or a directory with any name of this length.
pub fn any_entry(len: usize, algo: HashAlgo) -> (u32, Vec<u8>, ObjectId) {
    let mut name = Vec::with_capacity(4);
    for _ in 0..len {
        name.push(kani::any_where(|&c| c != 0 && c != b'/'));
    }
    let modes = [0o100644, 0o100755, 0o120000, 0o40000, 0o160000];
    let i: usize = kani::any_where(|&i| i < modes.len());
    let raw: [u8; 32] = kani::any();
    (modes[i], name, ObjectId::from_raw(&raw[..algo.rawsz()], algo))
}

type Record = (u32, [u8; 2], ObjectId);
static mut WRITTEN: [Option<Record>; 3] = [None; 3];

/// E10 checks serialization. Record its complete arguments, pushing one marker per call.
#[allow(dead_code, reason = "only named by attributes")]
pub fn append_record(buf: &mut Vec<u8>, mode: u32, name: &[u8], oid: &ObjectId) {
    assert!(name.len() == 1 || name.len() == 2, "a name of the harness");
    let record = (mode, [name[0], name.get(1).copied().unwrap_or(0)], *oid);
    // SAFETY: one thread per harness.
    unsafe { WRITTEN[buf.len()] = Some(record) };
    buf.push(0);
}

/// Check a permutation even when two entries have the same object name or are identical.
pub fn check_sorted(buf: &[u8], [a, b, c]: [Record; 3]) {
    assert!(buf.len() == 3, "three entries");
    // SAFETY: one thread per harness.
    let records = unsafe { WRITTEN }.map(Option::unwrap);
    let [x, y, z] = records;
    assert!(
        x == a && ((y == b && z == c) || (y == c && z == b))
            || x == b && ((y == a && z == c) || (y == c && z == a))
            || x == c && ((y == a && z == b) || (y == b && z == a)),
        "each complete entry once"
    );
    let record = |i: usize| (records[i].0, records[i].1);
    for i in 0..2 {
        let ((mode1, name1), (mode2, name2)) = (record(i), record(i + 1));
        let len = |name: [u8; 2]| if name[1] == 0 { 1 } else { 2 };
        let order = base_name_compare(&name1[..len(name1)], mode1, &name2[..len(name2)], mode2);
        assert!(order.is_lt() || order.is_eq() && name1 == name2 && (mode1 == S_IFDIR) == (mode2 == S_IFDIR), "sorted");
    }
    kani::cover!(x.1[1] != 0, "the longest name comes first");
    kani::cover!(z.1[1] != 0, "the longest name comes last");
    kani::cover!(a.0 == 0o100755 && b.0 == 0o120000 && c.0 == 0o160000, "mixed modes");
    kani::cover!(a.2 == c.2 && a.2.raw().len() == 32, "shared SHA-256");
}
