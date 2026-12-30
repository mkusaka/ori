use super::*;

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
    limits.get_mut(129..).ok_or_else(bad)?.fill(names.len() + 1);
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
