use super::*;

/// Bit positions with runs of zeros, runs of ones and scattered bits.
fn positions(seed: u64) -> Vec<usize> {
    let mut x = seed | 1;
    let mut next = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n) as usize
    };
    let (mut pos, mut out) = (0, Vec::new());
    for _ in 0..40 {
        match next(3) {
            0 => pos += next(1000),
            1 => {
                let len = next(500);
                out.extend(pos..pos + len);
                pos += len;
            }
            _ => {
                for _ in 0..next(60) {
                    pos += 1 + next(9);
                    out.push(pos);
                }
                pos += 1;
            }
        }
    }
    out
}

fn build(bits: &[usize]) -> (Bitmap, EwahBitmap) {
    let (mut bitmap, mut ewah) = (Bitmap::new(), EwahBitmap::new());
    for &pos in bits {
        bitmap.set(pos);
        ewah.set(pos);
    }
    (bitmap, ewah)
}

fn bits_of(ewah: &EwahBitmap) -> Vec<usize> {
    let mut out = Vec::new();
    ewah.each_bit(|pos| out.push(pos));
    out
}

#[test]
fn representations_agree() {
    for seed in 1..200 {
        let bits = positions(seed);
        let (bitmap, ewah) = build(&bits);
        assert_eq!(bits_of(&ewah), bits);
        assert_eq!(bits_of(&bitmap.to_ewah()), bits);
        assert!(bitmap.equals_ewah(&ewah) && Bitmap::from_ewah(&ewah).equals(&bitmap));
        assert_eq!((bitmap.popcount(), ewah.popcount()), (bits.len(), bits.len()));
        assert_eq!(bitmap.is_empty(), bits.is_empty());

        let mut buf = Vec::new();
        assert_eq!(ewah.serialize_strbuf(&mut buf), buf.len());
        buf.extend_from_slice(b"rest");
        let mut read = EwahBitmap::new();
        assert_eq!(read.read_mmap(&buf), Some(buf.len() - 4));
        assert_eq!((bits_of(&read), read.checksum()), (bits, ewah.checksum()));
    }
}

#[test]
fn set_operations() {
    for seed in 1..200 {
        let (a_bits, b_bits) = (positions(seed), positions(seed + 1000));
        let ((a, a_ewah), (b, b_ewah)) = (build(&a_bits), build(&b_bits));

        let mut xor = ewah_pool_new();
        ewah_xor(&a_ewah, &b_ewah, &mut xor);
        let mut union = a.clone();
        union.or(&b);
        let mut union2 = a.clone();
        union2.or_ewah(&b_ewah);
        assert!(union.equals(&union2));
        let or_words: Vec<u64> = EwahOrIterator::new([&a_ewah, &b_ewah]).collect();
        assert!(union.equals(&Bitmap { words: or_words }));

        let (mut a_only, mut b_only) = (a.clone(), b.clone());
        a_only.and_not(&b);
        b_only.and_not(&a);
        a_only.or(&b_only);
        assert!(a_only.equals_ewah(&xor));
        ewah_pool_free(xor);

        assert!(!a.is_not_subset(&union) && a_ewah.is_subset(&union));
        assert_eq!(union.is_not_subset(&a), b_bits.iter().any(|&pos| !a.get(pos)));
        assert_eq!(b_ewah.is_subset(&a), !b.is_not_subset(&a));
    }
}

#[test]
fn unset_ignores_missing_words() {
    let mut bitmap = Bitmap::with_words(0);
    bitmap.unset(5);
    bitmap.set(70);
    assert!(bitmap.get(70) && !bitmap.get(7000));
    bitmap.unset(70);
    assert!(bitmap.is_empty());
}

#[test]
fn truncated_input_is_rejected() {
    let mut buf = Vec::new();
    build(&[1, 100, 1000]).1.serialize_strbuf(&mut buf);
    for len in 0..buf.len() {
        assert_eq!(EwahBitmap::new().read_mmap(&buf[..len]), None);
    }
}
