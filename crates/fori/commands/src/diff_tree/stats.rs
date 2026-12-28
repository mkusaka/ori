use super::options::Options;
use crate::output_error;
use fori_core::Result;
use fori_diff::{
    quote_path,
    text::{ShortStat, Stat},
};
use std::{io::Write, ops::Range};

#[derive(Default)]
pub(super) struct Stats {
    names: Vec<u8>,
    rows: Vec<(Range<usize>, Stat, usize)>,
    total: ShortStat,
    longest: usize,
    largest: usize,
    binary: bool,
    pub numbers: Vec<u8>,
}

fn compact(out: &mut Vec<u8>, old: &[u8], new: &[u8], high: bool) {
    let quote = |p: &[u8]| p.iter().any(|&c| c < 32 || matches!(c, b'"' | b'\\' | 127) || high && c >= 128);
    if quote(old) || quote(new) {
        quote_path(out, old, high);
        out.extend_from_slice(b" => ");
        quote_path(out, new, high);
        return;
    }
    let common = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let left = old.get(..common).and_then(|p| p.iter().rposition(|&c| c == b'/')).map_or(0, |n| n.saturating_add(1));
    let (prefix, a) = old.split_at(left);
    let (_, b) = new.split_at(left);
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .enumerate()
        .filter_map(|(i, (&c, _))| (c == b'/').then_some(i.saturating_add(1)))
        .last()
        .unwrap_or_default();
    let (a, end) = a.split_at(a.len().saturating_sub(suffix));
    let (b, _) = b.split_at(b.len().saturating_sub(suffix));
    let braces = left != 0 || suffix != 0;
    out.extend_from_slice(prefix);
    if braces {
        out.push(b'{');
    }
    out.extend_from_slice(a);
    out.extend_from_slice(b" => ");
    out.extend_from_slice(b);
    if braces {
        out.push(b'}');
    }
    out.extend_from_slice(end);
}

impl Stats {
    pub(super) fn record(
        &mut self,
        opts: &Options,
        stat: Stat,
        old: Option<&[u8]>,
        path: &[u8],
        high: bool,
    ) -> Result<()> {
        self.total.record(stat);
        let offset = self.names.len();
        if let Some(from) = old {
            compact(&mut self.names, from, path, high);
        } else {
            quote_path(&mut self.names, path, high);
        }
        let display = self.names.get(offset..).unwrap_or_default();
        let width = std::str::from_utf8(display).map_or(display.len(), |s| s.chars().count());
        self.longest = self.longest.max(width);
        match stat {
            Stat::Text { added, deleted } => {
                self.largest = self.largest.max(added.saturating_add(deleted));
                if opts.numstat {
                    write!(self.numbers, "{added}\t{deleted}\t").map_err(output_error)?;
                }
            }
            Stat::Binary { .. } => {
                self.binary = true;
                if opts.numstat {
                    self.numbers.extend_from_slice(b"-\t-\t");
                }
            }
        }
        if opts.numstat {
            if opts.z {
                if let Some(from) = old {
                    self.numbers.push(0);
                    self.numbers.extend_from_slice(from);
                    self.numbers.push(0);
                }
                self.numbers.extend_from_slice(path);
            } else {
                self.numbers.extend_from_slice(display);
            }
            self.numbers.push(opts.term());
        }
        self.rows.push((offset..self.names.len(), stat, width));
        Ok(())
    }

    pub(super) fn render(&self, opts: &Options, out: &mut Vec<u8>) -> Result<()> {
        if self.rows.is_empty() {
            return Ok(());
        }
        out.extend_from_slice(&self.numbers);
        if opts.stat {
            let digits = self.largest.checked_ilog10().unwrap_or_default() as usize + 1;
            let digits = digits.max(if self.binary { 3 } else { 1 });
            let available = 80usize.saturating_sub(digits.saturating_add(5));
            let longest = self.longest.min(available.saturating_sub(self.largest.min(40)));
            let bars = available.saturating_sub(longest);
            for (range, stat, width) in &self.rows {
                let path = self.names.get(range.clone()).unwrap_or_default();
                out.push(b' ');
                if *width > longest {
                    out.extend_from_slice(b"...");
                    let tail = path.get(path.len().saturating_sub(longest.saturating_sub(3))..).unwrap_or_default();
                    let start = tail.iter().position(|&c| c == b'/').unwrap_or_default();
                    out.extend_from_slice(tail.get(start..).unwrap_or_default());
                } else {
                    out.extend_from_slice(path);
                    out.extend(std::iter::repeat_n(b' ', longest.saturating_sub(*width)));
                }
                out.extend_from_slice(b" | ");
                match *stat {
                    Stat::Binary { old, new } => writeln!(out, "Bin {old} -> {new} bytes").map_err(output_error)?,
                    Stat::Text { added, deleted } => {
                        let total = added.saturating_add(deleted);
                        write!(out, "{total:digits$}").map_err(output_error)?;
                        if total != 0 {
                            out.push(b' ');
                        }
                        let scale = |n: usize| {
                            if self.largest <= bars || n == 0 {
                                n
                            } else {
                                1usize.saturating_add(
                                    ((n as u128 * bars.saturating_sub(1) as u128) / self.largest as u128) as usize,
                                )
                            }
                        };
                        let mut plus = scale(added);
                        let mut minus = scale(deleted);
                        if added != 0 && deleted != 0 && self.largest > bars {
                            let length = scale(total).max(2);
                            if added >= deleted {
                                minus = minus.min(length / 2);
                                plus = length.saturating_sub(minus);
                            } else {
                                plus = plus.min(length / 2);
                                minus = length.saturating_sub(plus);
                            }
                        }
                        out.extend(std::iter::repeat_n(b'+', plus));
                        out.extend(std::iter::repeat_n(b'-', minus));
                        out.push(b'\n');
                    }
                }
            }
            self.short(out)?;
        }
        if opts.shortstat {
            self.short(out)?;
        }
        Ok(())
    }

    fn short(&self, out: &mut Vec<u8>) -> Result<()> {
        let ShortStat { files, added, deleted } = self.total;
        let plural = |n| if n == 1 { "" } else { "s" };
        write!(out, " {files} file{} changed", plural(files)).map_err(output_error)?;
        if added != 0 || deleted == 0 {
            write!(out, ", {added} insertion{}(+)", plural(added)).map_err(output_error)?;
        }
        if deleted != 0 || added == 0 {
            write!(out, ", {deleted} deletion{}(-)", plural(deleted)).map_err(output_error)?;
        }
        out.push(b'\n');
        Ok(())
    }
}
