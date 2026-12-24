//! Output of lines. With `emitted_symbols`, they are buffered in order to detect
//! moved ones.

use super::*;
use crate::color::GIT_COLOR_REVERSE;
use crate::cstdlib::{at, c_str};
use crate::ctype::{isalnum, isspace};
use crate::ws::{WS_INCOMPLETE_LINE, WS_RULE_MASK, WS_TAB_WIDTH_MASK, ws_check_emit};
use crate::xdiff::XDF_WHITESPACE_FLAGS;
use crate::xdiff_interface::{xdiff_compare_lines, xdiff_hash_string};
use std::collections::HashMap;

/// Each piece is written as it is; `set` follows the first character, which is in
/// `set_sign`.
#[allow(clippy::too_many_arguments)]
fn emit_line_0(
    o: &DiffOptions,
    set_sign: Option<&[u8]>,
    set: Option<&[u8]>,
    reverse: bool,
    reset: &[u8],
    first: u8,
    line: &[u8],
) {
    let mut needs_reset = false; // at the end of the line
    let prefix = o.prefix();
    let reverse = reverse && want_color(o.use_color);
    let mut file = o.out();

    file.write(&prefix);

    let (line, has_trailing_newline) = match line {
        [line @ .., b'\n'] => (line, true),
        _ => (line, false),
    };
    let (line, has_trailing_carriage_return) = match line {
        [line @ .., b'\r'] => (line, true),
        _ => (line, false),
    };

    if !line.is_empty() || first != 0 {
        if reverse {
            file.write(GIT_COLOR_REVERSE);
            needs_reset = true;
        }
        if let Some(set_sign) = set_sign {
            file.write(set_sign);
            needs_reset = true;
        }
        if first != 0 {
            file.putc(first);
        }
        if !line.is_empty() {
            if let Some(set) = set {
                // Callers pass two different colors if they pass both.
                if set_sign.is_some() {
                    file.write(reset);
                }
                file.write(set);
            }
            file.write(line);
            needs_reset = true; // 'line' may contain color codes.
        }
    }

    if needs_reset {
        file.write(reset);
    }
    if has_trailing_carriage_return {
        file.putc(b'\r');
    }
    if has_trailing_newline {
        file.putc(b'\n');
    }
}

pub(super) fn emit_line(o: &DiffOptions, set: &[u8], reset: &[u8], line: &[u8]) {
    emit_line_0(o, Some(set), None, false, reset, 0, line);
}

/// `enum diff_symbol`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiffSymbol {
    BinaryDiffHeader,
    BinaryDiffHeaderDelta,
    BinaryDiffHeaderLiteral,
    BinaryDiffBody,
    BinaryDiffFooter,
    StatsSummaryNoFiles,
    StatsSummaryAbbrev,
    StatsSummaryInsertsDeletes,
    StatsLine,
    WordDiff,
    StatSep,
    Summary,
    SubmoduleAdd,
    SubmoduleDel,
    SubmoduleUntracked,
    SubmoduleModified,
    SubmoduleHeader,
    SubmoduleError,
    SubmodulePipethrough,
    RewriteDiff,
    BinaryFiles,
    Header,
    FilepairPlus,
    FilepairMinus,
    WordsPorcelain,
    Words,
    Context,
    ContextIncomplete,
    Plus,
    Minus,
    ContextFraginfo,
    ContextMarker,
    Separator,
}

// Flags for content lines:
// 0..15 are whitespace rules (see ws.h)
// 16..18 are WSEH_NEW | WSEH_CONTEXT | WSEH_OLD
// 19 is marking if the line is blank at EOF
// 20..22 are used for color-moved.
pub(super) const DIFF_SYMBOL_CONTENT_BLANK_LINE_EOF: u32 = 1 << 19;
const DIFF_SYMBOL_MOVED_LINE: u32 = 1 << 20;
const DIFF_SYMBOL_MOVED_LINE_ALT: u32 = 1 << 21;
const DIFF_SYMBOL_MOVED_LINE_UNINTERESTING: u32 = 1 << 22;

const DIFF_SYMBOL_CONTENT_WS_MASK: u32 = WSEH_NEW | WSEH_OLD | WSEH_CONTEXT | WS_RULE_MASK;

/// `struct emitted_diff_symbol`: used when we need to buffer the output of the
/// diff output.
#[derive(Clone)]
pub struct EmittedSymbol {
    pub(super) line: Vec<u8>,
    flags: u32,
    /// Offset to first non-whitespace character
    indent_off: usize,
    /// The visual width of the indentation; `None` for blank lines
    indent_width: Option<i32>,
    id: usize,
    s: DiffSymbol,
}

struct MovedEntry {
    /// The index of the symbol
    es: usize,
    next_line: Option<usize>,
    next_match: Option<usize>,
}

struct MovedBlock {
    /// The index of the entry
    match_: usize,
    /// The whitespace delta of this block; `None` if all lines so far were blank
    wsd: Option<i32>,
}

fn fill_es_indent_data(es: &mut EmittedSymbol) {
    let s = &es.line;
    let len = s.len();
    let tab_width = (es.flags & WS_TAB_WIDTH_MASK) as i32;
    let mut off = 0;
    let mut width = 0;

    // skip any \v \f \r at start of indentation
    while at(s, off) == 0x0c || at(s, off) == 0x0b || (off + 1 < len && s[off] == b'\r') {
        off += 1;
    }

    // calculate the visual width of indentation
    loop {
        if at(s, off) == b' ' {
            width += 1;
            off += 1;
        } else if at(s, off) == b'\t' {
            width += tab_width - (width % tab_width);
            off += 1;
            while at(s, off) == b'\t' {
                width += tab_width;
                off += 1;
            }
        } else {
            break;
        }
    }

    // check if this line is blank
    if s[off.min(len)..].iter().all(|&c| isspace(c)) {
        es.indent_width = None;
        es.indent_off = len;
    } else {
        es.indent_off = off;
        es.indent_width = Some(width);
    }
}

/// In C, the width of a blank line is `INT_MIN`.
fn width(es: &EmittedSymbol) -> i32 {
    es.indent_width.unwrap_or(i32::MIN)
}

fn compute_ws_delta(a: &EmittedSymbol, b: &EmittedSymbol) -> Option<i32> {
    if a.indent_width.is_none() && b.indent_width.is_none() {
        return None;
    }
    Some(width(a).wrapping_sub(width(b)))
}

fn matches_in_block_with_wsd(cur: &EmittedSymbol, l: &EmittedSymbol, pmb: &mut MovedBlock) -> bool {
    // The text of each line must match
    if cur.id != l.id {
        return false;
    }
    // If 'l' and 'cur' are both blank then we don't need to check the
    // indent. We only need to check cur as we know the strings match.
    let Some(a_width) = cur.indent_width else { return true };

    // The indent changes of the block are known and stored in pmb->wsd;
    // however we need to check if the indent changes of the current line
    // match those of the current block.
    let delta = width(l).wrapping_sub(a_width);

    // If the previous lines of this block were all blank then set its
    // whitespace delta.
    *pmb.wsd.get_or_insert(delta) == delta
}

/// The entries with the same text as a line, `[added, deleted]`.
type MovedEntryList = Vec<[Option<usize>; 2]>;

/// The state of the detection of moved lines.
struct Moved<'a> {
    symbols: &'a mut Vec<EmittedSymbol>,
    entries: Vec<MovedEntry>,
    entry_list: MovedEntryList,
    color_moved: ColorMoved,
    allow_indentation_change: bool,
}

impl Moved<'_> {
    fn add_lines_to_move_detection(&mut self, ws_handling: u64) {
        let flags = ws_handling & XDF_WHITESPACE_FLAGS;
        let mut prev_line: Option<usize> = None;
        // The first symbols of each group of equal ones, by hash.
        let mut interned: HashMap<u64, Vec<usize>> = HashMap::new();

        for n in 0..self.symbols.len() {
            let l = &mut self.symbols[n];
            if l.s != DiffSymbol::Plus && l.s != DiffSymbol::Minus {
                prev_line = None;
                continue;
            }
            if self.allow_indentation_change {
                fill_es_indent_data(l);
            }

            let l = &self.symbols[n];
            let text = &l.line[l.indent_off..];
            let same_hash = interned.entry(xdiff_hash_string(text, flags)).or_default();
            let equal = same_hash.iter().map(|&i| &self.symbols[i]);
            let id = equal
                .filter(|es| xdiff_compare_lines(&es.line[es.indent_off..], text, flags))
                .map(|es| es.id)
                .next()
                .unwrap_or_else(|| {
                    same_hash.push(n);
                    self.entry_list.push([None; 2]);
                    self.entry_list.len() - 1
                });
            let s = l.s;
            self.symbols[n].id = id;

            let entry = self.entries.len();
            if let Some(prev) = prev_line
                && self.symbols[self.entries[prev].es].s == s
            {
                self.entries[prev].next_line = Some(entry);
            }
            prev_line = Some(entry);
            let head = &mut self.entry_list[id][usize::from(s == DiffSymbol::Minus)];
            self.entries.push(MovedEntry { es: n, next_line: None, next_match: *head });
            *head = Some(entry);
        }
    }

    fn pmb_advance_or_null(&self, l: usize, pmb: &mut Vec<MovedBlock>) {
        let l = &self.symbols[l];
        pmb.retain_mut(|block| {
            let Some(cur) = self.entries[block.match_].next_line else { return false };
            let es = &self.symbols[self.entries[cur].es];
            let matches =
                if self.allow_indentation_change { matches_in_block_with_wsd(es, l, block) } else { es.id == l.id };
            block.match_ = cur;
            matches
        });
    }

    fn fill_potential_moved_blocks(&self, mut match_: Option<usize>, l: usize, pmb: &mut Vec<MovedBlock>) {
        // The current line is the start of a new block.
        // Setup the set of potential blocks.
        while let Some(entry) = match_ {
            let wsd = if self.allow_indentation_change {
                compute_ws_delta(&self.symbols[l], &self.symbols[self.entries[entry].es])
            } else {
                Some(0)
            };
            pmb.push(MovedBlock { match_: entry, wsd });
            match_ = self.entries[entry].next_match;
        }
    }

    /// If `color_moved` is `Plain`, this function does nothing.
    ///
    /// Otherwise, if the last block has fewer alphanumeric characters than
    /// `COLOR_MOVED_MIN_ALNUM_COUNT`, unset `DIFF_SYMBOL_MOVED_LINE` on all lines
    /// in that block.
    ///
    /// The last block consists of the (n - block_length)'th line up to but not
    /// including the nth line.
    ///
    /// Returns false if the last block is empty or is unset by this function.
    fn adjust_last_block(&mut self, n: usize, block_length: usize) -> bool {
        if self.color_moved == ColorMoved::Plain {
            return block_length != 0;
        }
        let block = &mut self.symbols[n - block_length..n];
        let alnum = block.iter().rev().flat_map(|es| c_str(&es.line)).filter(|&&c| isalnum(c));
        if alnum.take(COLOR_MOVED_MIN_ALNUM_COUNT as usize).count() == COLOR_MOVED_MIN_ALNUM_COUNT as usize {
            return true;
        }
        for es in block {
            es.flags &= !DIFF_SYMBOL_MOVED_LINE_ZEBRA_MASK;
        }
        false
    }

    /// Find blocks of moved code, delegate actual coloring decision to helper
    fn mark_color_as_moved(&mut self) {
        let mut pmb: Vec<MovedBlock> = Vec::new(); // potentially moved blocks
        let mut flipped_block = false;
        let mut block_length = 0;
        let mut moved_symbol = DiffSymbol::BinaryDiffHeader;

        let mut n = 0;
        while n < self.symbols.len() {
            let (s, id) = (self.symbols[n].s, self.symbols[n].id);
            let mut match_ = match s {
                DiffSymbol::Plus => self.entry_list[id][1],
                DiffSymbol::Minus => self.entry_list[id][0],
                _ => {
                    flipped_block = false;
                    None
                }
            };

            if !pmb.is_empty() && (match_.is_none() || s != moved_symbol) {
                if !self.adjust_last_block(n, block_length) && block_length > 1 {
                    // Rewind in case there is another match
                    // starting at the second line of the block
                    match_ = None;
                    n -= block_length;
                }
                pmb.clear();
                block_length = 0;
                flipped_block = false;
            }
            if match_.is_none() {
                moved_symbol = DiffSymbol::BinaryDiffHeader;
                n += 1;
                continue;
            }

            if self.color_moved == ColorMoved::Plain {
                self.symbols[n].flags |= DIFF_SYMBOL_MOVED_LINE;
                n += 1;
                continue;
            }

            self.pmb_advance_or_null(n, &mut pmb);

            // After rewinding below, C still refers to the current line.
            let l = n;
            if pmb.is_empty() {
                let contiguous = self.adjust_last_block(n, block_length);

                if !contiguous && block_length > 1 {
                    // Rewind in case there is another match
                    // starting at the second line of the block
                    n -= block_length;
                } else {
                    self.fill_potential_moved_blocks(match_, l, &mut pmb);
                }

                flipped_block = contiguous && !pmb.is_empty() && moved_symbol == s && !flipped_block;
                moved_symbol = if pmb.is_empty() { DiffSymbol::BinaryDiffHeader } else { s };
                block_length = 0;
            }

            if !pmb.is_empty() {
                block_length += 1;
                self.symbols[l].flags |= DIFF_SYMBOL_MOVED_LINE;
                if flipped_block && self.color_moved != ColorMoved::Blocks {
                    self.symbols[l].flags |= DIFF_SYMBOL_MOVED_LINE_ALT;
                }
            }
            n += 1;
        }
        self.adjust_last_block(n, block_length);
    }

    fn dim_moved_lines(&mut self) {
        // If prev or next are not a plus or minus line,
        // pretend they don't exist
        let line = |es: &EmittedSymbol| matches!(es.s, DiffSymbol::Plus | DiffSymbol::Minus).then_some(es.flags);
        for n in 0..self.symbols.len() {
            // Not a plus or minus line, or not a moved line?
            let Some(flags) = line(&self.symbols[n]).filter(|f| f & DIFF_SYMBOL_MOVED_LINE != 0) else { continue };
            let prev = n.checked_sub(1).and_then(|n| line(&self.symbols[n]));
            let next = self.symbols.get(n + 1).and_then(line);

            // Inside a block?
            let same_block =
                |other: Option<u32>| other.is_some_and(|f| (f ^ flags) & DIFF_SYMBOL_MOVED_LINE_ZEBRA_MASK == 0);
            // Check if we are at an interesting bound:
            let interesting_bound = |other: Option<u32>| {
                other.is_some_and(|f| f & DIFF_SYMBOL_MOVED_LINE != 0 && (f ^ flags) & DIFF_SYMBOL_MOVED_LINE_ALT != 0)
            };
            if same_block(prev) && same_block(next) || !interesting_bound(prev) && !interesting_bound(next) {
                // The boundary to prev and next are not interesting,
                // so this line is not interesting as a whole
                self.symbols[n].flags |= DIFF_SYMBOL_MOVED_LINE_UNINTERESTING;
            }
        }
    }
}

const DIFF_SYMBOL_MOVED_LINE_ZEBRA_MASK: u32 = DIFF_SYMBOL_MOVED_LINE | DIFF_SYMBOL_MOVED_LINE_ALT;

/// Marks the moved lines among the buffered ones; part of
/// `diff_flush_patch_all_file_pairs()`.
pub(super) fn mark_moved_lines(o: &DiffOptions, symbols: &mut Vec<EmittedSymbol>) {
    let mut moved = Moved {
        symbols,
        entries: Vec::new(),
        entry_list: Vec::new(),
        color_moved: o.color_moved,
        allow_indentation_change: o.color_moved_ws_handling & COLOR_MOVED_WS_ALLOW_INDENTATION_CHANGE != 0,
    };
    moved.add_lines_to_move_detection(o.color_moved_ws_handling);
    moved.mark_color_as_moved();
    if o.color_moved == ColorMoved::ZebraDim {
        moved.dim_moved_lines();
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_line_ws_markup(
    o: &DiffOptions,
    set_sign: Option<&[u8]>,
    set: &[u8],
    reset: &[u8],
    sign_index: usize,
    line: &[u8],
    ws_rule: u32,
    blank_at_eof: bool,
) {
    let mut sign = o.output_indicators[sign_index];
    if DIFF_SUPPRESS_BLANK_EMPTY.get() && sign_index == OUTPUT_INDICATOR_CONTEXT && line == b"\n" {
        sign = 0;
    }

    let ws = if o.ws_error_highlight & ws_rule != 0 { o.color(ColorDiff::Whitespace) } else { b"" };

    if ws.is_empty() {
        match set_sign {
            None => emit_line_0(o, Some(set), None, false, reset, sign, line),
            Some(_) => emit_line_0(o, set_sign, Some(set), true, reset, sign, line),
        }
    } else if blank_at_eof {
        // Blank line at EOF - paint '+' as well
        emit_line_0(o, Some(ws), None, false, reset, sign, line);
    } else {
        // Emit just the prefix, then the rest.
        emit_line_0(o, Some(set_sign.unwrap_or(set)), None, set_sign.is_some(), reset, sign, b"");
        ws_check_emit(line, ws_rule, &mut o.out(), set, reset, ws);
    }
}

fn emit_diff_symbol_from_struct(o: &DiffOptions, s: DiffSymbol, line: &[u8], mut flags: u32) {
    use ColorDiff as C;
    if !o.has_file() {
        return;
    }
    // As the other colors, only asked for where it is needed.
    let reset = || o.color(C::Reset);
    let moved = flags & (DIFF_SYMBOL_MOVED_LINE | DIFF_SYMBOL_MOVED_LINE_ALT | DIFF_SYMBOL_MOVED_LINE_UNINTERESTING);
    /// Picks one of the colors for moved, alternative and uninteresting lines.
    fn moved_color(moved: u32, [plain, line, alt, dim, alt_dim]: [C; 5]) -> C {
        const ALT: u32 = DIFF_SYMBOL_MOVED_LINE | DIFF_SYMBOL_MOVED_LINE_ALT;
        const DIM: u32 = DIFF_SYMBOL_MOVED_LINE | DIFF_SYMBOL_MOVED_LINE_UNINTERESTING;
        const ALT_DIM: u32 = ALT | DIFF_SYMBOL_MOVED_LINE_UNINTERESTING;
        match moved {
            ALT_DIM => alt_dim,
            ALT => alt,
            DIM => dim,
            DIFF_SYMBOL_MOVED_LINE => line,
            _ => plain,
        }
    }
    // For lines of diffs of diffs
    let first = line.first().copied().unwrap_or(0);
    let dual = o.flags.dual_color_diffed_diffs;
    let with_prefix = |before: &str, after: &str| {
        let text = [&o.prefix(), before.as_bytes(), c_str(line), after.as_bytes()].concat();
        o.out().write(&text);
    };

    match s {
        DiffSymbol::SubmoduleHeader
        | DiffSymbol::SubmoduleError
        | DiffSymbol::SubmodulePipethrough
        | DiffSymbol::StatsSummaryInsertsDeletes
        | DiffSymbol::Summary
        | DiffSymbol::StatsLine
        | DiffSymbol::BinaryDiffBody
        | DiffSymbol::ContextFraginfo => emit_line(o, b"", b"", line),
        DiffSymbol::ContextIncomplete => {
            let error = flags & WS_INCOMPLETE_LINE != 0 && flags & o.ws_error_highlight != 0;
            emit_line(o, o.color(if error { C::Whitespace } else { C::Context }), reset(), line);
        }
        DiffSymbol::ContextMarker => emit_line(o, o.color(C::Context), reset(), line),
        DiffSymbol::Separator => {
            let prefix = o.prefix();
            let mut file = o.out();
            file.write(&prefix);
            file.putc(o.line_termination);
        }
        DiffSymbol::Context => {
            let set = match first {
                b'+' if dual => C::FileNew,
                b'@' if dual => C::Fraginfo,
                b'-' if dual => C::FileOld,
                _ => C::Context,
            };
            let ws = flags & DIFF_SYMBOL_CONTENT_WS_MASK;
            emit_line_ws_markup(o, None, o.color(set), reset(), OUTPUT_INDICATOR_CONTEXT, line, ws, false);
        }
        DiffSymbol::Plus => {
            let colors = [C::FileNew, C::FileNewMoved, C::FileNewMovedAlt, C::FileNewMovedDim, C::FileNewMovedAltDim];
            let mut set = o.color(moved_color(moved, colors));
            let mut set_sign = None;
            if dual {
                set_sign = Some(set);
                set = o.color(match first {
                    b'-' => C::FileOldBold,
                    b'@' => C::Fraginfo,
                    b'+' => C::FileNewBold,
                    _ => C::ContextBold,
                });
                flags &= !DIFF_SYMBOL_CONTENT_WS_MASK;
            }
            let ws = flags & DIFF_SYMBOL_CONTENT_WS_MASK;
            let eof = flags & DIFF_SYMBOL_CONTENT_BLANK_LINE_EOF != 0;
            emit_line_ws_markup(o, set_sign, set, reset(), OUTPUT_INDICATOR_NEW, line, ws, eof);
        }
        DiffSymbol::Minus => {
            let colors = [C::FileOld, C::FileOldMoved, C::FileOldMovedAlt, C::FileOldMovedDim, C::FileOldMovedAltDim];
            let mut set = o.color(moved_color(moved, colors));
            let mut set_sign = None;
            if dual {
                set_sign = Some(set);
                set = o.color(match first {
                    b'+' => C::FileNewDim,
                    b'@' => C::Fraginfo,
                    b'-' => C::FileOldDim,
                    _ => C::ContextDim,
                });
            }
            let ws = flags & DIFF_SYMBOL_CONTENT_WS_MASK;
            emit_line_ws_markup(o, set_sign, set, reset(), OUTPUT_INDICATOR_OLD, line, ws, false);
        }
        DiffSymbol::WordsPorcelain => {
            emit_line(o, o.color(C::Context), reset(), line);
            o.out().write(b"~\n");
        }
        // Skip the prefix character
        DiffSymbol::Words => emit_line(o, o.color(C::Context), reset(), &line[1..]),
        DiffSymbol::FilepairPlus | DiffSymbol::FilepairMinus => {
            let line = c_str(line);
            let marker: &[u8] = if s == DiffSymbol::FilepairPlus { b"+++ " } else { b"--- " };
            let tab: &[u8] = if line.contains(&b' ') { b"\t" } else { b"" };
            let text = [&o.prefix(), o.color(C::Metainfo), marker, line, reset(), tab, b"\n"].concat();
            o.out().write(&text);
        }
        DiffSymbol::BinaryFiles | DiffSymbol::Header => o.out().write(c_str(line)),
        DiffSymbol::BinaryDiffHeader => with_prefix("GIT binary patch\n", ""),
        DiffSymbol::BinaryDiffHeaderDelta => with_prefix("delta ", "\n"),
        DiffSymbol::BinaryDiffHeaderLiteral => with_prefix("literal ", "\n"),
        DiffSymbol::BinaryDiffFooter => with_prefix("", "\n"),
        DiffSymbol::RewriteDiff => emit_line(o, o.color(C::Fraginfo), reset(), line),
        DiffSymbol::SubmoduleAdd => emit_line(o, o.color(C::FileNew), reset(), line),
        DiffSymbol::SubmoduleDel => emit_line(o, o.color(C::FileOld), reset(), line),
        DiffSymbol::SubmoduleUntracked => with_prefix("Submodule ", " contains untracked content\n"),
        DiffSymbol::SubmoduleModified => with_prefix("Submodule ", " contains modified content\n"),
        DiffSymbol::StatsSummaryNoFiles => emit_line(o, b"", b"", b" 0 files changed\n"),
        DiffSymbol::StatsSummaryAbbrev => emit_line(o, b"", b"", b" ...\n"),
        DiffSymbol::WordDiff => o.out().write(c_str(line)),
        DiffSymbol::StatSep => o.out().write(o.stat_sep.as_deref().unwrap_or(b"")),
    }
}

impl DiffOptions {
    /// `emit_diff_symbol()`
    pub(super) fn emit(&mut self, s: DiffSymbol, line: &[u8], flags: u32) {
        if let Some(symbols) = &mut self.emitted_symbols {
            symbols.push(EmittedSymbol { line: line.to_vec(), flags, indent_off: 0, indent_width: Some(0), id: 0, s });
        } else {
            emit_diff_symbol_from_struct(self, s, line, flags);
        }
    }

    /// Writes a buffered symbol.
    pub(super) fn emit_buffered(&self, e: &EmittedSymbol) {
        emit_diff_symbol_from_struct(self, e.s, &e.line, e.flags);
    }
}

pub fn diff_emit_submodule_del(o: &mut DiffOptions, line: &[u8]) {
    o.emit(DiffSymbol::SubmoduleDel, line, 0);
}

pub fn diff_emit_submodule_add(o: &mut DiffOptions, line: &[u8]) {
    o.emit(DiffSymbol::SubmoduleAdd, line, 0);
}

pub fn diff_emit_submodule_untracked(o: &mut DiffOptions, path: &[u8]) {
    o.emit(DiffSymbol::SubmoduleUntracked, path, 0);
}

pub fn diff_emit_submodule_modified(o: &mut DiffOptions, path: &[u8]) {
    o.emit(DiffSymbol::SubmoduleModified, path, 0);
}

pub fn diff_emit_submodule_header(o: &mut DiffOptions, header: &[u8]) {
    o.emit(DiffSymbol::SubmoduleHeader, header, 0);
}

pub fn diff_emit_submodule_error(o: &mut DiffOptions, err: &[u8]) {
    o.emit(DiffSymbol::SubmoduleError, err, 0);
}

pub fn diff_emit_submodule_pipethrough(o: &mut DiffOptions, line: &[u8]) {
    o.emit(DiffSymbol::SubmodulePipethrough, line, 0);
}
