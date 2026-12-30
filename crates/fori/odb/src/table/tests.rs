use super::*;
use fori_core::{FileMode, TempFile};

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

#[test]
fn final_growth_stops_at_the_original_index_extent() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let mut raw = vec![0x42; MAX_BUCKET + 17];
    raw[MAX_BUCKET..].fill(0x71);
    std::fs::write(file.path(), &raw)?;
    let table = Table::open(file.path())?.ok_or("missing index")?;
    // The pinned descriptor can grow between stat and promotion. Check the
    // actual buffer extent, not just the returned (possibly truncated) slice.
    raw.extend_from_slice(&[0x99; 128]);
    std::fs::write(file.path(), &raw)?;
    let expected = &raw[..MAX_BUCKET + 17];
    assert_eq!(table.all()?, expected);
    let full = table.full.get().ok_or("not promoted")?;
    eprintln!("promoted {} bytes into {}", full.len(), full.capacity());
    assert_eq!(full.capacity(), expected.len());
    assert_eq!(table.bytes_read(), expected.len());
    Ok(())
}

#[test]
fn short_metadata_ranges_reserve_only_their_own_bytes() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    std::fs::write(file.path(), vec![0x17; SMALL + 1])?;
    let table = Table::open(file.path())?.ok_or("missing index")?;
    for len in 1..=9 {
        table.with(10..10 + len, |bytes| {
            assert_eq!(bytes, vec![0x17; len]);
            Ok(())
        })?;
    }
    let cache = table.cache.lock().map_err(|_| bad())?;
    assert_eq!(cache.bytes, 45);
    assert_eq!(cache.pages.iter().map(|(_, page)| page.capacity()).sum::<usize>(), cache.bytes);
    Ok(())
}

#[test]
fn fifo_pages_reuse_storage_but_not_the_old_row() -> Test {
    // Match the 256-word pages used for reverse index lookup.
    const PAGE: usize = 256 * 4;
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let bytes: Vec<_> = (0..80u8).flat_map(|n| [n; PAGE]).collect();
    std::fs::write(file.path(), &bytes)?;
    let table = Table::open(file.path())?.ok_or("missing index")?;
    let mut recycled = 0;
    for n in 0..PROMOTE {
        let range = n * PAGE..(n + 1) * PAGE;
        let oldest = {
            let cache = table.cache.lock().map_err(|_| bad())?;
            cache.pages.front().map(|(_, page)| page.as_ptr())
        };
        table.with(range.clone(), |data| {
            assert_eq!(data, &bytes[range.clone()]);
            if n >= 32 {
                assert_eq!(Some(data.as_ptr()), oldest);
                recycled += 1;
            }
            Ok(())
        })?;
        // A hit at the oldest resident page must not change FIFO order or
        // trigger promotion even after the last allowed miss.
        let first = (n + 1).saturating_sub(32) * PAGE;
        table.with(first..first + PAGE, |data| {
            assert_eq!(data, &bytes[first..first + PAGE]);
            Ok(())
        })?;
        let cache = table.cache.lock().map_err(|_| bad())?;
        assert_eq!(cache.pages.front().map(|(start, _)| *start), Some(first));
        assert_eq!(cache.bytes, (n + 1).min(32) * PAGE);
        assert_eq!(table.bytes_read(), (n + 1) * PAGE);
        assert!(!table.resident());
    }
    assert_eq!(recycled, 16);
    eprintln!("{PROMOTE} reverse pages: {recycled} recycled, {} bytes read", table.bytes_read());
    table.with(0..PAGE, |data| {
        assert_eq!(data, &bytes[..PAGE]);
        Ok(())
    })?;
    assert!(table.resident());
    assert_eq!(table.bytes_read(), PROMOTE * PAGE + bytes.len());
    assert!(table.cache.lock().map_err(|_| bad())?.pages.is_empty());
    Ok(())
}

#[test]
fn byte_budget_evicts_only_the_required_prefix() {
    let mut cache = Cache::default();
    let unit = MAX_BUCKET / 8;
    for (i, units) in [1, 2, 3, 2].into_iter().enumerate() {
        cache.pages.push_back((i, vec![i as u8; units * unit]));
        cache.bytes += units * unit;
    }
    // Freeing one unit is insufficient. The second victim is an exact fit.
    let page = cache.make_room(2 * unit).expect("second victim fits");
    assert_eq!(page.len(), 2 * unit);
    assert!(page.iter().all(|b| *b == 1));
    assert_eq!(cache.bytes, 5 * unit);
    assert_eq!(cache.pages.front().map(|p| p.0), Some(2));
    assert!(cache.make_room(3 * unit).is_none());
    assert_eq!(cache.bytes, 5 * unit);
    assert!(cache.make_room(4 * unit).is_none());
    assert_eq!(cache.bytes, 2 * unit);
    assert_eq!(cache.pages.front().map(|p| p.0), Some(3));
}

#[test]
fn failed_refills_and_callbacks_never_publish_evicted_bytes() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let mut bytes = vec![0x31; SMALL + 1];
    std::fs::write(file.path(), &bytes)?;
    let table = Table::open(file.path())?.ok_or("missing index")?;
    for start in (0..512).step_by(16) {
        table.with(start..start + 16, |_| Ok(()))?;
    }
    // An exact read can overwrite part of a victim before it hits EOF.
    std::fs::write(file.path(), &bytes[..520])?;
    assert!(table.with(512..528, |_| -> Result<()> { panic!("short page exposed") }).is_err());
    assert_eq!(table.cache.lock().map_err(|_| bad())?.bytes, 31 * 16);
    bytes[..16].fill(0x42);
    bytes[512..528].fill(0x53);
    std::fs::write(file.path(), &bytes)?;
    let get = |start| table.with(start..start + 16, |data| Ok(data.to_vec()));
    assert_eq!(get(0)?, [0x42; 16]);
    assert!(
        table
            .with(512..528, |data| {
                assert_eq!(data, [0x53; 16]);
                Err::<(), _>(bad())
            })
            .is_err()
    );
    assert_eq!(table.cache.lock().map_err(|_| bad())?.bytes, 31 * 16);
    bytes[512..528].fill(0x64);
    std::fs::write(file.path(), &bytes)?;
    assert_eq!(get(512)?, [0x64; 16]);
    assert_eq!(table.cache.lock().map_err(|_| bad())?.bytes, 32 * 16);
    Ok(())
}

// Check the actual fanout path against a linear bytewise oracle. The padding
// preceding each v1 name is an offset, not part of its ordering key.
fn compare_bucket(width: usize, padding: usize) -> Result<()> {
    let key = vec![0x80; width];
    let mut names = vec![key.clone(), key.clone()];
    for byte in 1..width {
        for value in [0x7f, 0x81] {
            let mut name = key.clone();
            *name.get_mut(byte).ok_or_else(bad)? = value;
            // Later bytes order the opposite way to the first difference.
            name.get_mut(byte + 1..).ok_or_else(bad)?.fill(if value < 0x80 { 255 } else { 0 });
            names.push(name);
        }
    }
    names.sort();
    let mut limits = Box::new([1; 257]);
    limits.get_mut(129..).ok_or_else(bad)?.fill(u32::try_from(names.len() + 1).map_err(|_| bad())?);
    let fan = Fanout(limits);
    let mut raw = vec![0x42; 3 + width + padding];
    for name in &names {
        raw.extend(std::iter::repeat_n(0xff, padding));
        raw.extend_from_slice(name);
    }
    let table = Table::memory(raw);
    let check = |id: &[u8]| -> Result<()> {
        let row = names.iter().take_while(|n| n.as_slice() < id).count();
        let found = names.get(row).is_some_and(|n| n == id);
        assert_eq!(fan.search(&table, id, 3 + padding, width + padding)?, (row + 1, found));
        Ok(())
    };
    for name in names.iter().rev() {
        check(name)?;
        let mut miss = name.clone();
        *miss.last_mut().ok_or_else(bad)? ^= 0x40;
        check(&miss)?;
    }
    assert!(fan.search(&table, &key, 4 + padding, width + padding).is_err());
    Ok(())
}

#[test]
fn fanout_keeps_unsigned_counts_until_checked_offset_arithmetic() -> Result<()> {
    let mut raw = 0x7fff_ffffu32.to_be_bytes().repeat(128);
    raw.extend_from_slice(&0x8000_0000u32.to_be_bytes());
    raw.extend_from_slice(&u32::MAX.to_be_bytes().repeat(127));
    let fan = Fanout::parse(&raw)?;
    assert_eq!(std::mem::size_of_val(&*fan.0), 257 * 4);
    assert_eq!(fan.count(), u32::MAX as usize);
    assert_eq!(fan.buckets().nth(128), Some((128, 0x8000_0000)));
    let table = Table::memory(Vec::new());
    assert_eq!(fan.search(&table, &[255; 20], 0, 20)?, (u32::MAX as usize, false));
    assert!(fan.search(&table, &[128; 20], 0, 20).is_err());
    assert!(fan.search(&table, &[129; 32], 1, usize::MAX).is_err());
    raw[128 * 4] = 0;
    assert!(Fanout::parse(&raw).is_err());
    assert!(Fanout::parse(&raw[..1023]).is_err());
    Ok(())
}

#[test]
fn packed_names_match_byte_order_at_every_position() -> Result<()> {
    for width in [20, 32] {
        for padding in [0, 4] {
            compare_bucket(width, padding)?;
        }
    }
    Ok(())
}

#[test]
fn wrong_bucket_byte_never_aliases_a_name() -> Result<()> {
    let mut limits = Box::new([0; 257]);
    limits.get_mut(129..).ok_or_else(bad)?.fill(2);
    let fan = Fanout(limits);
    let mut raw = vec![0; 40];
    *raw.first_mut().ok_or_else(bad)? = 127;
    *raw.get_mut(20).ok_or_else(bad)? = 129;
    let mut key = [0; 20];
    key[0] = 128;
    assert_eq!(fan.search(&Table::memory(raw), &key, 0, 20)?, (1, false));
    Ok(())
}
