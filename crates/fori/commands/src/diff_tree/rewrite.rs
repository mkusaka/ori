//! Break scoring uses the original blob spans. For a retained rewrite the
//! display instead replaces the entire (possibly text-converted) contents.
use crate::output_error;
use fori_core::Result;
use fori_diff::text::{Stat, is_binary, rename::Signature};
use std::io::Write;

pub(super) fn score(old: &[u8], new: &[u8]) -> u16 {
    if old.is_empty() || old.len().max(new.len()) < 400 {
        return 0;
    }
    let a = Signature::new(old, is_binary(old));
    let b = Signature::new(new, is_binary(new));
    let (common, _) = a.copied_and_added(&b);
    let damage = (old.len().saturating_sub(common) as u128 * 100 / old.len() as u128) as u16;
    if damage >= 60 { damage } else { 0 }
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
pub(super) fn render(old: &[u8], new: &[u8], out: Option<&mut Vec<u8>>) -> Result<Stat> {
    let (added, deleted) = (count(new), count(old));
    if let Some(out) = out {
        out.extend_from_slice(b"@@ ");
        range(out, b'-', deleted)?;
        out.push(b' ');
        range(out, b'+', added)?;
        out.extend_from_slice(b" @@\n");
        for (sign, data) in [(b'-', old), (b'+', new)] {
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
