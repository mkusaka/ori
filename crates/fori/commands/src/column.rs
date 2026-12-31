use crate::{Context, ExitStatus, Standalone, output_error};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Read, Write},
    os::unix::ffi::OsStrExt,
};

#[derive(Default, Clone, Copy, PartialEq)]
enum Layout {
    #[default]
    Columns,
    Rows,
    Plain,
}
#[derive(Default, Clone, Copy)]
pub(crate) struct Mode {
    enabled: bool,
    dense: bool,
    layout: Layout,
}
impl Mode {
    fn configured(config: &Config, command: Option<&[u8]>) -> Result<Self> {
        let mut mode = Self::default();
        for (_, key, value) in config.entries() {
            if key == b"column.ui" || command.is_some_and(|cmd| key.strip_prefix(b"column.") == Some(cmd)) {
                mode.set(value.ok_or_else(|| Error::invalid("missing column mode"))?)?;
            }
        }
        Ok(mode)
    }
    pub(crate) fn listing(config: &Config, command: &[u8], option: Option<&[u8]>) -> Result<Option<Self>> {
        let mut mode = Self::configured(config, Some(command))?;
        if let Some(value) = option {
            mode.enabled = true;
            mode.set(value)?;
        }
        Ok(mode.enabled.then_some(mode))
    }
    pub(crate) fn print(self, lines: &[Vec<u8>], out: &mut dyn Write, padding: usize) -> Result<()> {
        let lines: Vec<_> = lines.iter().map(|line| (line.as_slice(), visible(line))).collect();
        Table { lines: &lines, mode: self, indent: b"", nl: b"\n", padding, width: terminal_width() }
            .write(out)
            .map_err(output_error)
    }
    pub(crate) fn print_help(self, names: &std::collections::BTreeSet<Vec<u8>>, out: &mut dyn Write) -> Result<()> {
        // Help always uses columns; column.* only chooses their layout.
        let lines: Vec<_> =
            names.iter().map(|name| (name.as_slice(), crate::shortlog::wrap::columns(name, true))).collect();
        let width = terminal_width().saturating_sub(2);
        // Dense layout can try one grid per row for very wide terminals.
        if self.dense && self.layout != Layout::Plain && lines.len() > 8192 {
            return Err(Error::unsupported("oversized dense help listing"));
        }
        Table { lines: &lines, mode: self, indent: b"  ", nl: b"\n", padding: 2, width }
            .write(out)
            .map_err(output_error)
    }
    pub(crate) fn enabled(self) -> bool {
        self.enabled
    }
    pub(crate) fn print_status(
        self,
        lines: &[(&[u8], usize)],
        out: &mut dyn Write,
        colour: &[u8],
        reset: &[u8],
    ) -> Result<()> {
        let width = terminal_width().saturating_sub(7);
        Table { lines, mode: self, indent: b"\t", nl: b"\n", padding: 1, width }
            .render(out, Some((colour, reset)))
            .map_err(output_error)
    }
    fn set(&mut self, input: &[u8]) -> Result<()> {
        self.parse_mode(input, false).map_err(|_| Error::invalid("invalid column mode"))
    }
    pub(crate) fn reference<'a>(&mut self, input: &'a [u8], explicit: bool) -> std::result::Result<(), &'a [u8]> {
        self.enabled |= explicit;
        self.parse_mode(input, false)
    }
    pub(crate) fn status(&mut self, input: &[u8], explicit: bool) -> Result<()> {
        self.enabled |= explicit;
        self.parse_mode(input, true).map_err(|_| Error::invalid("invalid column mode"))
    }
    fn parse_mode<'a>(&mut self, mut input: &'a [u8], status: bool) -> std::result::Result<(), &'a [u8]> {
        let mut active = None;
        let mut layout = None;
        let separator = |b: &u8| matches!(b, b' ' | b',') || status && b.is_ascii_whitespace();
        while !input.is_empty() {
            let mut parts = input.splitn(2, separator);
            match parts.next().unwrap_or_default() {
                b"" => (),
                b"always" => active = Some(true),
                b"never" => active = Some(false),
                b"auto" => active = Some(io::stdout().is_terminal()),
                b"column" => layout = Some(Layout::Columns),
                b"row" => layout = Some(Layout::Rows),
                b"plain" if status => active = Some(false),
                b"plain" => layout = Some(Layout::Plain),
                b"dense" => self.dense = true,
                b"nodense" => self.dense = false,
                _ => return Err(input),
            }
            input = parts.next().unwrap_or_default();
        }
        if let Some(layout) = layout {
            self.layout = layout;
            self.enabled |= !status;
        }
        if let Some(enabled) = active {
            self.enabled = enabled;
        }
        Ok(())
    }
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    display(&ctx.repo.config, ctx.out, args)
}
pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    display(&ctx.config, ctx.out, args)
}
fn number(s: &[u8]) -> Result<usize> {
    std::str::from_utf8(s)
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .map(|n| n as usize)
        .ok_or_else(|| Error::invalid("invalid column size"))
}
fn display(config: &Config, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    let command = args.first().and_then(|s| s.as_bytes().strip_prefix(b"--command="));
    let mut mode = Mode::configured(config, command)?;
    let mut width = 0;
    let mut padding = 1;
    let mut indent = b"".as_slice();
    let mut nl = b"\n".as_slice();
    let mut args = args.iter().skip(usize::from(command.is_some())).map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        let mut fields = arg.splitn(2, |&b| b == b'=');
        let key = fields.next().unwrap_or_default();
        let mut value =
            || fields.next().or_else(|| args.next()).ok_or_else(|| Error::invalid("missing column argument"));
        match key {
            b"--command" => return Err(Error::invalid("--command must be the first argument")),
            b"--mode" => {
                mode.enabled = true;
                if let Some(s) = fields.next() {
                    mode.set(s)?;
                }
            }
            b"--no-mode" => mode.enabled = false,
            b"--raw-mode" => {
                let n = number(value()?)?;
                mode.enabled = match n & 48 {
                    16 => true,
                    32 => io::stdout().is_terminal(),
                    _ => false,
                };
                mode.dense = n & 128 != 0;
                mode.layout = match n & 15 {
                    0 => Layout::Columns,
                    1 => Layout::Rows,
                    15 => Layout::Plain,
                    _ => return Err(Error::invalid("invalid raw layout")),
                };
            }
            b"--width" => width = number(value()?)?,
            b"--padding" => {
                let s = value()?;
                if s.starts_with(b"-") {
                    return Err(Error::invalid("--padding must be non-negative"));
                }
                padding = number(s)?;
            }
            b"--indent" => indent = value()?,
            b"--nl" => nl = value()?,
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if width == 0 {
        width = terminal_width();
    }
    if !mode.enabled {
        mode.layout = Layout::Plain;
        indent = b"";
        nl = b"\n";
    }
    let mut buf = Vec::new();
    io::stdin().lock().read_to_end(&mut buf).map_err(|e| Error::io("read column input", "stdin", e))?;
    let lines: Vec<_> = buf
        .split_inclusive(|&b| b == b'\n')
        .map(|s| {
            let s = s.strip_suffix(b"\n").unwrap_or(s);
            let s = s.strip_suffix(b"\r").unwrap_or(s);
            let text = s.split(|&b| b == 0).next().unwrap_or_default();
            (text, visible(text))
        })
        .collect();
    let table = Table { lines: &lines, mode, indent, nl, padding, width: width.saturating_sub(indent.len()) };
    table.write(out).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
fn terminal_width() -> usize {
    std::env::var("COLUMNS").ok().and_then(|s| s.parse::<usize>().ok()).filter(|&n| n != 0).unwrap_or(80) - 1
}
// SGR sequences take no terminal cells. Invalid UTF-8 is measured in bytes.
fn visible(mut input: &[u8]) -> usize {
    let mut n = 0;
    while !input.is_empty() {
        if let Some(rest) = input.strip_prefix(b"\x1b[") {
            let digits = rest.iter().take_while(|b| b.is_ascii_digit() || **b == b';').count();
            if let Some(s) = rest.get(digits..).and_then(|s| s.strip_prefix(b"m")) {
                input = s;
                continue;
            }
        }
        let len = input.iter().skip(1).position(|&b| b == 27).map_or(input.len(), |p| p + 1);
        let (s, rest) = input.split_at(len);
        n += std::str::from_utf8(s).map_or(len, |s| s.chars().count());
        input = rest;
    }
    n
}
struct Table<'a> {
    lines: &'a [(&'a [u8], usize)],
    mode: Mode,
    indent: &'a [u8],
    nl: &'a [u8],
    padding: usize,
    width: usize,
}
impl Table<'_> {
    fn widths(&self, rows: usize, cols: usize) -> Vec<usize> {
        let mut widths = vec![0; cols];
        for (i, (_, size)) in self.lines.iter().enumerate() {
            let x = if self.mode.layout == Layout::Rows { i % cols } else { i / rows };
            if let Some(w) = widths.get_mut(x) {
                *w = (*w).max(*size);
            }
        }
        widths
    }
    fn write(&self, out: &mut dyn Write) -> io::Result<()> {
        self.render(out, None)
    }
    fn render(&self, out: &mut dyn Write, status: Option<(&[u8], &[u8])>) -> io::Result<()> {
        let count = self.lines.len();
        if count == 0 {
            return Ok(());
        }
        let widest = self.lines.iter().map(|(_, n)| *n).max().unwrap_or_default();
        let stride = widest.saturating_add(self.padding).max(1);
        let mut cols = if self.mode.layout == Layout::Plain { 1 } else { (self.width / stride).clamp(1, count) };
        let mut rows = count.div_ceil(cols);
        let mut widths = vec![widest; cols];
        if self.mode.dense && self.mode.layout != Layout::Plain {
            // Status tries one more column; column tries one fewer row.
            // These differ for partially filled grids, especially in row order.
            let mut next = Some((rows, cols));
            while let Some((r, c)) = next {
                let candidate = self.widths(r, c);
                let total = candidate.iter().fold(0usize, |sum, n| sum.saturating_add(*n).saturating_add(self.padding));
                if total > self.width && (status.is_some() || r != rows) {
                    break;
                }
                rows = r;
                cols = c;
                widths = candidate;
                next = if status.is_some() {
                    (cols < count.min(self.width.div_ceil(2))).then(|| (count.div_ceil(cols + 1), cols + 1))
                } else {
                    (rows > 1).then(|| (rows - 1, count.div_ceil(rows - 1)))
                };
            }
        }
        for y in 0..rows {
            out.write_all(self.indent)?;
            let mut gap = 0usize;
            for (x, &w) in widths.iter().enumerate() {
                let idx = if self.mode.layout == Layout::Rows {
                    y.saturating_mul(cols).saturating_add(x)
                } else {
                    x.saturating_mul(rows).saturating_add(y)
                };
                let Some(&(text, n)) = self.lines.get(idx) else { break };
                while gap > 0 {
                    let part = gap.min(256);
                    out.write_all(&[b' '; 256][..part])?;
                    gap -= part;
                }
                if let Some((colour, reset)) = status.filter(|(colour, _)| !colour.is_empty()) {
                    out.write_all(colour)?;
                    out.write_all(text)?;
                    out.write_all(reset)?;
                } else {
                    out.write_all(text)?;
                }
                gap = w.saturating_sub(n).saturating_add(self.padding);
            }
            out.write_all(self.nl)?;
        }
        Ok(())
    }
}
