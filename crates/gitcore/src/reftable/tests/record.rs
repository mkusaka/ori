// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

use super::*;
use crate::reftable::Error;
use std::cmp::Ordering;

fn check_copy(rec: &Record) {
    assert!(rec.equal(&rec.clone(), SHA1));
}

/// Encodes and decodes, reusing `out`.
fn roundtrip(rec: &Record, out: &mut Record) {
    let mut key = Vec::new();
    rec.key(&mut key);
    let mut buffer = [0; 1024];
    let n = rec.encode(&mut buffer, SHA1).unwrap();
    assert_eq!(out.decode(&key, rec.val_type(), &buffer, SHA1), Ok(n));
    assert!(rec.equal(out, SHA1));
}

#[test]
fn varint_roundtrip() {
    for v in [0, 1, 27, 127, 128, 257, 4096, 1 << 63, u64::MAX] {
        let mut dest = [0; 10];
        let n = put_var_int(&mut dest, v).unwrap();
        assert!(n > 0);
        assert_eq!(get_var_int(&dest[..n]), Ok((v, n)));
    }
}

#[test]
fn varint_overflow() {
    assert!(get_var_int(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]).is_err());
}

fn bits(j: u32) -> [u8; 32] {
    let mut h = [0; 32];
    for (i, b) in h[..SHA1].iter_mut().enumerate() {
        *b = (j >> i) as u8;
    }
    h
}

#[test]
fn ref_record_comparison() {
    let val = || Record::Ref(ref_rec("refs/heads/master", 0, RefValue::Val1([0; 32])));
    let mut in_ = [
        val(),
        Record::Ref(ref_rec("refs/heads/master", 0, RefValue::Deletion)),
        Record::Ref(ref_rec("HEAD", 0, symref("refs/heads/master"))),
    ];
    assert!(!in_[0].equal(&in_[1], SHA1));
    assert_eq!(in_[0].compare(&in_[1]), Ok(Ordering::Equal));
    assert!(!in_[1].equal(&in_[2], SHA1));
    assert_eq!(in_[1].compare(&in_[2]), Ok(Ordering::Greater));
    in_[1] = val();
    assert!(in_[0].equal(&in_[1], SHA1));
    assert_eq!(in_[0].compare(&in_[1]), Ok(Ordering::Equal));
}

/// `reftable_ref_record_compare_name()` only exists as the order that
/// `Writer::add_refs()` establishes.
#[test]
fn ref_record_compare_name() {
    let mut refs = [ref_rec("refs/heads/b", 1, RefValue::Deletion), ref_rec("refs/heads/a", 1, RefValue::Deletion)];
    write_to_buf(&mut refs, &mut [], Hash::Sha1, &WriteOptions::default());
    assert_eq!(refs[0].refname, b"refs/heads/a");
    assert_eq!(refs[1].refname, b"refs/heads/b");
}

#[test]
fn ref_record_roundtrip() {
    let values = [
        RefValue::Deletion,
        RefValue::Val1(bits(1)),
        RefValue::Val2 { value: bits(1), target_value: bits(2) },
        symref("target"),
    ];
    assert_eq!(values.len(), usize::from(NR_REF_VALUETYPES));
    let mut out = Record::Ref(RefRecord::default());
    for (i, value) in values.into_iter().enumerate() {
        let rec = Record::Ref(ref_rec("refs/heads/master", 0, value));
        check_copy(&rec);
        assert_eq!(usize::from(rec.val_type()), i);
        assert_eq!(rec.is_deletion(), i == 0);
        roundtrip(&rec, &mut out);
    }
}

#[test]
fn ref_record_decode_invalid_value_type() {
    let mut out = Record::Ref(RefRecord::default());
    assert_eq!(out.decode(b"refs/heads/master", NR_REF_VALUETYPES, &[0; 1024], SHA1), Err(Error::Format));
}

#[test]
fn log_record_comparison() {
    let mut in_ = [("master", 42), ("master", 22), ("main", 22)]
        .map(|(n, i)| Record::Log(log_deletion(&format!("refs/heads/{n}"), i)));
    assert!(!in_[0].equal(&in_[1], SHA1));
    assert!(!in_[1].equal(&in_[2], SHA1));
    assert_eq!(in_[1].compare(&in_[2]), Ok(Ordering::Greater));
    // Comparison should be reversed for equal keys, because comparison is now
    // performed on the basis of update indices.
    assert_eq!(in_[0].compare(&in_[1]), Ok(Ordering::Less));

    in_[1] = in_[0].clone();
    assert!(in_[0].equal(&in_[1], SHA1));
    assert_eq!(in_[0].compare(&in_[1]), Ok(Ordering::Equal));
}

#[test]
fn log_record_compare_key() {
    let mut logs = [("a", 1), ("b", 2), ("a", 3)].map(|(n, i)| log_deletion(n, i));
    assert_eq!(logs[0].compare_key(&logs[1]), Ordering::Less);
    assert_eq!(logs[1].compare_key(&logs[0]), Ordering::Greater);
    logs[1].update_index = logs[0].update_index;
    assert_eq!(logs[0].compare_key(&logs[1]), Ordering::Less);
    assert_eq!(logs[0].compare_key(&logs[2]), Ordering::Greater);
    assert_eq!(logs[2].compare_key(&logs[0]), Ordering::Less);
    logs[2].update_index = logs[0].update_index;
    assert_eq!(logs[0].compare_key(&logs[2]), Ordering::Equal);
}

#[test]
fn log_record_roundtrip() {
    let in_ = [
        log_rec(
            "refs/heads/master",
            42,
            LogUpdate {
                new_hash: bits(1),
                old_hash: bits(2),
                name: "han-wen".into(),
                email: "hanwen@google.com".into(),
                message: Some("test".into()),
                time: 1577123507,
                tz_offset: 100,
            },
        ),
        log_deletion("refs/heads/master", 22),
        log_rec("branch", 33, LogUpdate { new_hash: bits(3), old_hash: bits(4), ..Default::default() }),
    ];
    assert_eq!(in_.each_ref().map(LogRecord::is_deletion), [false, true, false]);

    for l in in_ {
        let rec = Record::Log(l);
        check_copy(&rec);
        // Decoding must replace all old values.
        let mut out = Record::Log(log_rec(
            "old name",
            0,
            LogUpdate {
                name: "old name".into(),
                email: "old@email".into(),
                message: Some("old message".into()),
                ..Default::default()
            },
        ));
        roundtrip(&rec, &mut out);
    }
}

#[test]
fn key_roundtrip() {
    let mut buffer = [0; 1024];
    let (n, restart) = encode_key(&mut buffer, b"refs/heads/master", b"refs/tags/bla", 6).unwrap();
    assert!(!restart);
    assert!(n > 0);
    let mut key = b"refs/heads/master".to_vec();
    assert_eq!(decode_key(&mut key, &buffer), Ok((n, 6)));
    assert_eq!(key, b"refs/tags/bla");
}

#[test]
fn obj_record_comparison() {
    let id = [0, 1, 2, 3, 4, 5, 6];
    let offsets = [0, 16, 32, 48, 64, 80, 96, 112];
    let obj =
        |id: &[u8], offsets: &[u64]| Record::Obj(ObjRecord { hash_prefix: id.to_vec(), offsets: offsets.to_vec() });
    let mut in_ = [obj(&id, &offsets), obj(&id, &offsets[..5]), obj(&id[..5], &[])];
    assert!(!in_[0].equal(&in_[1], SHA1));
    assert_eq!(in_[0].compare(&in_[1]), Ok(Ordering::Equal));
    assert!(!in_[1].equal(&in_[2], SHA1));
    assert_eq!(in_[1].compare(&in_[2]), Ok(Ordering::Greater));
    in_[1] = obj(&id, &offsets);
    assert!(in_[0].equal(&in_[1], SHA1));
    assert_eq!(in_[0].compare(&in_[1]), Ok(Ordering::Equal));
}

#[test]
fn obj_record_roundtrip() {
    let till9 = [1, 2, 3, 4, 500, 600, 700, 800, 9000];
    for len in [3, 9, 0] {
        let rec = Record::Obj(ObjRecord { hash_prefix: vec![1, 2, 3, 4, 0], offsets: till9[..len].to_vec() });
        assert!(!rec.is_deletion());
        check_copy(&rec);
        roundtrip(&rec, &mut Record::Obj(ObjRecord::default()));
    }
}

#[test]
fn index_record_comparison() {
    let idx = |offset, key: &str| Record::Index(IndexRecord { offset, last_key: key.into() });
    let mut in_ = [idx(22, "refs/heads/master"), idx(32, "refs/heads/master"), idx(32, "refs/heads/branch")];
    assert!(!in_[0].equal(&in_[1], SHA1));
    assert_eq!(in_[0].compare(&in_[1]), Ok(Ordering::Equal));
    assert!(!in_[1].equal(&in_[2], SHA1));
    assert_eq!(in_[1].compare(&in_[2]), Ok(Ordering::Greater));
    in_[1] = idx(22, "refs/heads/master");
    assert!(in_[0].equal(&in_[1], SHA1));
    assert_eq!(in_[0].compare(&in_[1]), Ok(Ordering::Equal));
}

#[test]
fn index_record_roundtrip() {
    let rec = Record::Index(IndexRecord { offset: 42, last_key: b"refs/heads/master".to_vec() });
    check_copy(&rec);
    assert!(!rec.is_deletion());
    let mut key = Vec::new();
    rec.key(&mut key);
    assert_eq!(key, b"refs/heads/master");
    roundtrip(&rec, &mut Record::Index(IndexRecord::default()));
}
