//! Compressed bitmaps: E24 to E26.

use crate::ewah::EwahBitmap;
use crate::proofs::reporting;

/// Words of a compressed bitmap, and its serialized form: the number of bits, that of the words, the words, a position.
const WORDS: usize = 3;
const EWAH_ROOM: usize = 12 + 8 * WORDS;

/// The serialized form of any bitmap with `N` words, which has `SIZE` bytes. Each number of words has a run of its own, so that the
/// sizes of the buffers are known to the solver.
fn ewah_with<const N: usize, const SIZE: usize>() -> (EwahBitmap, [u8; SIZE]) {
    let mut map: [u8; SIZE] = kani::any();
    map[4..8].copy_from_slice(&(N as u32).to_be_bytes());
    let mut ewah = EwahBitmap::new();
    assert!(ewah.read_mmap(&map) == Some(SIZE), "all of it is read");
    (ewah, map)
}

fn ewah_round_trip<const N: usize, const SIZE: usize>() {
    let (ewah, map) = ewah_with::<N, SIZE>();
    let (mut out, mut at) = ([0; SIZE], 0);
    let written = ewah.serialize_to(|data| {
        for &c in data {
            out[at] = c;
            at += 1;
        }
        true
    });
    assert!(written == Some(SIZE) && at == SIZE, "length");
    let i: usize = kani::any_where(|&i| i < SIZE);
    assert!(out[i] == map[i], "the same bytes");
}

fn ewah_iterates<const N: usize, const SIZE: usize>() {
    let (ewah, map) = ewah_with::<N, SIZE>();
    for i in 0..N {
        let word = u64::from_be_bytes(*map[8 + 8 * i..].first_chunk::<8>().unwrap());
        kani::assume((word >> 1) & 0xffff_ffff <= 2);
    }
    if let Some(bits) = ewah.checked_len() {
        let mut n = 0;
        for _ in ewah.iter() {
            n += 1;
        }
        assert!(64 * n == bits, "as many words as promised");
        kani::cover!(N < 3 || n > 3, "runs and literal words");
    }
    kani::cover!(N == 0 || ewah.checked_len().is_none(), "words are missing");
}

/// `each_bit()` is only called for bitmaps that `checked_len()` accepts. The words are run length words with any run of zeros or
/// literal words of at most three bits, in one of the orders that there are: `literals` has the number behind each run length word.
fn ewah_bits<const N: usize, const SIZE: usize>(literals: &[u64]) {
    let mut map = [0; SIZE];
    map[4..8].copy_from_slice(&(N as u32).to_be_bytes());
    let mut at = 0;
    for &n in literals {
        let run: u32 = kani::any();
        map[8 + 8 * at..16 + 8 * at].copy_from_slice(&(n << 33 | u64::from(run) << 1).to_be_bytes());
        at += 1;
        for _ in 0..n {
            let mut word = 0u64;
            for _ in 0..3 {
                let (bit, set): (u32, bool) = (kani::any_where(|&bit| bit < 64), kani::any());
                word |= u64::from(set) << bit;
            }
            map[8 + 8 * at..16 + 8 * at].copy_from_slice(&word.to_be_bytes());
            at += 1;
        }
    }
    let mut ewah = EwahBitmap::new();
    assert!(at == N && ewah.read_mmap(&map) == Some(SIZE), "all of it is read");
    let Some(bits) = ewah.checked_len() else { panic!("it is complete") };
    let mut next = 0;
    ewah.each_bit(|at| {
        assert!(next <= at && at < bits, "ascending, within the bitmap");
        next = at + 1;
    });
    kani::cover!(literals.iter().all(|&n| n == 0) || next > 1 << 37, "a long run and a literal word");
}

reporting! {
    #[kani::unwind(9)]
    fn e26_ewah_bits_are_in_bounds() {
        ewah_bits::<1, 20>(&[0]);
        ewah_bits::<2, 28>(&[1]);
        ewah_bits::<2, 28>(&[0, 0]);
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(9)]
    fn e26_ewah_bits_of_two_literal_words() {
        ewah_bits::<3, 36>(&[2]);
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(9)]
    fn e26_ewah_bits_of_a_literal_word_and_a_run() {
        ewah_bits::<3, 36>(&[1, 0]);
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(9)]
    fn e26_ewah_bits_of_a_run_and_a_literal_word() {
        ewah_bits::<3, 36>(&[0, 1]);
        kani::cover!(true, "the end is reached");
    }

    /// A run of ones is given out bit by bit.
    #[kani::unwind(66)]
    fn e26_ewah_bits_of_a_run() {
        let mut ewah = EwahBitmap::new();
        ewah.add_empty_words(true, 1);
        let mut next = 0;
        ewah.each_bit(|at| {
            assert!(at == next, "each bit of the run");
            next += 1;
        });
        assert!(next == 64, "all of them");
        kani::cover!(true, "the end is reached");
    }

    /// The reader takes each bitmap for one of these forms, so that these are all values that there are.
    #[kani::unwind(30)]
    fn e24_ewah_round_trip() {
        ewah_round_trip::<0, 12>();
        ewah_round_trip::<1, 20>();
        ewah_round_trip::<2, 28>();
        kani::cover!(true, "the end is reached");
    }

    /// Runs of at most two words, since a run has up to 2^32; whether the words fit does not depend on it.
    #[kani::unwind(9)]
    fn e26_ewah_iterates_in_bounds() {
        ewah_iterates::<0, 12>();
        ewah_iterates::<1, 20>();
        ewah_iterates::<2, 28>();
        ewah_iterates::<3, 36>();
        kani::cover!(true, "the end is reached");
    }

    /// Any run lengths: the sum cannot overflow without being noticed.
    #[kani::unwind(6)]
    fn e26_ewah_length_is_total() {
        let _ = ewah_with::<0, 12>().0.checked_len();
        let _ = ewah_with::<1, 20>().0.checked_len();
        let _ = ewah_with::<2, 28>().0.checked_len();
        let _ = ewah_with::<3, 36>().0.checked_len();
        kani::cover!(true, "the end is reached");
    }

    /// Up to `WORDS` words, and any end of the input. Each number and each end has a run of its own, so that the solver knows the sizes.
    #[kani::unwind(38)]
    fn e26_ewah_reader_is_total() {
        let mut map: [u8; EWAH_ROOM] = kani::any();
        for words in 0..=WORDS {
            map[4..8].copy_from_slice(&(words as u32).to_be_bytes());
            for end in 0..=EWAH_ROOM {
                let used = EwahBitmap::new().read_mmap(&map[..end]);
                let size = 12 + 8 * words;
                assert!(used == if end < size { None } else { Some(size) }, "it reads all of the bitmap or refuses");
            }
        }
        kani::cover!(true, "the end is reached");
    }

    /// More words than there are.
    #[kani::unwind(6)]
    fn e26_ewah_reader_refuses_more_words() {
        let map: [u8; EWAH_ROOM] = kani::any();
        kani::assume(map[4] != 0 || map[5] != 0 || map[6] != 0 || usize::from(map[7]) > WORDS);
        let end: usize = kani::any_where(|&end| end <= EWAH_ROOM);
        assert!(EwahBitmap::new().read_mmap(&map[..end]).is_none(), "refused");
        kani::cover!(true, "the end is reached");
    }
}

/// A way to add one or two words. Each has a run of its own, so that the solver knows the sizes.
#[derive(Clone, Copy)]
enum Way {
    /// A word that is not all zeros or all ones.
    Literal,
    Zeros,
    Ones,
    Empty(bool, usize),
    Dirty(bool, usize),
}

const WAYS: [Way; 11] = [
    Way::Literal,
    Way::Zeros,
    Way::Ones,
    Way::Empty(false, 1),
    Way::Empty(false, 2),
    Way::Empty(true, 1),
    Way::Empty(true, 2),
    Way::Dirty(false, 1),
    Way::Dirty(false, 2),
    Way::Dirty(true, 1),
    Way::Dirty(true, 2),
];

/// Adds any words in this way, both to the bitmap and to a plain list.
fn add_any(ewah: &mut EwahBitmap, list: &mut [u64; 4], len: &mut usize, way: Way) {
    let words: [u64; 2] = kani::any();
    let (added, n) = match way {
        Way::Literal => {
            kani::assume(words[0] != 0 && words[0] != u64::MAX);
            ewah.add(words[0]);
            (words, 1)
        }
        Way::Zeros => {
            ewah.add(0);
            ([0; 2], 1)
        }
        Way::Ones => {
            ewah.add(u64::MAX);
            ([u64::MAX; 2], 1)
        }
        Way::Empty(flag, n) => {
            ewah.add_empty_words(flag, n);
            (if flag { [u64::MAX; 2] } else { [0; 2] }, n)
        }
        Way::Dirty(negate, n) => {
            ewah.add_dirty_words(&words[..n], negate);
            (if negate { [!words[0], !words[1]] } else { words }, n)
        }
    };
    list[*len] = added[0];
    if n == 2 {
        list[*len + 1] = added[1];
    }
    *len += n;
}

fn ewah_returns(first: Way, second: Way) {
    let (mut ewah, mut list, mut len) = (EwahBitmap::new(), [0; 4], 0);
    add_any(&mut ewah, &mut list, &mut len, first);
    add_any(&mut ewah, &mut list, &mut len, second);
    assert!(ewah.bit_size() == 64 * len, "number of bits");
    let at: usize = kani::any_where(|&at| at < len);
    let mut n = 0;
    for word in ewah.iter() {
        assert!(n != at || word == list[at], "the words");
        n += 1;
    }
    assert!(n == len, "number of words");
}

reporting! {
    /// Any one word. Not shown is what `add()` of a word that is not all zeros or all ones leaves for a second addition; the others have
    /// all other pairs.
    #[kani::unwind(12)]
    fn e25_ewah_returns_one_word() {
        let word: u64 = kani::any();
        let mut ewah = EwahBitmap::new();
        ewah.add(word);
        let mut n = 0;
        for got in ewah.iter() {
            assert!(got == word, "the words");
            n += 1;
        }
        assert!(n == 1 && ewah.bit_size() == 64, "number of words");
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(12)]
    fn e25_ewah_returns_what_was_added_to_equal_bits() {
        for second in WAYS {
            ewah_returns(Way::Zeros, second);
            ewah_returns(Way::Ones, second);
        }
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(12)]
    fn e25_ewah_returns_what_was_added_to_zeros() {
        ewah_returns_after(&WAYS[3..5]);
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(12)]
    fn e25_ewah_returns_what_was_added_to_ones() {
        ewah_returns_after(&WAYS[5..7]);
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(12)]
    fn e25_ewah_returns_what_was_added_to_one_word() {
        ewah_returns_after(&WAYS[7..8]);
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(12)]
    fn e25_ewah_returns_what_was_added_to_two_words() {
        ewah_returns_after(&WAYS[8..9]);
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(12)]
    fn e25_ewah_returns_what_was_added_to_one_negated_word() {
        ewah_returns_after(&WAYS[9..10]);
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(12)]
    fn e25_ewah_returns_what_was_added_to_two_negated_words() {
        ewah_returns_after(&WAYS[10..]);
        kani::cover!(true, "the end is reached");
    }

    /// Bits that fill two words, which become a run.
    #[kani::unwind(129)]
    fn e25_ewah_joins_full_words() {
        let mut ewah = EwahBitmap::new();
        for bit in 0..128 {
            ewah.set(bit);
        }
        let mut n = 0;
        for word in ewah.iter() {
            assert!(word == u64::MAX, "the bits");
            n += 1;
        }
        assert!(n == 2 && ewah.bit_size() == 128 && ewah.buffer_size() == 1, "one run of two words");
        kani::cover!(true, "the end is reached");
    }

    /// With at least one word between the two bits, which becomes a run.
    #[kani::unwind(12)]
    fn e25_ewah_returns_bits_with_a_gap() {
        for bits in [[0, 128], [63, 128], [1, 191], [63, 191]] {
            ewah_returns_bits(bits);
        }
        kani::cover!(true, "the end is reached");
    }

    /// Bits at both sides of the ends of the words.
    #[kani::unwind(12)]
    fn e25_ewah_returns_the_bits() {
        for first in [0, 1, 62, 63] {
            for second in [1, 2, 62, 63, 64, 65, 126, 127] {
                if first < second {
                    ewah_returns_bits([first, second]);
                }
            }
        }
        kani::cover!(true, "the end is reached");
    }
}

fn ewah_returns_after(ways: &[Way]) {
    for first in ways {
        for second in WAYS {
            ewah_returns(*first, second);
        }
    }
}

fn ewah_returns_bits(bits: [usize; 2]) {
    let mut ewah = EwahBitmap::new();
    for bit in bits {
        ewah.set(bit);
    }
    assert!(ewah.bit_size() == bits[1] + 1, "number of bits");
    let at: usize = kani::any_where(|&at| at < 192);
    let mut n = 0;
    for word in ewah.iter() {
        assert!(n != at / 64 || (word >> (at % 64) & 1 != 0) == bits.contains(&at), "the bits");
        n += 1;
    }
    assert!(n == bits[1] / 64 + 1, "number of words");
}
