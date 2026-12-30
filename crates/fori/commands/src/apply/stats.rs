use super::parse::Patch;
use crate::output_error;
use fori_core::Result;
use fori_diff::quote_path;
use std::io::{self, Write};

#[derive(Default)]
pub(super) struct Output {
    pub stat: bool,
    pub numstat: bool,
    pub summary: bool,
    pub zero: bool,
}
fn counts(p: &Patch<'_>) -> (usize, usize) {
    p.hunks.iter().fold((0, 0), |(a, d), h| (a + h.added, d + h.removed))
}
impl Output {
    pub(super) fn enabled(&self) -> bool {
        self.stat || self.numstat || self.summary
    }
    pub(super) fn render(&self, patches: &[Patch<'_>], high: bool) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if self.stat {
            stat(&mut out, patches, high)?;
        }
        if self.numstat {
            for p in patches {
                let (a, d) = counts(p);
                if p.binary.is_some() {
                    out.extend_from_slice(b"-\t-\t");
                } else {
                    write!(out, "{a}\t{d}\t").map_err(output_error)?;
                }
                if self.zero {
                    out.extend_from_slice(p.name()?);
                    out.push(0);
                } else {
                    quote_path(&mut out, p.name()?, high);
                    out.push(b'\n');
                }
            }
        }
        if self.summary {
            for p in patches {
                summary(&mut out, p, p.name()?).map_err(output_error)?;
            }
        }
        Ok(out)
    }
}
fn stat(out: &mut Vec<u8>, patches: &[Patch<'_>], high: bool) -> Result<()> {
    if patches.is_empty() {
        out.extend_from_slice(b" 0 files changed\n");
        return Ok(());
    }
    let mut quoted = Vec::new();
    let (mut width, mut max, mut added, mut deleted) = (0, 0, 0, 0);
    for p in patches {
        for name in p.old.iter().chain(p.new.iter()) {
            quoted.clear();
            quote_path(&mut quoted, name, high);
            width = width.max(quoted.len().min(50));
        }
        let (a, d) = counts(p);
        max = max.max(a + d);
        added += a;
        deleted += d;
    }
    let scale = |n: usize| n.saturating_mul(max.min(70 - width)).saturating_add(max / 2).checked_div(max).unwrap_or(0);
    for p in patches {
        quoted.clear();
        quote_path(&mut quoted, p.name()?, high);
        out.push(b' ');
        if quoted.len() > width {
            let end = quoted.get(quoted.len().saturating_sub(width.saturating_sub(3))..).unwrap_or_default();
            let suffix = end.iter().position(|&b| b == b'/').and_then(|n| end.get(n..)).unwrap_or(end);
            out.extend_from_slice(b"...");
            out.extend_from_slice(suffix);
            out.extend(std::iter::repeat_n(b' ', width.saturating_sub(suffix.len() + 3)));
        } else {
            out.extend_from_slice(&quoted);
            out.extend(std::iter::repeat_n(b' ', width - quoted.len()));
        }
        let (a, d) = counts(p);
        if p.binary.is_some() {
            out.extend_from_slice(b" |  Bin\n");
            continue;
        }
        write!(out, " |{:5} ", a + d).map_err(output_error)?;
        out.extend(std::iter::repeat_n(b'+', scale(a)));
        out.extend(std::iter::repeat_n(b'-', scale(a + d).saturating_sub(scale(a))));
        out.push(b'\n');
    }
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    write!(out, " {} file{} changed", patches.len(), plural(patches.len())).map_err(output_error)?;
    if added != 0 || deleted == 0 {
        write!(out, ", {added} insertion{}(+)", plural(added)).map_err(output_error)?;
    }
    if deleted != 0 || added == 0 {
        write!(out, ", {deleted} deletion{}(-)", plural(deleted)).map_err(output_error)?;
    }
    out.push(b'\n');
    Ok(())
}
fn summary(out: &mut Vec<u8>, p: &Patch<'_>, name: &[u8]) -> io::Result<()> {
    if p.old.is_none() || p.new.is_none() {
        let (verb, mode) = if p.old.is_none() { ("create", p.after) } else { ("delete", p.before) };
        write!(out, " {verb}")?;
        if let Some(m) = mode {
            write!(out, " mode {m:06o}")?;
        }
        out.push(b' ');
        out.extend_from_slice(name);
        out.push(b'\n');
        return Ok(());
    }
    if p.rename || p.copy {
        let old = p.old.as_deref().unwrap_or_default();
        let n = old
            .iter()
            .zip(name)
            .take_while(|(a, b)| a == b)
            .enumerate()
            .filter(|(_, (a, _))| **a == b'/')
            .map(|(i, _)| i + 1)
            .last()
            .unwrap_or(0);
        out.extend_from_slice(if p.rename { b" rename " } else { b" copy " });
        let (prefix, tail) = old.split_at(n);
        out.extend_from_slice(prefix);
        if n != 0 {
            out.push(b'{');
        }
        out.extend_from_slice(tail);
        out.extend_from_slice(b" => ");
        out.extend_from_slice(name.get(n..).unwrap_or_default());
        if n != 0 {
            out.push(b'}');
        }
        writeln!(out, " ({}%)", p.score)?;
    } else if p.score != 0 {
        out.extend_from_slice(b" rewrite ");
        out.extend_from_slice(name);
        writeln!(out, " ({}%)", p.score)?;
    }
    if let (Some(a), Some(b)) = (p.before, p.after)
        && a != b
    {
        write!(out, " mode change {a:06o} => {b:06o}")?;
        if p.score == 0 && !p.rename && !p.copy {
            out.push(b' ');
            out.extend_from_slice(name);
        }
        out.push(b'\n');
    }
    Ok(())
}
