// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Not from upstream: damaged tables must give errors, never panics or endless
//! loops.

use super::*;
use crate::reftable::basics::put_be32;
use crate::reftable::block::footer_size;
use crate::reftable::system::crc32;

/// Uses everything that reads from a table, ignoring errors.
fn exercise(buf: Vec<u8>, limit: usize) {
    let Ok(table) = Table::new(BlockSource::from_buf(buf), b"name") else { return };
    let table = Rc::new(table);
    let mut r = RefRecord::default();
    let mut l = LogRecord::default();

    for name in [&b""[..], b"refs/heads/050", b"zzz"] {
        let mut it = table.init_ref_iterator().unwrap();
        if it.seek_ref(name) == Ok(true) {
            assert!((0..limit).any(|_| it.next_ref(&mut r) != Ok(true)));
        }
        let mut it = table.init_log_iterator().unwrap();
        if it.seek_log(name) == Ok(true) {
            assert!((0..limit).any(|_| it.next_log(&mut l) != Ok(true)));
        }
    }
    if let Ok(mut it) = table.refs_for(&hash(&[7])) {
        assert!((0..limit).any(|_| it.next_ref(&mut r) != Ok(true)));
    }
    let mut it = table.block_iterator();
    let mut key = Vec::new();
    assert!((0..limit).any(|_| match it.next_block() {
        Ok(Some(block)) => {
            let _ = block.first_key(&mut key);
            false
        }
        _ => true,
    }));
}

#[test]
fn mutated_tables_do_not_panic() {
    let mut seed = 0x2545f4914f6cdd1d_u64;
    let mut rand = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };

    for (hash_id, version) in [(Hash::Sha1, 1), (Hash::Sha256, 2)] {
        let mut refs: Vec<_> =
            (0..100).map(|i| ref_rec(&format!("refs/heads/{i:03}"), 1, RefValue::Val1(hash(&[i])))).collect();
        refs.push(ref_rec("HEAD", 1, symref("refs/heads/000")));
        let mut logs: Vec<_> =
            (0..50).map(|i| log_rec(&format!("refs/heads/{i:03}"), 1, LogUpdate::default())).collect();
        let opts = WriteOptions { block_size: 150, ..Default::default() };
        let buf = write_to_buf(&mut refs, &mut logs, hash_id, &opts);
        let footer = buf.len() - footer_size(version);

        for _ in 0..3_000 {
            let mut damaged = buf.clone();
            for _ in 0..=rand(3) {
                // Hit the footer often, as it has the offsets.
                let pos = if rand(4) == 0 { footer + rand(buf.len() - footer) } else { rand(buf.len()) };
                damaged[pos] = match rand(4) {
                    0 => 0,
                    1 => 0xff,
                    2 => damaged[pos] ^ (1 << rand(8)),
                    _ => rand(256) as u8,
                };
            }
            if rand(4) != 0 {
                // The header is repeated in the footer.
                let n = header_size(version);
                let header = damaged[footer..footer + n].to_vec();
                damaged[..n].copy_from_slice(&header);
            }
            let end = damaged.len() - 4;
            let crc = crc32(&damaged[footer..end]);
            put_be32(&mut damaged[end..], crc);
            exercise(damaged, 100_000);
        }

        for len in 0..buf.len() {
            exercise(buf[..len].to_vec(), 100_000);
        }
    }
}
