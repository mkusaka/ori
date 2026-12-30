use super::{invalid, reverse_marks, visit_reverse};

#[test]
fn reverse_marks_use_one_bit_per_object() {
    let rows = 4097;
    let marks = reverse_marks(rows);
    let bytes = std::mem::size_of_val(marks.as_slice());
    eprintln!("{rows} reverse rows: {bytes} mark bytes");
    assert_eq!(bytes, rows.div_ceil(64) * 8);
}

fn check(rows: &[u32], base: usize) {
    let mut expected = Vec::new();
    let mut seen = vec![false; rows.len()];
    for &row in rows {
        let Some(local) = (row as usize).checked_sub(base) else { break };
        let Some(mark) = seen.get_mut(local) else { break };
        if std::mem::replace(mark, true) {
            break;
        }
        expected.push(local);
    }
    let bytes: Vec<_> = rows.iter().flat_map(|row| row.to_be_bytes()).collect();
    let mut actual = Vec::new();
    let result = visit_reverse(&bytes, base, |row| {
        actual.push(row);
        Ok(())
    });
    assert_eq!(result.is_ok(), expected.len() == rows.len());
    assert_eq!(actual, expected);
}

#[test]
fn reverse_permutations_check_global_bounds_duplicates_and_padding_before_visiting() {
    for count in [0u32, 1, 2, 63, 64, 65, 127, 128, 129] {
        for base in [0, 17, u32::MAX - count] {
            let rows: Vec<_> = (base..base + count).rev().collect();
            check(&rows, base as usize);
            let mut changed = rows.clone();
            for (pos, &old) in rows.iter().enumerate() {
                for bad in [base.wrapping_sub(1), base + count, u32::MAX, base, base + count - 1] {
                    *changed.get_mut(pos).expect("same length") = bad;
                    check(&changed, base as usize);
                }
                *changed.get_mut(pos).expect("same length") = old;
            }
        }
    }
    check(&[u32::MAX], u32::MAX as usize);
    check(&[0], usize::MAX);
}

#[test]
fn reverse_visits_stop_on_the_first_callback_error() {
    let bytes = [2u32, 0, 1].map(u32::to_be_bytes);
    for fail in 0..3 {
        let mut calls = 0;
        let result = visit_reverse(bytes.as_flattened(), 0, |_| {
            calls += 1;
            if calls == fail + 1 { Err(invalid()) } else { Ok(()) }
        });
        assert!(result.is_err());
        assert_eq!(calls, fail + 1);
    }
    for tail in 1..4 {
        let mut data = bytes.as_flattened().to_vec();
        data.truncate(data.len() - tail);
        assert!(visit_reverse(&data, 0, |_| unreachable!()).is_err());
    }
}
