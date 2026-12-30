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
    rows: Vec<(Range<usize>, Option<Stat>, usize, bool)>,
    total: ShortStat,
    longest: usize,
    largest: usize,
    binary: bool,
    pub numbers: Vec<u8>,
}

pub(crate) fn compact(out: &mut Vec<u8>, old: &[u8], new: &[u8], high: bool) {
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
    // A directory inserted between two shared components can use the
    // prefix's last slash as the first byte of the common suffix too.
    let start = left.saturating_sub(1);
    let suffix = old
        .get(start..)
        .unwrap_or_default()
        .iter()
        .rev()
        .zip(new.get(start..).unwrap_or_default().iter().rev())
        .take_while(|(x, y)| x == y)
        .enumerate()
        .filter_map(|(i, (&c, _))| (c == b'/').then_some(i.saturating_add(1)))
        .last()
        .unwrap_or_default();
    let end = old.get(old.len().saturating_sub(suffix)..).unwrap_or_default();
    let (a, _) = a.split_at(a.len().saturating_sub(suffix));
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

fn shortened(path: &[u8], mut width: usize, room: usize) -> &[u8] {
    let mut start = path.len().saturating_sub(room);
    if !path.is_ascii()
        && let Ok(text) = std::str::from_utf8(path)
    {
        for (at, c) in text.char_indices() {
            start = at + c.len_utf8();
            width = width.saturating_sub(crate::shortlog::columns(c.encode_utf8(&mut [0; 4]).as_bytes(), true));
            if width <= room {
                break;
            }
        }
    }
    let tail = path.get(start..).unwrap_or_default();
    tail.iter().position(|&c| c == b'/').and_then(|at| tail.get(at..)).unwrap_or(tail)
}

fn mode_note(old: u32, new: u32, renamed: bool) -> &'static [u8] {
    match (old, new) {
        (0, 0o120000) if !renamed => b" (new +l)",
        (0, 0o100755) if !renamed => b" (new +x)",
        (0, _) if !renamed => b" (new)",
        (_, 0) if !renamed => b" (gone)",
        _ if old == new => b"",
        (0o120000, _) => b" (mode -l)",
        (_, 0o120000) => b" (mode +l)",
        (0o100644, 0o100755) => b" (mode +x)",
        (0o100755, 0o100644) => b" (mode -x)",
        _ => b"",
    }
}

impl Stats {
    pub(super) fn record<H: fori_core::HashKind>(
        &mut self,
        opts: &Options,
        stat: Option<Stat>,
        file: &super::render::File<'_, H>,
        identical_move: bool,
    ) -> Result<()> {
        let (old, path) = if opts.filesystem && file.pair.old.mode == 0 {
            (Some(b"/dev/null".as_slice()), file.path)
        } else if opts.filesystem && file.pair.new.mode == 0 {
            (Some(file.path), b"/dev/null".as_slice())
        } else {
            (file.from, file.path)
        };
        let high = file.high;
        if let Some(stat) = stat {
            self.total.record(stat);
        }
        let offset = self.names.len();
        if let Some(from) = old {
            compact(&mut self.names, from, path, high);
        } else {
            quote_path(&mut self.names, path, high);
        }
        let note = if opts.compact_summary && stat.is_some() {
            mode_note(file.pair.old.mode, file.pair.new.mode, old.is_some())
        } else {
            b""
        };
        let display = self.names.get(offset..).unwrap_or_default();
        let width = crate::shortlog::columns(display, true).saturating_add(note.len());
        // Hidden rows contribute to totals and --numstat, not histogram widths.
        let visible = opts.stat_count.is_none_or(|limit| self.rows.len() < limit);
        if visible {
            self.longest = self.longest.max(width);
        }
        if opts.record_prefix && opts.z && opts.numstat {
            self.numbers.extend_from_slice(&opts.line_prefix);
        }
        match stat.unwrap_or(Stat::Text { added: 0, deleted: 0 }) {
            Stat::Text { added, deleted } => {
                if visible {
                    self.largest = self.largest.max(added.saturating_add(deleted));
                }
                if opts.numstat {
                    write!(self.numbers, "{added}\t{deleted}\t").map_err(output_error)?;
                }
            }
            Stat::Binary { .. } => {
                self.binary |= visible;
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
        // Compact comments belong to the histogram, never to --numstat.
        self.names.extend_from_slice(note);
        self.rows.push((offset..self.names.len(), stat, width, identical_move));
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
            // Reserve the separators and the right margin. Long paths can use
            // five eighths of the line before the histogram has to shrink.
            let width = if opts.stat_width == 0 { 80 } else { opts.stat_width };
            let prefix = if opts.explicit_width { 0 } else { opts.stat_indent.saturating_add(opts.line_prefix.len()) };
            let width = width.saturating_sub(prefix).max(22usize.saturating_add(digits));
            let available = width.saturating_sub(6).saturating_sub(digits);
            let max_graph = if opts.stat_graph == 0 { self.largest } else { self.largest.min(opts.stat_graph) };
            let max_name = if opts.stat_name == 0 { self.longest } else { self.longest.min(opts.stat_name) };
            // Round down the graph's share, not the name's complementary share.
            let graph = (width.saturating_mul(3) / 8).saturating_sub(digits).saturating_sub(6);
            let reserved = max_graph.min(graph.max(6));
            let longest = max_name.min(available.saturating_sub(reserved));
            let bars = max_graph.min(available.saturating_sub(longest));
            let red = opts.colour.slot("old", b"\x1b[31m");
            let green = opts.colour.slot("new", b"\x1b[32m");
            let reset = opts.colour.reset();
            for (i, (range, stat, width, identical_move)) in self.rows.iter().enumerate() {
                if opts.stat_count == Some(i) {
                    out.extend_from_slice(b" ...\n");
                    break;
                }
                let path = self.names.get(range.clone()).unwrap_or_default();
                out.push(b' ');
                let (name, padding) = if *width > longest {
                    out.extend_from_slice(b"...");
                    let room = longest.saturating_sub(3);
                    let tail = shortened(path, *width, room);
                    (tail, room.saturating_sub(crate::shortlog::columns(tail, true)))
                } else {
                    (path, longest - *width)
                };
                out.extend_from_slice(name);
                out.extend(std::iter::repeat_n(b' ', padding));
                out.extend_from_slice(b" | ");
                let Some(stat) = *stat else {
                    out.extend_from_slice(b"Unmerged\n");
                    continue;
                };
                match stat {
                    Stat::Binary { old, new } => {
                        write!(out, "{:>digits$}", "Bin").map_err(output_error)?;
                        if *identical_move {
                            out.push(b'\n');
                            continue;
                        }
                        out.push(b' ');
                        out.extend_from_slice(red);
                        write!(out, "{old}").map_err(output_error)?;
                        out.extend_from_slice(reset);
                        out.extend_from_slice(b" -> ");
                        out.extend_from_slice(green);
                        write!(out, "{new}").map_err(output_error)?;
                        out.extend_from_slice(reset);
                        out.extend_from_slice(b" bytes\n");
                    }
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
                                plus = length.saturating_sub(minus);
                            } else {
                                minus = length.saturating_sub(plus);
                            }
                        }
                        for (count, sign, paint) in [(plus, b'+', green), (minus, b'-', red)] {
                            if count != 0 {
                                out.extend_from_slice(paint);
                                out.extend(std::iter::repeat_n(sign, count));
                                out.extend_from_slice(reset);
                            }
                        }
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
        if files != 0 && (added != 0 || deleted == 0) {
            write!(out, ", {added} insertion{}(+)", plural(added)).map_err(output_error)?;
        }
        if files != 0 && (deleted != 0 || added == 0) {
            write!(out, ", {deleted} deletion{}(-)", plural(deleted)).map_err(output_error)?;
        }
        out.push(b'\n');
        Ok(())
    }
}
