//! Similarity estimation. Ported from diffcore-delta.c.
//!
//! Idea here is very simple.
//!
//! Almost all data we are interested in are text, but sometimes we have
//! to deal with binary data.  So we cut them into chunks delimited by
//! LF byte, or 64-byte sequence, whichever comes first, and hash them.
//!
//! For those chunks, if the source buffer has more instances of it
//! than the destination buffer, that means the difference are the
//! number of bytes not copied from source to destination.  If the
//! counts are the same, everything was copied from source to
//! destination.  If the destination has more, everything was copied,
//! and destination added more.
//!
//! We are doing an approximation so we do not really have to waste
//! memory by actually storing the sequence.  We just hash them into
//! somewhere around 2^16 hashbuckets and count the occurrences.

/// Wild guess at the initial hash size
const INITIAL_HASH_SIZE: u32 = 9;

/// We leave more room in smaller hash but do not let it
/// grow to have unused hole too much.
fn initial_free(sz_log2: u32) -> i32 {
    (1 << sz_log2) * (sz_log2 as i32 - 3) / sz_log2 as i32
}

/// A prime rather carefully chosen between 2^16..2^17, so that
/// HASHBASE < INITIAL_FREE(17).  We want to keep the maximum hashtable
/// size under the current 2<<17 maximum, which can hold this many
/// different values before overflowing to hashtable of size 2<<18.
const HASHBASE: u32 = 107_927;

#[derive(Clone, Copy, Default)]
struct Spanhash {
    hashval: u32,
    cnt: u32,
}

/// `struct spanhash_top`: the number of bytes per chunk hash, sorted by hash.
/// Callers cache it like the `cnt_data` of a filespec.
pub struct SpanhashTop {
    data: Vec<Spanhash>,
}

struct Table {
    alloc_log2: u32,
    free: i32,
    data: Vec<Spanhash>,
}

impl Table {
    fn new(alloc_log2: u32) -> Table {
        Table { alloc_log2, free: initial_free(alloc_log2), data: vec![Spanhash::default(); 1 << alloc_log2] }
    }

    fn add(&mut self, hashval: u32, cnt: u32) {
        let mask = self.data.len() - 1;
        let mut bucket = hashval as usize & mask;
        loop {
            let h = &mut self.data[bucket];
            if h.cnt == 0 {
                *h = Spanhash { hashval, cnt };
                self.free -= 1;
                if self.free < 0 {
                    self.rehash();
                }
                return;
            }
            if h.hashval == hashval {
                h.cnt = h.cnt.wrapping_add(cnt);
                return;
            }
            bucket = (bucket + 1) & mask;
        }
    }

    fn rehash(&mut self) {
        let orig = std::mem::replace(self, Table::new(self.alloc_log2 + 1));
        for o in orig.data.iter().filter(|o| o.cnt != 0) {
            self.add(o.hashval, o.cnt);
        }
    }
}

/// `hash_chars()`. `is_text` is the negated `diff_filespec_is_binary()`.
pub fn hash_chars(data: &[u8], is_text: bool) -> SpanhashTop {
    let mut hash = Table::new(INITIAL_HASH_SIZE);
    let mut n = 0;
    let (mut accum1, mut accum2) = (0u32, 0u32);
    let hashval = |accum1: u32, accum2: u32| accum1.wrapping_add(accum2.wrapping_mul(0x61)) % HASHBASE;

    for (i, &c) in data.iter().enumerate() {
        // Ignore CR in CRLF sequence if text
        if is_text && c == b'\r' && data.get(i + 1) == Some(&b'\n') {
            continue;
        }

        let old_1 = accum1;
        accum1 = (accum1 << 7) ^ (accum2 >> 25);
        accum2 = (accum2 << 7) ^ (old_1 >> 25);
        accum1 = accum1.wrapping_add(u32::from(c));
        n += 1;
        if n < 64 && c != b'\n' {
            continue;
        }
        hash.add(hashval(accum1, accum2), n);
        n = 0;
        accum1 = 0;
        accum2 = 0;
    }
    if n > 0 {
        hash.add(hashval(accum1, accum2), n);
    }

    let mut data = hash.data;
    data.retain(|h| h.cnt != 0);
    data.sort_unstable_by_key(|h| h.hashval);
    SpanhashTop { data }
}

/// The comparison of `diffcore_count_changes()`: returns the number of bytes
/// copied from the source and the number of bytes added.
pub fn count_changes(src: &SpanhashTop, dst: &SpanhashTop) -> (u64, u64) {
    let (mut sc, mut la) = (0, 0);
    let mut dst = dst.data.iter().peekable();

    for s in &src.data {
        while let Some(d) = dst.next_if(|d| d.hashval < s.hashval) {
            la += u64::from(d.cnt);
        }
        let dst_cnt = dst.next_if(|d| d.hashval == s.hashval).map_or(0, |d| d.cnt);
        la += u64::from(dst_cnt.saturating_sub(s.cnt));
        sc += u64::from(dst_cnt.min(s.cnt));
    }
    la += dst.map(|d| u64::from(d.cnt)).sum::<u64>();
    (sc, la)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(a: &[u8], b: &[u8], is_text: bool) -> (u64, u64) {
        count_changes(&hash_chars(a, is_text), &hash_chars(b, is_text))
    }

    #[test]
    fn counts_copied_and_added_bytes() {
        assert_eq!(count(b"a\nbb\nccc\n", b"ccc\na\ndddd\na\n", true), (6, 7));
        assert_eq!(count(b"", b"xyz", true), (0, 3));
        assert_eq!(count(b"a\r\nb\r\n", b"a\nb\n", true), (4, 0));
        assert_eq!(count(b"a\r\nb\r\n", b"a\nb\n", false), (0, 4));
    }

    #[test]
    fn table_grows() {
        let lines: Vec<u8> = (0..50_000).flat_map(|i| format!("{i}\n").into_bytes()).collect();
        assert_eq!(count(&lines, &lines, true), (lines.len() as u64, 0));
    }
}
