use super::*;
use fori_core::{FileMode, TempFile};

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

#[test]
fn resident_tables_do_not_carry_the_page_cache() {
    use crate::index::Index;
    use std::mem::size_of;
    eprintln!(
        "table {} reverse slot {} indexes {} {}",
        size_of::<Table>(),
        size_of::<OnceLock<Option<Table>>>(),
        size_of::<Index<fori_core::Sha1>>(),
        size_of::<Index<fori_core::Sha256>>()
    );
    // Include the test-only read counter in the limit.
    assert!(size_of::<Table>() <= 7 * size_of::<usize>());
}

#[test]
fn fixed_headers_borrow_the_resident_image_before_and_after_promotion() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let raw: Vec<_> = (0..=SMALL).map(|n| (n % 251) as u8).collect();
    for len in [SMALL - 1, SMALL, SMALL + 1] {
        std::fs::write(file.path(), &raw[..len])?;
        let table = Table::open(file.path())?.ok_or("missing index")?;
        let paged = len > SMALL;
        assert_eq!(table.backing().is_ok(), paged);
        assert_eq!(table.resident(), !paged);
        let mut expected = if paged { 0 } else { len };
        for pass in 0..2 {
            for at in [0, 8, len - 1032] {
                table.inspect(at, |header: &[u8; 1032]| {
                    assert_eq!(header, &raw[at..at + 1032]);
                    if let Some(image) = table.image() {
                        assert_eq!(header.as_ptr(), image[at..].as_ptr());
                    } else {
                        expected += header.len();
                    }
                    Ok(())
                })?;
            }
            for at in [len - 1031, len, usize::MAX] {
                assert!(table.inspect(at, |_: &[u8; 1032]| -> Result<()> { panic!("short header") }).is_err());
            }
            assert_eq!(table.bytes_read(), expected);
            if pass == 0 && paged {
                let cache = table.backing()?.cache.lock().map_err(|_| bad())?;
                assert_eq!((cache.misses, cache.bytes), (0, 0));
                drop(cache);
                expected += len;
            }
            assert_eq!(table.all()?, &raw[..len]);
            assert_eq!(table.bytes_read(), expected);
            assert!(table.resident());
        }
    }
    Ok(())
}

#[test]
fn pinned_headers_and_pages_survive_replacement_during_promotion() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let replacement = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let raw = vec![0x37; SMALL + 1];
    std::fs::write(file.path(), &raw)?;
    std::fs::write(replacement.path(), vec![0x58; SMALL])?;
    let table = Table::open(file.path())?.ok_or("missing index")?;
    table.with(0..1024, |bytes| {
        assert_eq!(bytes, &raw[..1024]);
        Ok(())
    })?;
    std::fs::rename(replacement.path(), file.path())?;
    let reopened = Table::open(file.path());
    // Return the replacement to its own cleanup guard before assertions.
    std::fs::rename(file.path(), replacement.path())?;
    let fresh = reopened?.ok_or("missing new index")?;
    assert_eq!(table.read::<8>(1024)?, [0x37; 8]);
    assert!(fresh.resident());
    assert_eq!(fresh.read::<8>(1024)?, [0x58; 8]);
    std::thread::scope(|scope| -> Test {
        let other = scope.spawn(|| table.all());
        let image = table.all()?;
        assert_eq!(image, raw);
        assert_eq!(other.join().expect("promotion thread")?.as_ptr(), image.as_ptr());
        Ok(())
    })?;
    assert_eq!(table.bytes_read(), 1032 + raw.len());
    assert_eq!(table.read::<8>(SMALL - 7)?, [0x37; 8]);
    assert!(fresh.read::<8>(SMALL - 7).is_err());
    Ok(())
}

#[test]
fn failed_batch_read_preserves_the_previous_lookup_budget() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let bytes = vec![0x43; SMALL + 1];
    std::fs::write(file.path(), &bytes)?;
    let table = Table::open(file.path())?.ok_or("missing index")?;
    let mut words = Vec::new();
    for end in 1..=256u32 {
        words.extend_from_slice(&end.to_be_bytes());
    }
    let fan = Fanout::parse(&table, 0, &words)?;
    table.with(1024..1044, |page| {
        assert_eq!(page, &[0x43; 20]);
        Ok(())
    })?;
    let before = table.bytes_read();
    // The optional bulk read is short. Retain the original page, but never
    // install the partial image or let it satisfy an uncached lookup.
    std::fs::write(file.path(), &bytes[..2048])?;
    assert!(fan.prepare(&table, (0..96).map(Some)).is_err());
    assert!(!table.resident());
    table.with(1024..1044, |page| {
        assert_eq!(page, &[0x43; 20]);
        Ok(())
    })?;
    assert_eq!(table.bytes_read(), before);
    {
        let cache = table.backing()?.cache.lock().map_err(|_| bad())?;
        assert_eq!((cache.misses, cache.pages.len(), cache.bytes), (1, 1, 20));
    }
    assert!(table.with(4096..4116, |_| Ok(())).is_err());
    std::fs::write(file.path(), &bytes)?;
    assert_eq!(fan.prepare(&table, (0..96).map(Some))?, Some(bytes.len()));
    assert_eq!(table.all()?, bytes);
    let cache = table.backing()?.cache.lock().map_err(|_| bad())?;
    assert_eq!((cache.misses, cache.pages.len(), cache.bytes), (0, 0, 0));
    Ok(())
}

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
    let full = table.backing()?.full.get().ok_or("not promoted")?;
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
    let cache = table.backing()?.cache.lock().map_err(|_| bad())?;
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
    let backing = table.backing()?;
    let mut recycled = 0;
    for n in 0..PROMOTE {
        let range = n * PAGE..(n + 1) * PAGE;
        let oldest = {
            let cache = backing.cache.lock().map_err(|_| bad())?;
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
        let cache = backing.cache.lock().map_err(|_| bad())?;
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
    assert!(backing.cache.lock().map_err(|_| bad())?.pages.is_empty());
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
    let backing = table.backing()?;
    assert_eq!(backing.cache.lock().map_err(|_| bad())?.bytes, 31 * 16);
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
    assert_eq!(backing.cache.lock().map_err(|_| bad())?.bytes, 31 * 16);
    bytes[512..528].fill(0x64);
    std::fs::write(file.path(), &bytes)?;
    assert_eq!(get(512)?, [0x64; 16]);
    assert_eq!(backing.cache.lock().map_err(|_| bad())?.bytes, 32 * 16);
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
    let mut limits = Box::new([1u32.to_be_bytes(); 256]);
    limits[128..].fill(u32::try_from(names.len() + 1).map_err(|_| bad())?.to_be_bytes());
    let fan = Fanout::Saved(limits);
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
fn fanout_keeps_the_inspected_words_when_promotion_races_parsing() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let at = 117;
    let mut raw = vec![0; SMALL + 1];
    let original: Vec<_> = (1..=256u32).flat_map(u32::to_be_bytes).collect();
    raw[at..at + 1024].copy_from_slice(&original);
    std::fs::write(file.path(), &raw)?;
    let table = Table::open(file.path())?.ok_or("missing table")?;
    let saved = table.inspect(at, |header: &[u8; 1024]| {
        assert!(!table.resident());
        assert_eq!(table.bytes_read(), 1024);
        // A different reader promotes after pread but before the fanout is saved.
        raw[at..at + 1024].fill(0);
        std::fs::write(file.path(), &raw).map_err(|e| Error::io("write", file.path(), e))?;
        assert_eq!(table.all()?, raw);
        Fanout::parse(&table, at, header)
    })?;
    assert_eq!(saved.owned_bytes(), 1024);
    assert_eq!(saved.count(&table)?, 256);
    let current = table.inspect(at, |header: &[u8; 1024]| Fanout::parse(&table, at, header))?;
    assert_eq!(current.owned_bytes(), 0);
    assert_eq!(current.count(&table)?, 0);
    for byte in 0..=255u8 {
        let start = usize::from(byte);
        assert_eq!(Fanout::bounds(saved.words(&table)?, byte), (start, start + 1));
        assert_eq!(Fanout::bounds(current.words(&table)?, byte), (0, 0));
    }
    assert_eq!(table.bytes_read(), 1024 + raw.len());
    Ok(())
}

#[test]
fn resident_and_saved_fanouts_reject_every_decreasing_boundary() -> Result<()> {
    let mut raw: Vec<_> = (1..=256u32).flat_map(|n| (n << 23).to_be_bytes()).collect();
    for i in 1..256 {
        let mut damaged = raw.clone();
        damaged[i * 4..i * 4 + 4].fill(0);
        let table = Table::memory(damaged.clone());
        assert!(Fanout::parse(&table, 0, &damaged).is_err());
        assert!(Fanout::parse(&table, 0, table.all()?).is_err());
    }
    raw[1020..].fill(255);
    let table = Table::memory(raw.clone());
    let resident = Fanout::parse(&table, 0, table.all()?)?;
    let saved = Fanout::parse(&table, 0, &raw)?;
    assert_eq!((resident.owned_bytes(), saved.owned_bytes()), (0, 1024));
    assert_eq!(resident.count(&table)?, u32::MAX as usize);
    assert!(resident.buckets(&table)?.eq(saved.buckets(&table)?));
    // An offset alone cannot make a truncated or descending range usable.
    assert!(resident.count(&Table::memory(vec![0; 1023])).is_err());
    raw[4..8].fill(0);
    assert!(resident.search(&Table::memory(raw), &[1; 20], 0, 20).is_err());
    Ok(())
}

#[test]
fn fanout_keeps_unsigned_counts_until_checked_offset_arithmetic() -> Result<()> {
    let mut raw = 0x7fff_ffffu32.to_be_bytes().repeat(128);
    raw.extend_from_slice(&0x8000_0000u32.to_be_bytes());
    raw.extend_from_slice(&u32::MAX.to_be_bytes().repeat(127));
    let table = Table::memory(Vec::new());
    let fan = Fanout::parse(&table, 0, &raw)?;
    assert_eq!(fan.owned_bytes(), 256 * 4);
    assert_eq!(fan.count(&table)?, u32::MAX as usize);
    assert_eq!(fan.buckets(&table)?.nth(128), Some((128, 0x8000_0000)));
    assert_eq!(fan.search(&table, &[255; 20], 0, 20)?, (u32::MAX as usize, false));
    assert!(fan.search(&table, &[128; 20], 0, 20).is_err());
    assert!(fan.search(&table, &[129; 32], 1, usize::MAX).is_err());
    raw[128 * 4] = 0;
    assert!(Fanout::parse(&table, 0, &raw).is_err());
    assert!(Fanout::parse(&table, 0, &raw[..1023]).is_err());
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
    let mut limits = Box::new([[0; 4]; 256]);
    limits[128..].fill(2u32.to_be_bytes());
    let fan = Fanout::Saved(limits);
    let mut raw = vec![0; 40];
    *raw.first_mut().ok_or_else(bad)? = 127;
    *raw.get_mut(20).ok_or_else(bad)? = 129;
    let mut key = [0; 20];
    key[0] = 128;
    assert_eq!(fan.search(&Table::memory(raw), &key, 0, 20)?, (1, false));
    Ok(())
}
