//! `git show-index`. Ported from builtin/show-index.c.

use crate::hash::{HashAlgo, ObjectId};
use crate::packfile::PACK_IDX_SIGNATURE;
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::stdio::stdin;
use std::cell::RefCell;

const USAGE: &[&str] = &["git show-index [--object-format=<hash-algorithm>] < <pack-idx-file>"];

/// `fread()` of one item: false if there is less.
fn fill(buf: &mut [u8]) -> bool {
    stdin().read(buf) == buf.len()
}

fn fill_be32() -> Option<u32> {
    let mut buf = [0; 4];
    fill(&mut buf).then(|| u32::from_be_bytes(buf))
}

pub fn cmd_show_index(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let hash_name: RefCell<OptString> = RefCell::default();
    let options = [opt_string(0, "object-format", &hash_name, "hash-algorithm", "specify the hash algorithm to use")];
    parse_options(&mut args, prefix, &options, USAGE, 0);

    if let Some(name) = &*hash_name.borrow() {
        r.set_hash_algo(HashAlgo::by_name(name).unwrap_or_else(|| die!("Unknown hash algorithm")));
    }
    // Fallback to SHA1 if we are running outside of a repository.
    //
    // TODO: If a future implementation of index file version encodes the hash
    //       algorithm in its header, enable show-index to infer it from the
    //       header rather than relying on repository context or a default fallback.
    if r.hash_algo_opt().is_none() {
        warning!("assuming SHA-1; use --object-format to override");
        r.set_hash_algo(HashAlgo::Sha1);
    }
    let algo = r.hash_algo();
    let hashsz = algo.rawsz();

    let mut top_index = [0; 256 * 4];
    if !fill(&mut top_index[..2 * 4]) {
        die!("unable to read header");
    }
    let version = if top_index[..4] == PACK_IDX_SIGNATURE.to_be_bytes() {
        if top_index[4..8] != 2u32.to_be_bytes() {
            die!("unknown index version");
        }
        if !fill(&mut top_index) {
            die!("unable to read index");
        }
        2
    } else {
        if !fill(&mut top_index[2 * 4..]) {
            die!("unable to read index");
        }
        1
    };
    let mut nr = 0;
    for n in top_index.as_chunks().0 {
        let n = u32::from_be_bytes(*n);
        if n < nr {
            die!("corrupt index file");
        }
        nr = n;
    }
    if version == 1 {
        let mut entry = vec![0; 4 + hashsz];
        for i in 0..nr {
            if !fill(&mut entry) {
                die!("unable to read entry {}/{}", i, nr);
            }
            let (offset, hash) = entry.split_first_chunk().unwrap();
            printf!("{} {}\n", u32::from_be_bytes(*offset), ObjectId::from_raw(hash, algo));
        }
        return 0;
    }

    let mut hash = vec![0; hashsz];
    let mut oids = Vec::new();
    for i in 0..nr {
        if !fill(&mut hash) {
            die!("unable to read sha1 {}/{}", i, nr);
        }
        oids.push(ObjectId::from_raw(&hash, algo));
    }
    let crcs: Vec<u32> =
        (0..nr).map(|i| fill_be32().unwrap_or_else(|| die!("unable to read crc {}/{}", i, nr))).collect();
    let offs: Vec<u32> =
        (0..nr).map(|i| fill_be32().unwrap_or_else(|| die!("unable to read 32b offset {}/{}", i, nr))).collect();
    let mut off64_nr = 0;
    for ((oid, crc), off) in oids.iter().zip(crcs).zip(offs) {
        let mut offset = u64::from(off);
        if off & 0x80000000 != 0 {
            if off & 0x7fffffff != off64_nr {
                die!("inconsistent 64b offset index");
            }
            let mut off64 = [0; 8];
            if !fill(&mut off64) {
                die!("unable to read 64b offset {}", off64_nr);
            }
            offset = u64::from_be_bytes(off64);
            off64_nr += 1;
        }
        printf!("{} {} ({:08x})\n", offset, oid, crc);
    }
    0
}
