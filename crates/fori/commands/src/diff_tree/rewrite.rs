//! Break scoring uses the original blob spans. For a retained rewrite the
//! display instead replaces the entire (possibly text-converted) contents.
use crate::output_error;
use fori_core::Result;
use fori_diff::text::{Stat, is_binary, rename::Signature};
use std::io::Write;

// Git diffcore-break uses separate thresholds for rename candidates and
// displaying a surviving pair as a complete rewrite.
pub(super) fn score(old: &[u8], new: &[u8], (split, merge): (u16, u16)) -> Option<u16> {
    if old.is_empty() || old.len().max(new.len()) < 400 {
        return None;
    }
    let a = Signature::new(old, is_binary(old));
    let b = Signature::new(new, is_binary(new));
    let (common, added) = a.copied_and_added(&b);
    let removed = old.len().saturating_sub(common) as u128;
    let scale = u128::from(fori_diff::text::rename::MAX_SCORE);
    let damage = removed * scale / old.len() as u128;
    if damage <= u128::from(split)
        && (removed + added as u128) * scale < old.len().max(new.len()) as u128 * u128::from(split)
    {
        return None;
    }
    Some(if damage >= u128::from(merge) { (damage * 100 / scale) as u16 } else { 0 })
}

fn count(data: &[u8]) -> usize {
    data.split_inclusive(|&c| c == b'\n').count()
}
fn range(out: &mut Vec<u8>, sign: u8, n: usize) -> Result<()> {
    out.push(sign);
    match n {
        0 => out.extend_from_slice(b"0,0"),
        1 => out.push(b'1'),
        _ => write!(out, "1,{n}").map_err(output_error)?,
    }
    Ok(())
}
pub(super) fn render(old: &[u8], new: &[u8], out: Option<&mut Vec<u8>>, irreversible: bool) -> Result<Stat> {
    let (added, deleted) = (count(new), count(old));
    if let Some(out) = out {
        out.extend_from_slice(b"@@ ");
        if irreversible {
            out.extend_from_slice(b"-?,?");
        } else {
            range(out, b'-', deleted)?;
        }
        out.push(b' ');
        range(out, b'+', added)?;
        out.extend_from_slice(b" @@\n");
        for (sign, data) in [(b'-', old), (b'+', new)] {
            if irreversible && sign == b'-' {
                continue;
            }
            for line in data.split_inclusive(|&c| c == b'\n') {
                out.push(sign);
                out.extend_from_slice(line);
                if !line.ends_with(b"\n") {
                    out.extend_from_slice(b"\n\\ No newline at end of file\n");
                }
            }
        }
    }
    Ok(Stat::Text { added, deleted })
}
