//! Output in columns. Ported from column.c.

use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::stdio::stdout;
use crate::usage::b;
use crate::utf8::utf8_strnwidth;
use crate::wrapper::close;
use std::cell::RefCell;

pub const COL_LAYOUT_MASK: u32 = 0x000F;
/// always, never or auto
pub const COL_ENABLE_MASK: u32 = 0x0030;
/// --column is given from cmdline
pub const COL_PARSEOPT: u32 = 0x0040;
/// Shrink columns when possible, making space for more columns
pub const COL_DENSE: u32 = 0x0080;

/// must be zero
pub const COL_DISABLED: u32 = 0x0000;
pub const COL_ENABLED: u32 = 0x0010;
pub const COL_AUTO: u32 = 0x0020;

/// Fill columns before rows
pub const COL_COLUMN: u32 = 0;
/// Fill rows before columns
pub const COL_ROW: u32 = 1;
/// one column
pub const COL_PLAIN: u32 = 15;

pub fn col_layout(colopts: u32) -> u32 {
    colopts & COL_LAYOUT_MASK
}

pub fn column_active(colopts: u32) -> bool {
    colopts & COL_ENABLE_MASK == COL_ENABLED
}

pub fn explicitly_enable_column(colopts: u32) -> bool {
    colopts & COL_PARSEOPT != 0 && column_active(colopts)
}

/// Zero or `None` select the default, except for `padding`.
#[derive(Clone, Debug, Default)]
pub struct ColumnOptions {
    pub width: i32,
    pub padding: i32,
    pub indent: Option<Vec<u8>>,
    pub nl: Option<Vec<u8>>,
}

struct ColumnData<'a, T> {
    list: &'a [T],
    colopts: u32,
    total_width: i32,
    padding: i32,
    indent: &'a [u8],
    nl: &'a [u8],

    rows: i32,
    cols: i32,
    /// cell length
    len: Vec<i32>,
    /// index to the longest row in column
    width: Vec<i32>,
}

/// `DIV_ROUND_UP`, for a positive divisor.
fn div_round_up(n: i32, d: i32) -> i32 {
    (n + d - 1) / d
}

impl<T: AsRef<[u8]>> ColumnData<'_, T> {
    fn nr(&self) -> i32 {
        self.list.len() as i32
    }

    fn xy2linear(&self, x: i32, y: i32) -> i32 {
        if col_layout(self.colopts) == COL_COLUMN { x * self.rows + y } else { y * self.cols + x }
    }

    /// Calculate cell width, rows and cols for a table of equal cells, given
    /// table width and how many spaces between cells.
    fn layout(&mut self) -> i32 {
        let width = self.len.iter().copied().max().unwrap_or(0).max(0) + self.padding;

        // C subtracts from a size_t, so an indent that is wider than the table
        // wraps around, and then truncates the quotient. A zero width only
        // happens for empty cells without padding, where C is undefined.
        let avail = (self.total_width as u64).wrapping_sub(self.indent.len() as u64);
        self.cols = avail.checked_div(width as u64).unwrap_or(0) as i32;
        if self.cols == 0 {
            self.cols = 1;
        }
        // DIV_ROUND_UP(), where the sign-extended operand may wrap, too
        let cols = self.cols as u64;
        self.rows = ((self.list.len() as u64).wrapping_add(cols).wrapping_sub(1) / cols) as i32;
        width
    }

    fn compute_column_width(&mut self) {
        self.width = (0..self.cols).map(|x| self.xy2linear(x, 0)).collect();
        for x in 0..self.cols {
            for y in 0..self.rows {
                let i = self.xy2linear(x, y);
                if i < self.nr() && self.len[self.width[x as usize] as usize] < self.len[i as usize] {
                    self.width[x as usize] = i;
                }
            }
        }
    }

    /// Shrink all columns by shortening them one row each time (and adding
    /// more columns along the way). Hopefully the longest cell will be moved
    /// to the next column, column is shrunk so we have more space for new
    /// columns. The process ends when the whole thing no longer fits in
    /// data->total_width.
    fn shrink_columns(&mut self) {
        while self.rows > 1 {
            let (rows, cols) = (self.rows, self.cols);
            self.rows -= 1;
            self.cols = div_round_up(self.nr(), self.rows);
            self.compute_column_width();

            let cells: i32 = self.width.iter().map(|&i| self.len[i as usize] + self.padding).sum();
            if self.indent.len() as i32 + cells > self.total_width {
                self.rows = rows;
                self.cols = cols;
                break;
            }
        }
        self.compute_column_width();
    }

    /// Print a cell with all necessary leading/trailing space
    fn display_cell(&self, out: &mut Vec<u8>, initial_width: i32, x: i32, y: i32) -> bool {
        let i = self.xy2linear(x, y);
        if i >= self.nr() {
            return false;
        }

        let mut len = self.len[i as usize];
        if let Some(&longest) = self.width.get(x as usize) {
            let column_width = self.len[longest as usize];
            if column_width < initial_width {
                // empty_cell has initial_width chars, if real column is
                // narrower, increase len a bit so we fill less space.
                len += initial_width - column_width;
                len -= self.padding;
            }
        }

        let newline = if col_layout(self.colopts) == COL_COLUMN {
            i + self.rows >= self.nr()
        } else {
            x == self.cols - 1 || i == self.nr() - 1
        };

        if x == 0 {
            out.extend_from_slice(self.indent);
        }
        out.extend_from_slice(self.list[i as usize].as_ref());
        if newline {
            out.extend_from_slice(self.nl);
        } else {
            out.resize(out.len() + (initial_width - len).max(0) as usize, b' ');
        }
        true
    }
}

/// Display without layout when not enabled
fn display_plain<T: AsRef<[u8]>>(out: &mut Vec<u8>, list: &[T], indent: &[u8], nl: &[u8]) {
    for item in list {
        out.extend_from_slice(indent);
        out.extend_from_slice(item.as_ref());
        out.extend_from_slice(nl);
    }
}

fn format_columns<T: AsRef<[u8]>>(
    list: &[T],
    colopts: u32,
    opts: Option<&ColumnOptions>,
    term_columns: impl FnOnce() -> i32,
) -> Vec<u8> {
    let mut out = Vec::new();
    if opts.is_some_and(|o| o.padding < 0) {
        BUG!("padding must be non-negative");
    }
    if list.is_empty() {
        return out;
    }
    assert!(colopts & COL_ENABLE_MASK != COL_AUTO);

    if !column_active(colopts) {
        display_plain(&mut out, list, b"", b"\n");
        return out;
    }
    let indent = opts.and_then(|o| o.indent.as_deref()).unwrap_or(b"");
    let nl = opts.and_then(|o| o.nl.as_deref()).unwrap_or(b"\n");
    match col_layout(colopts) {
        COL_PLAIN => display_plain(&mut out, list, indent, nl),
        COL_ROW | COL_COLUMN => {
            let mut data = ColumnData {
                list,
                colopts,
                total_width: opts.map(|o| o.width).filter(|&w| w != 0).unwrap_or_else(|| term_columns() - 1),
                padding: opts.map_or(1, |o| o.padding),
                indent,
                nl,
                rows: 0,
                cols: 0,
                // length in letters, ANSI escapes stripped
                len: list.iter().map(|s| utf8_strnwidth(s.as_ref(), true)).collect(),
                width: Vec::new(),
            };
            let initial_width = data.layout();
            if colopts & COL_DENSE != 0 {
                data.shrink_columns();
            }
            for y in 0..data.rows {
                for x in 0..data.cols {
                    if !data.display_cell(&mut out, initial_width, x, y) {
                        break;
                    }
                }
            }
        }
        layout => BUG!("invalid layout mode {}", layout),
    }
    out
}

/// Prints `list` to standard output. `term_columns` is the function of the
/// same name in pager.c, which is asked if `opts` has no width.
pub fn print_columns<T: AsRef<[u8]>>(
    list: &[T],
    colopts: u32,
    opts: Option<&ColumnOptions>,
    term_columns: impl FnOnce() -> i32,
) {
    let out = format_columns(list, colopts, opts, term_columns);
    stdout().write(&out);
}

/// Resolves `COL_AUTO`. A negative `stdout_is_tty` asks for detection;
/// `pager_in_use` is the function of the same name in pager.c.
pub fn finalize_colopts(colopts: &mut u32, stdout_is_tty: i32, pager_in_use: impl FnOnce() -> bool) {
    if *colopts & COL_ENABLE_MASK == COL_AUTO {
        // SAFETY: isatty only inspects the descriptor.
        let is_tty = if stdout_is_tty < 0 { unsafe { libc::isatty(1) } } else { stdout_is_tty } != 0;
        *colopts &= !COL_ENABLE_MASK;
        if is_tty || pager_in_use() {
            *colopts |= COL_ENABLED;
        }
    }
}

const LAYOUT_SET: u32 = 1;
const ENABLE_SET: u32 = 2;

/// `arg` is the rest of the value, of which the first `len` bytes matter.
fn parse_option(arg: &[u8], len: usize, colopts: &mut u32, group_set: &mut u32) -> i32 {
    const OPTS: [(&[u8], u32, u32); 7] = [
        (b"always", COL_ENABLED, COL_ENABLE_MASK),
        (b"never", COL_DISABLED, COL_ENABLE_MASK),
        (b"auto", COL_AUTO, COL_ENABLE_MASK),
        (b"plain", COL_PLAIN, COL_LAYOUT_MASK),
        (b"column", COL_COLUMN, COL_LAYOUT_MASK),
        (b"row", COL_ROW, COL_LAYOUT_MASK),
        (b"dense", COL_DENSE, 0),
    ];
    let word = &arg[..len];
    for (name, value, mask) in OPTS {
        if mask != 0 {
            if word == name {
                *group_set |= if mask == COL_ENABLE_MASK { ENABLE_SET } else { LAYOUT_SET };
                *colopts = (*colopts & !mask) | value;
                return 0;
            }
        } else if word == name {
            *colopts |= value;
            return 0;
        } else if word.strip_prefix(b"no") == Some(name) {
            *colopts &= !value;
            return 0;
        }
    }
    error!("unsupported option '{}'", b(arg))
}

fn parse_config(colopts: &mut u32, mut value: &[u8]) -> i32 {
    let is_sep = |c: &u8| matches!(c, b' ' | b',');
    let mut group_set = 0;

    while !value.is_empty() {
        let len = value.iter().position(is_sep).unwrap_or(value.len());
        if len > 0 {
            if parse_option(value, len, colopts, &mut group_set) != 0 {
                return -1;
            }
            value = &value[len..];
        }
        value = &value[value.iter().take_while(|c| is_sep(c)).count()..];
    }
    // If none of "always", "never", and "auto" is specified, then setting
    // layout implies "always".
    //
    // Current value in COL_ENABLE_MASK is disregarded. This means if you set
    // column.ui = auto and pass --column=row, then "auto" will become
    // "always".
    if group_set & LAYOUT_SET != 0 && group_set & ENABLE_SET == 0 {
        *colopts = (*colopts & !COL_ENABLE_MASK) | COL_ENABLED;
    }
    0
}

/// Handles `column.ui` and `column.<command>`.
pub fn git_column_config(var: &[u8], value: Option<&[u8]>, command: Option<&[u8]>, colopts: &mut u32) -> i32 {
    let Some(key) = var.strip_prefix(b"column.") else {
        return 0;
    };
    if key != b"ui" && command != Some(key) {
        return 0;
    }
    let Some(value) = value else {
        // config_error_nonbool()
        return error!("missing value for '{}'", b(var));
    };
    if parse_config(colopts, value) != 0 {
        return error!("invalid column.{} mode {}", b(key), b(value));
    }
    0
}

/// `parseopt_column_callback()`: handles `--[no-]column[=<options>]`.
pub fn parseopt_column_callback(colopts: &mut u32, arg: Option<&[u8]>, unset: bool) -> i32 {
    *colopts |= COL_PARSEOPT;
    *colopts &= !COL_ENABLE_MASK;
    if unset {
        // --no-column == never
        return 0;
    }
    // --column == always unless "arg" states otherwise
    *colopts |= COL_ENABLED;
    arg.map_or(0, |arg| parse_config(colopts, arg))
}

/// The arguments of the Git command that `run_column_filter()` starts.
pub fn column_filter_args(colopts: u32, opts: Option<&ColumnOptions>) -> Vec<Vec<u8>> {
    let mut argv = vec![b"column".to_vec(), xstrfmt!("--raw-mode={}", colopts as i32)];
    if let Some(opts) = opts {
        if opts.padding < 0 {
            BUG!("padding must be non-negative");
        }
        if opts.width != 0 {
            argv.push(xstrfmt!("--width={}", opts.width));
        }
        if let Some(indent) = &opts.indent {
            argv.push(xstrfmt!("--indent={}", b(indent)));
        }
        if opts.padding != 0 {
            argv.push(xstrfmt!("--padding={}", opts.padding));
        }
    }
    argv
}

thread_local! {
    /// The copy of standard output and the process that filters what is written
    /// to it meanwhile.
    static FILTER: RefCell<Option<(i32, ChildProcess)>> = const { RefCell::new(None) };
}

/// Sends standard output through `git column` until [`stop_column_filter`].
/// Returns 0 on success.
pub fn run_column_filter(colopts: u32, opts: Option<&ColumnOptions>) -> i32 {
    let args = column_filter_args(colopts, opts);
    if FILTER.with_borrow(Option::is_some) {
        return -1;
    }
    let mut process = ChildProcess { args, in_: -1, git_cmd: true, ..ChildProcess::default() };
    stdout().flush();
    // SAFETY: dup only takes descriptors.
    process.out = unsafe { libc::dup(1) };
    if start_command(&mut process) != 0 {
        return -2;
    }
    // SAFETY: as above; descriptor 1 is replaced while its buffer is empty.
    let fd_out = unsafe {
        let fd_out = libc::dup(1);
        libc::close(1);
        libc::dup2(process.in_, 1);
        libc::close(process.in_);
        fd_out
    };
    FILTER.set(Some((fd_out, process)));
    0
}

/// Returns -1 if there is no filter.
pub fn stop_column_filter() -> i32 {
    let Some((fd_out, mut process)) = FILTER.take() else { return -1 };
    stdout().flush();
    close(1);
    finish_command(&mut process);
    // SAFETY: both are descriptors.
    unsafe { libc::dup2(fd_out, 1) };
    close(fd_out);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: [&str; 11] = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven"];

    fn show(mode: &str, columns: i32, opts: ColumnOptions) -> String {
        let mut colopts = 0;
        assert_eq!(parseopt_column_callback(&mut colopts, Some(mode.as_bytes()), false), 0);
        String::from_utf8(format_columns(&LIST, colopts, Some(&opts), || columns)).unwrap()
    }

    fn padding(padding: i32) -> ColumnOptions {
        ColumnOptions { padding, ..Default::default() }
    }

    // The expectations are those of t/t9002-column.sh.
    #[test]
    fn plain() {
        let indent = ColumnOptions { indent: Some(b"Z".to_vec()), ..padding(1) };
        assert_eq!(show("never", 80, indent.clone()), LIST.join("\n") + "\n");
        assert_eq!(show("plain", 80, indent), LIST.map(|s| format!("Z{s}\n")).concat());
        let nl = ColumnOptions { nl: Some(b"Z\n".to_vec()), ..padding(1) };
        assert_eq!(show("plain", 80, nl), LIST.map(|s| format!("{s}Z\n")).concat());
    }

    #[test]
    fn tables() {
        assert_eq!(
            show("column", 80, padding(1)),
            "one    two    three  four   five   six    seven  eight  nine   ten    eleven\n"
        );
        assert_eq!(show("column", 1, padding(1)), LIST.join("\n") + "\n");
        let expect = "one    seven\ntwo    eight\nthree  nine\nfour   ten\nfive   eleven\nsix\n";
        assert_eq!(show("column", 20, padding(1)), expect);
        assert_eq!(show("column,nodense", 20, padding(1)), expect);
        assert_eq!(
            show("column,dense", 20, padding(1)),
            "one   five  nine\ntwo   six   ten\nthree seven eleven\nfour  eight\n"
        );
        assert_eq!(
            show("column", 20, padding(2)),
            "one     seven\ntwo     eight\nthree   nine\nfour    ten\nfive    eleven\nsix\n"
        );
        assert_eq!(
            show("row", 20, padding(1)),
            "one    two\nthree  four\nfive   six\nseven  eight\nnine   ten\neleven\n"
        );
    }

    #[test]
    fn options() {
        let mut colopts = COL_AUTO;
        assert_eq!(git_column_config(b"column.ui", Some(b"row, dense"), None, &mut colopts), 0);
        assert_eq!(colopts, COL_ENABLED | COL_ROW | COL_DENSE);
        assert_eq!(git_column_config(b"column.tag", Some(b"auto nodense"), Some(b"tag"), &mut colopts), 0);
        assert_eq!(colopts, COL_AUTO | COL_ROW);
        assert_eq!(git_column_config(b"column.branch", Some(b"bogus"), Some(b"tag"), &mut colopts), 0);
        assert_eq!(git_column_config(b"column.ui", Some(b"nocolumn"), None, &mut colopts), -1);
        finalize_colopts(&mut colopts, 0, || true);
        assert!(column_active(colopts) && !explicitly_enable_column(colopts));
        assert_eq!(parseopt_column_callback(&mut colopts, None, true), 0);
        assert!(!column_active(colopts));
        let opts = ColumnOptions { width: 9, padding: 2, indent: Some(b"  ".to_vec()), nl: None };
        assert_eq!(
            column_filter_args(0x10, Some(&opts)),
            [&b"column"[..], b"--raw-mode=16", b"--width=9", b"--indent=  ", b"--padding=2"]
        );
    }
}
