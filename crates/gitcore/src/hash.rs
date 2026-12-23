//! Hash algorithms and object IDs. Ported from hash.c, hash.h and
//! sha1dc_git.c.

use crate::usage::b;
use sha2::Digest;
use std::fmt;

pub const MAX_RAWSZ: usize = 32;
pub const MAX_HEXSZ: usize = 64;
pub const SHA1_RAWSZ: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
#[repr(u32)]
pub enum HashAlgo {
    Sha1 = 1,
    Sha256 = 2,
}

pub const HASH_ALGOS: [HashAlgo; 2] = [HashAlgo::Sha1, HashAlgo::Sha256];

const fn padded(h: [u8; 20]) -> [u8; MAX_RAWSZ] {
    let mut out = [0; MAX_RAWSZ];
    let mut i = 0;
    while i < 20 {
        out[i] = h[i];
        i += 1;
    }
    out
}

const EMPTY_TREE_SHA1: ObjectId = ObjectId {
    hash: padded(*b"\x4b\x82\x5d\xc6\x42\xcb\x6e\xb9\xa0\x60\xe5\x4b\xf8\xd6\x92\x88\xfb\xee\x49\x04"),
    algo: HashAlgo::Sha1,
};
const EMPTY_BLOB_SHA1: ObjectId = ObjectId {
    hash: padded(*b"\xe6\x9d\xe2\x9b\xb2\xd1\xd6\x43\x4b\x8b\x29\xae\x77\x5a\xd8\xc2\xe4\x8c\x53\x91"),
    algo: HashAlgo::Sha1,
};
const EMPTY_TREE_SHA256: ObjectId = ObjectId {
    hash: *b"\x6e\xf1\x9b\x41\x22\x5c\x53\x69\xf1\xc1\x04\xd4\x5d\x8d\x85\xef\xa9\xb0\x57\xb5\x3b\x14\xb4\xb9\xb9\x39\xdd\x74\xde\xcc\x53\x21",
    algo: HashAlgo::Sha256,
};
const EMPTY_BLOB_SHA256: ObjectId = ObjectId {
    hash: *b"\x47\x3a\x0f\x4c\x3b\xe8\xa9\x36\x81\xa2\x67\xe3\xb1\xe9\xa7\xdc\xda\x11\x85\x43\x6f\xe1\x41\xf7\x74\x91\x20\xa3\x03\x72\x18\x13",
    algo: HashAlgo::Sha256,
};

impl HashAlgo {
    pub const fn name(self) -> &'static str {
        match self {
            HashAlgo::Sha1 => "sha1",
            HashAlgo::Sha256 => "sha256",
        }
    }

    /// The four-byte identifier stored in pack-related files.
    pub const fn format_id(self) -> u32 {
        match self {
            HashAlgo::Sha1 => 0x7368_6131,
            HashAlgo::Sha256 => 0x7332_3536,
        }
    }

    pub const fn rawsz(self) -> usize {
        match self {
            HashAlgo::Sha1 => SHA1_RAWSZ,
            HashAlgo::Sha256 => 32,
        }
    }

    pub const fn hexsz(self) -> usize {
        2 * self.rawsz()
    }

    pub const fn empty_tree(self) -> &'static ObjectId {
        match self {
            HashAlgo::Sha1 => &EMPTY_TREE_SHA1,
            HashAlgo::Sha256 => &EMPTY_TREE_SHA256,
        }
    }

    pub const fn empty_blob(self) -> &'static ObjectId {
        match self {
            HashAlgo::Sha1 => &EMPTY_BLOB_SHA1,
            HashAlgo::Sha256 => &EMPTY_BLOB_SHA256,
        }
    }

    pub const fn null_oid(self) -> ObjectId {
        ObjectId { hash: [0; MAX_RAWSZ], algo: self }
    }

    pub fn by_name(name: &[u8]) -> Option<HashAlgo> {
        HASH_ALGOS.into_iter().find(|a| a.name().as_bytes() == name)
    }

    pub fn by_id(id: u32) -> Option<HashAlgo> {
        HASH_ALGOS.into_iter().find(|a| a.format_id() == id)
    }

    pub fn by_length(rawsz: usize) -> Option<HashAlgo> {
        HASH_ALGOS.into_iter().find(|a| a.rawsz() == rawsz)
    }
}

/// An object name. Bytes past `algo.rawsz()` are always zero.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId {
    hash: [u8; MAX_RAWSZ],
    algo: HashAlgo,
}

impl ObjectId {
    /// `oidread()`: takes the first `rawsz` bytes of `raw`.
    pub fn from_raw(raw: &[u8], algo: HashAlgo) -> ObjectId {
        let mut hash = [0; MAX_RAWSZ];
        // The sizes are constants in each arm, which makes the copies cheap.
        match algo {
            HashAlgo::Sha1 => hash[..SHA1_RAWSZ].copy_from_slice(&raw[..SHA1_RAWSZ]),
            HashAlgo::Sha256 => hash.copy_from_slice(&raw[..MAX_RAWSZ]),
        }
        ObjectId { hash, algo }
    }

    pub fn algo(&self) -> HashAlgo {
        self.algo
    }

    pub fn raw(&self) -> &[u8] {
        &self.hash[..self.algo.rawsz()]
    }

    /// The name followed by zeros.
    pub fn padded(&self) -> &[u8; MAX_RAWSZ] {
        &self.hash
    }

    pub fn is_null(&self) -> bool {
        self.hash == [0; MAX_RAWSZ]
    }

    pub fn is_empty_tree(&self) -> bool {
        self == self.algo.empty_tree()
    }

    pub fn is_empty_blob(&self) -> bool {
        self == self.algo.empty_blob()
    }

    /// `oidhash()`: the leading bytes in native order.
    pub fn bucket_hash(&self) -> u32 {
        u32::from_ne_bytes([self.hash[0], self.hash[1], self.hash[2], self.hash[3]])
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut buf = [0; MAX_HEXSZ];
        f.pad(crate::hex::to_hex(self.raw(), &mut buf))
    }
}

impl fmt::Debug for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[derive(Clone)]
enum State {
    Sha1(Box<sha1_checked::Sha1>),
    Sha256(sha2::Sha256),
}

/// An incremental hash. SHA-1 input is checked for collision attacks.
#[derive(Clone)]
pub struct HashCtx(State);

impl HashCtx {
    pub fn new(algo: HashAlgo) -> HashCtx {
        HashCtx(match algo {
            // As in sha1dc_git.c, detect attacks but keep the standard digest.
            HashAlgo::Sha1 => State::Sha1(Box::new(sha1_checked::Builder::default().safe_hash(false).build())),
            HashAlgo::Sha256 => State::Sha256(sha2::Sha256::new()),
        })
    }

    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        match &mut self.0 {
            State::Sha1(c) => Digest::update(c.as_mut(), data),
            State::Sha256(c) => Digest::update(c, data),
        }
    }

    pub fn finish(self) -> ObjectId {
        match self.0 {
            State::Sha1(c) => {
                let r = c.try_finalize();
                let oid = ObjectId::from_raw(r.hash(), HashAlgo::Sha1);
                if r.has_collision() {
                    die!("SHA-1 appears to be part of a collision attack: {}", b(&oid.to_string()));
                }
                oid
            }
            State::Sha256(c) => ObjectId::from_raw(&c.finalize(), HashAlgo::Sha256),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_object_ids_match_their_contents() {
        for algo in HASH_ALGOS {
            for (header, want) in [("tree 0\0", algo.empty_tree()), ("blob 0\0", algo.empty_blob())] {
                let mut c = HashCtx::new(algo);
                c.update(header);
                assert_eq!(c.finish(), *want);
            }
        }
    }
}
