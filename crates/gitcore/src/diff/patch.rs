//! Patches and `--check`.

use super::*;
use crate::abspath::is_absolute_path;
use crate::base85::chunk_and_encode85;
use crate::color::GIT_COLOR_REVERSE;
use crate::cstdlib::{strtol, strtoumax};
use crate::diff_delta::diff_delta;
use crate::diffcore::{DiffFilepair, FileData, MAX_SCORE, RangeSet};
use crate::git_zlib::deflate_buffer;
use crate::merge_ll::{is_conflict_marker_line, ll_merge_marker_size};
use crate::object::{S_IFLNK, S_IFMT, S_IFREG, s_isgitlink};
use crate::object_name::repo_find_unique_abbrev;
use crate::odb::FALLBACK_DEFAULT_ABBREV;
use crate::quote::{CQUOTE_NODQ, quote_c_style, quote_two_c_style};
use crate::repository::the_repository;
use crate::submodule::{show_submodule_diff_summary, show_submodule_inline_diff};
use crate::usage::b;
use crate::userdiff::{ExternalDiff, UserdiffDriver, UserdiffFuncname, userdiff_find_by_path};
use crate::utf8::utf8_width;
use crate::ws::*;
use crate::xdiff::*;
use crate::xdiff_interface::{xdi_diff_outf, xdiff_set_find_func};
use std::borrow::Cow;

/// `struct emit_callback`
struct EmitCallback<'a> {
    opt: &'a mut DiffOptions,
    ws_rule: u32,
    /// Line numbers of the blank lines at the end that are not in the preimage
    blank_at_eof: BlankAtEof,
    lno_in_preimage: i32,
    lno_in_postimage: i32,
    last_line_kind: u8,
    label_path: Option<[Vec<u8>; 2]>,
    diff_words: Option<words::DiffWords>,
    header: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Default)]
struct BlankAtEof {
    in_preimage: i32,
    in_postimage: i32,
}

/// `diff_filepair_is_phoney()`: This function specifically looks for pairs
/// injected by `create_filepairs_for_header_only_notifications()`. Such
/// pairs are "phoney" in that they do not represent any
/// content or even mode difference, but were inserted because
/// the queue previously had no pair associated with
/// that path but we needed some pair to avoid losing the
/// "remerge CONFLICT" header associated with the path.
fn diff_filepair_is_phoney(one: &DiffFilespec, two: &DiffFilespec) -> bool {
    !one.valid() && !two.valid()
}

fn count_lines(data: &[u8]) -> i32 {
    let newlines = data.iter().filter(|&&c| c == b'\n').count();
    // no trailing newline
    let incomplete = data.last().is_some_and(|&c| c != b'\n');
    (newlines + usize::from(incomplete)) as i32
}

fn count_trailing_blank(data: &[u8]) -> i32 {
    let mut cnt = 0;
    // `end` is just past the content of the last line that is left.
    let mut end = data.strip_suffix(b"\n").unwrap_or(data).len();
    // Upstream does not look at a line that consists of the first byte.
    while end > 1 {
        let start = data[..end].iter().rposition(|&c| c == b'\n').map_or(0, |p| p + 1);
        if !ws_blank_line(&data[start..end]) {
            break;
        }
        cnt += 1;
        let Some(next) = start.checked_sub(1) else { break };
        end = next;
    }
    cnt
}

fn check_blank_at_eof(one: &[u8], two: &[u8]) -> BlankAtEof {
    let (l1, l2) = (count_trailing_blank(one), count_trailing_blank(two));
    if l2 <= l1 {
        return BlankAtEof::default();
    }
    BlankAtEof { in_preimage: count_lines(one) - l1 + 1, in_postimage: count_lines(two) - l2 + 1 }
}

impl EmitCallback<'_> {
    fn new(opt: &mut DiffOptions, ws_rule: u32) -> EmitCallback<'_> {
        EmitCallback {
            opt,
            ws_rule,
            blank_at_eof: BlankAtEof::default(),
            lno_in_preimage: 0,
            lno_in_postimage: 0,
            last_line_kind: 0,
            label_path: None,
            diff_words: None,
            header: None,
        }
    }

    fn new_blank_line_at_eof(&self, line: &[u8]) -> bool {
        let blank = self.blank_at_eof;
        self.ws_rule & WS_BLANK_AT_EOF != 0
            && blank.in_preimage != 0
            && blank.in_postimage != 0
            && blank.in_preimage <= self.lno_in_preimage
            && blank.in_postimage <= self.lno_in_postimage
            && ws_blank_line(line)
    }

    fn emit_add_line(&mut self, line: &[u8]) {
        let mut flags = WSEH_NEW | self.ws_rule;
        if self.new_blank_line_at_eof(line) {
            flags |= DIFF_SYMBOL_CONTENT_BLANK_LINE_EOF;
        }
        self.opt.emit(DiffSymbol::Plus, line, flags);
    }

    fn emit_del_line(&mut self, line: &[u8]) {
        self.opt.emit(DiffSymbol::Minus, line, WSEH_OLD | self.ws_rule);
    }

    fn emit_context_line(&mut self, line: &[u8]) {
        self.opt.emit(DiffSymbol::Context, line, WSEH_CONTEXT | self.ws_rule);
    }

    fn emit_incomplete_line_marker(&mut self, line: &[u8]) {
        let flags = match self.last_line_kind {
            b'+' => WSEH_NEW,
            b'-' => WSEH_OLD,
            _ => WSEH_CONTEXT,
        };
        self.opt.emit(DiffSymbol::ContextIncomplete, line, flags | self.ws_rule);
    }

    fn emit_hunk_header(&mut self, line: &[u8]) {
        let context = self.opt.color(ColorDiff::Context);
        let frag = self.opt.color(ColorDiff::Fraginfo);
        let func = self.opt.color(ColorDiff::Funcinfo);
        let reset = self.opt.color(ColorDiff::Reset);
        let atat = b"@@";

        // As a hunk header must begin with "@@ -<old>, +<new> @@",
        // it always is at least 10 bytes long.
        let end = if line.len() >= 10 && line.starts_with(atat) {
            line[2..].windows(2).position(|w| w == atat)
        } else {
            None
        };
        let Some(end) = end else {
            self.opt.emit(DiffSymbol::ContextMarker, line, 0);
            return;
        };
        let end = end + 4; // skip over @@

        // The hunk header in fraginfo color
        let mut msgbuf = Vec::new();
        if self.opt.flags.dual_color_diffed_diffs && want_color(self.opt.use_color) {
            msgbuf.extend_from_slice(GIT_COLOR_REVERSE);
        }
        msgbuf.extend_from_slice(frag);
        let counts = if self.opt.flags.suppress_hunk_header_line_count { &atat[..] } else { &line[..end] };
        msgbuf.extend_from_slice(counts);
        msgbuf.extend_from_slice(reset);

        // trailing "\r\n"
        //
        // Upstream shortens the line while it counts from its end, so that it
        // looks at the last byte and the third from last.
        let mut len = line.len();
        for i in 1..3 {
            if matches!(line[len - i], b'\r' | b'\n') {
                len -= 1;
            }
        }

        // blank before the func header
        let rest = line.get(end..len).unwrap_or(b"");
        let blank = rest.iter().take_while(|&&c| c == b' ' || c == b'\t').count();
        for (color, text) in [(context, &rest[..blank]), (func, &rest[blank..])] {
            if !text.is_empty() {
                msgbuf.extend_from_slice(color);
                msgbuf.extend_from_slice(text);
                msgbuf.extend_from_slice(reset);
            }
        }

        msgbuf.extend_from_slice(&line[len..]);
        if msgbuf.last() != Some(&b'\n') {
            msgbuf.push(b'\n');
        }
        self.opt.emit(DiffSymbol::ContextFraginfo, &msgbuf, 0);
    }

    fn emit_rewrite_lines(&mut self, prefix: u8, data: &[u8]) {
        for line in data.split_inclusive(|&c| c == b'\n') {
            let mut line = Cow::Borrowed(line);
            if !line.ends_with(b"\n") {
                line.to_mut().push(b'\n');
            }
            if prefix != b'+' {
                self.lno_in_preimage += 1;
                self.emit_del_line(&line);
            } else {
                self.lno_in_postimage += 1;
                self.emit_add_line(&line);
            }
        }
        if !data.ends_with(b"\n") {
            self.last_line_kind = prefix;
            self.emit_incomplete_line_marker(b"\\ No newline at end of file\n");
        }
    }

    fn find_lno(&mut self, line: &[u8]) {
        self.lno_in_preimage = 0;
        self.lno_in_postimage = 0;
        let Some(p) = line.iter().position(|&c| c == b'-') else { return };
        let line = &line[p + 1..];
        self.lno_in_preimage = strtol(line).0 as i32;
        let Some(p) = line.iter().position(|&c| c == b'+') else { return };
        self.lno_in_postimage = strtol(&line[p + 1..]).0 as i32;
    }

    fn flush_words(&mut self) {
        if let Some(words) = &mut self.diff_words {
            words.flush(self.opt);
        }
    }

    /// `fn_out_consume()`
    fn consume(&mut self, line: &[u8]) -> bool {
        self.opt.found_changes = true;

        if let Some(header) = self.header.take() {
            self.opt.emit(DiffSymbol::Header, &header, 0);
        }
        if let Some([minus, plus]) = self.label_path.take() {
            self.opt.emit(DiffSymbol::FilepairMinus, &minus, 0);
            self.opt.emit(DiffSymbol::FilepairPlus, &plus, 0);
        }

        if line[0] == b'@' {
            self.flush_words();
            self.find_lno(line);
            self.emit_hunk_header(&line[..sane_truncate_line(line)]);
            return false;
        }

        if let Some(words) = &mut self.diff_words {
            match line[0] {
                b'-' => words.append_minus(line),
                b'+' => words.append_plus(line),
                // Eat the "no newline at eof" marker as if we
                // saw a "+" or "-" line with nothing on it,
                // and return without flushing to
                // defer processing. If this is the end of
                // preimage, more "+" lines may come after it.
                b'\\' if line.starts_with(b"\\ ") => {}
                _ => {
                    let s = match words.kind {
                        DiffWordsType::Porcelain => DiffSymbol::WordsPorcelain,
                        _ => DiffSymbol::Words,
                    };
                    self.flush_words();
                    self.opt.emit(s, line, 0);
                }
            }
            return false;
        }

        match line[0] {
            b'+' => {
                self.lno_in_postimage += 1;
                self.emit_add_line(&line[1..]);
            }
            b'-' => {
                self.lno_in_preimage += 1;
                self.emit_del_line(&line[1..]);
            }
            b' ' => {
                self.lno_in_postimage += 1;
                self.lno_in_preimage += 1;
                self.emit_context_line(&line[1..]);
            }
            b'\\' => {
                // incomplete line at the end
                if !matches!(self.last_line_kind, b'+' | b'-' | b' ') {
                    BUG!("fn_out_consume: '\\No newline' after unknown line ({})", b(&[self.last_line_kind]));
                }
                self.lno_in_preimage += 1;
                self.emit_incomplete_line_marker(line);
            }
            _ => BUG!("fn_out_consume: unknown line '{}'", b(line)),
        }
        self.last_line_kind = line[0];
        false
    }

    /// `quick_consume()`
    fn quick_consume(&mut self) -> bool {
        self.opt.found_changes = true;
        true
    }
}

fn add_line_count(out: &mut Vec<u8>, count: i32) {
    match count {
        0 => out.extend_from_slice(b"0,0"),
        1 => out.push(b'1'),
        _ => addf!(*out, "1,{}", count),
    }
}

/// The length of the part of the line that is not cut in the middle of a
/// character.
fn sane_truncate_line(line: &[u8]) -> usize {
    let mut rest = line;
    while !rest.is_empty() && utf8_width(&mut rest).is_some() {}
    line.len() - rest.len()
}

/// The whitespace rule for a new file.
fn whitespace_rule_for(o: &DiffOptions, path: &[u8], two: &DiffFilespec) -> u32 {
    let rule = whitespace_rule(Some(&o.repo.index()), path);
    // symlink being an incomplete line is not a news
    if two.mode.get() & S_IFMT == S_IFLNK { rule & !WS_INCOMPLETE_LINE } else { rule }
}

fn strip_slash(name: &[u8]) -> &[u8] {
    name.strip_prefix(b"/").unwrap_or(name)
}

fn emit_rewrite_diff(
    names: [&[u8]; 2],
    one: &DiffFilespec,
    two: &DiffFilespec,
    textconv: [Option<&UserdiffDriver>; 2],
    o: &mut DiffOptions,
) {
    let mut prefixes = [&o.a_prefix, &o.b_prefix];
    if DIFF_MNEMONIC_PREFIX.get() && o.flags.reverse_diff {
        prefixes.reverse();
    }
    let labels = [0, 1].map(|i| {
        let mut label = Vec::new();
        quote_two_c_style(&mut label, prefixes[i].as_deref().unwrap_or(b""), strip_slash(names[i]), 0);
        label
    });

    let data_one = fill_textconv(o.repo, textconv[0], one);
    let data_two = fill_textconv(o.repo, textconv[1], two);
    let ws_rule = whitespace_rule_for(o, strip_slash(names[1]), two);
    let irreversible_delete = o.irreversible_delete;

    let mut ecbdata = EmitCallback::new(o, ws_rule);
    if ws_rule & WS_BLANK_AT_EOF != 0 {
        ecbdata.blank_at_eof = check_blank_at_eof(&data_one, &data_two);
    }
    ecbdata.lno_in_preimage = 1;
    ecbdata.lno_in_postimage = 1;

    let (lc_a, lc_b) = (count_lines(&data_one), count_lines(&data_two));
    ecbdata.opt.emit(DiffSymbol::FilepairMinus, &labels[0], 0);
    ecbdata.opt.emit(DiffSymbol::FilepairPlus, &labels[1], 0);

    let mut out = b"@@ -".to_vec();
    if irreversible_delete {
        out.extend_from_slice(b"?,?");
    } else {
        add_line_count(&mut out, lc_a);
    }
    out.extend_from_slice(b" +");
    add_line_count(&mut out, lc_b);
    out.extend_from_slice(b" @@\n");
    ecbdata.opt.emit(DiffSymbol::RewriteDiff, &out, 0);

    if lc_a != 0 && !irreversible_delete {
        ecbdata.emit_rewrite_lines(b'-', &data_one);
    }
    if lc_b != 0 {
        ecbdata.emit_rewrite_lines(b'+', &data_two);
    }
}

/// State for the line-range callback wrappers that sit between
/// `xdi_diff_outf()` and [`EmitCallback::consume`]. xdiff produces a normal,
/// unfiltered diff; the wrappers intercept each hunk header and line,
/// track post-image position, and forward only lines that fall within
/// the requested ranges. Contiguous in-range lines are collected into
/// range hunks and flushed with a synthetic @@ header so that
/// `consume` sees well-formed unified-diff fragments.
///
/// Removal lines ('-') cannot be classified by post-image position, so
/// they are buffered in `pending_rm` until the next '+' or ' ' line
/// reveals whether they precede an in-range line (flush into range hunk) or
/// an out-of-range line (discard).
struct LineRangeCallback<'a, 'b> {
    orig: EmitCallback<'a>,
    ranges: &'b RangeSet,
    /// index into the range_set
    cur_range: usize,

    // Post/pre-image line counters (1-based, set from hunk headers)
    lno_post: i64,
    lno_pre: i64,

    /// Function name from most recent xdiff hunk header; 80 bytes at most.
    func: Vec<u8>,

    /// Range hunk being accumulated for the current range
    rhunk: Vec<u8>,
    rhunk_old_begin: i64,
    rhunk_old_count: i64,
    rhunk_new_begin: i64,
    rhunk_new_count: i64,
    rhunk_active: bool,
    rhunk_has_changes: bool,

    /// Removal lines not yet known to be in-range
    pending_rm: Vec<u8>,
    pending_rm_count: i64,
    /// pre-image line of first pending
    pending_rm_pre_begin: i64,

    /// latched error from `orig`
    ret: bool,
}

impl LineRangeCallback<'_, '_> {
    fn discard_pending_rm(&mut self) {
        self.pending_rm.clear();
        self.pending_rm_count = 0;
    }

    /// Moves pending removal lines into the range hunk.
    fn drain_pending_rm(&mut self) {
        if self.pending_rm_count != 0 {
            self.rhunk.extend_from_slice(&self.pending_rm);
            self.rhunk_old_count += self.pending_rm_count;
            self.rhunk_has_changes = true;
            self.discard_pending_rm();
        }
    }

    fn flush_rhunk(&mut self) {
        if !self.rhunk_active || self.ret {
            return;
        }
        self.drain_pending_rm();
        self.rhunk_active = false;
        let rhunk = std::mem::take(&mut self.rhunk);

        // Suppress context-only hunks: they contain no actual changes
        // and would just be noise. This can happen when the inflated
        // ctxlen causes xdiff to emit context covering a range that
        // has no changes in this commit.
        if !self.rhunk_has_changes {
            return;
        }

        let mut hdr = Vec::new();
        addf!(
            hdr,
            "@@ -{},{} +{},{} @@",
            self.rhunk_old_begin,
            self.rhunk_old_count,
            self.rhunk_new_begin,
            self.rhunk_new_count
        );
        if !self.func.is_empty() {
            hdr.push(b' ');
            hdr.extend_from_slice(&self.func);
        }
        hdr.push(b'\n');
        self.ret = self.orig.consume(&hdr);

        // Replay buffered lines one at a time
        for line in rhunk.split_inclusive(|&c| c == b'\n') {
            if self.ret {
                break;
            }
            self.ret = self.orig.consume(line);
        }
    }

    /// `line_range_hunk_fn()`
    fn hunk(&mut self, old_begin: i64, new_begin: i64, func: &[u8]) {
        // When count > 0, begin is 1-based. When count == 0, begin is
        // adjusted down by 1 by xdl_emit_hunk_hdr(), but no lines of
        // that type will arrive, so the value is unused.
        //
        // Any pending removal lines from the previous xdiff hunk are
        // intentionally left in pending_rm: the line callback will
        // flush or discard them when the next content line reveals
        // whether the removals precede in-range content.
        self.lno_post = new_begin;
        self.lno_pre = old_begin;
        self.func = func[..func.len().min(80)].to_vec();
    }

    /// `line_range_line_fn()`
    fn line(&mut self, line: &[u8]) -> bool {
        if self.ret {
            return true;
        }
        match line[0] {
            b'-' => {
                if self.pending_rm_count == 0 {
                    self.pending_rm_pre_begin = self.lno_pre;
                }
                self.lno_pre += 1;
                self.pending_rm.extend_from_slice(line);
                self.pending_rm_count += 1;
                return false;
            }
            b'\\' => {
                if self.pending_rm_count != 0 {
                    self.pending_rm.extend_from_slice(line);
                } else if self.rhunk_active {
                    self.rhunk.extend_from_slice(line);
                }
                // otherwise outside tracked range; drop silently
                return false;
            }
            b'+' | b' ' => {}
            c => BUG!("unexpected diff line type '{}'", b(&[c])),
        }

        let lno_0 = self.lno_post - 1;
        let cur_pre = self.lno_pre; // save before advancing for context lines
        self.lno_post += 1;
        if line[0] == b' ' {
            self.lno_pre += 1;
        }

        // Advance past ranges we've passed
        let ranges = &self.ranges.ranges;
        while ranges.get(self.cur_range).is_some_and(|r| lno_0 >= r.end) {
            if self.rhunk_active {
                self.flush_rhunk();
            }
            self.discard_pending_rm();
            self.cur_range += 1;
        }

        // Past all ranges, or before current range
        if ranges.get(self.cur_range).is_none_or(|cur| lno_0 < cur.start) {
            self.discard_pending_rm();
            return self.ret;
        }

        // In range so start a new range hunk if needed
        if !self.rhunk_active {
            self.rhunk_active = true;
            self.rhunk_has_changes = false;
            self.rhunk_new_begin = lno_0 + 1;
            self.rhunk_old_begin = if self.pending_rm_count != 0 { self.pending_rm_pre_begin } else { cur_pre };
            self.rhunk_old_count = 0;
            self.rhunk_new_count = 0;
            self.rhunk.clear();
        }
        self.drain_pending_rm();

        self.rhunk.extend_from_slice(line);
        self.rhunk_new_count += 1;
        if line[0] == b'+' {
            self.rhunk_has_changes = true;
        } else {
            self.rhunk_old_count += 1;
        }
        self.ret
    }
}

fn quote_two(one: &[u8], two: &[u8]) -> Vec<u8> {
    let mut res = Vec::new();
    let need_one = quote_c_style(one, &mut res, CQUOTE_NODQ);
    let need_two = quote_c_style(two, &mut res, CQUOTE_NODQ);
    if need_one || need_two {
        res.insert(0, b'"');
        res.push(b'"');
    }
    res
}

fn emit_binary_diff_body(o: &mut DiffOptions, one: &[u8], two: &[u8]) {
    let level = the_repository().cfg().zlib_compression_level.get();
    // We could do deflated delta, or we could do just deflated two,
    // whichever is smaller.
    let deflated = deflate_buffer(two, level);
    let mut delta = None;
    if !one.is_empty() && !two.is_empty() {
        delta = diff_delta(one, two, deflated.len()).map(|delta| (delta.len(), deflate_buffer(&delta, level)));
    }

    let data = match delta {
        Some((orig_size, delta)) if delta.len() < deflated.len() => {
            o.emit(DiffSymbol::BinaryDiffHeaderDelta, orig_size.to_string().as_bytes(), 0);
            delta
        }
        _ => {
            o.emit(DiffSymbol::BinaryDiffHeaderLiteral, two.len().to_string().as_bytes(), 0);
            deflated
        }
    };

    // emit data encoded in base85
    chunk_and_encode85(&data, |line| o.emit(DiffSymbol::BinaryDiffBody, line, 0));
    o.emit(DiffSymbol::BinaryDiffFooter, b"", 0);
}

fn emit_binary_diff(o: &mut DiffOptions, one: &[u8], two: &[u8]) {
    o.emit(DiffSymbol::BinaryDiffHeader, b"", 0);
    emit_binary_diff_body(o, one, two);
    emit_binary_diff_body(o, two, one);
}

fn diff_funcname_pattern(o: &DiffOptions, one: &DiffFilespec) -> Option<UserdiffFuncname> {
    let driver = load_driver(one, Some(&o.repo.index()));
    driver.funcname.pattern.is_some().then(|| driver.funcname.clone())
}

pub fn diff_set_mnemonic_prefix(options: &mut DiffOptions, a: &[u8], b: &[u8]) {
    options.a_prefix.get_or_insert_with(|| a.to_vec());
    options.b_prefix.get_or_insert_with(|| b.to_vec());
}

/// `additional_headers()`
pub(super) fn additional_headers<'a>(o: &'a DiffOptions, path: &[u8]) -> Option<&'a StringList> {
    o.additional_path_headers.as_ref()?.get(path)
}

fn add_formatted_headers(msg: &mut Vec<u8>, more_headers: &StringList, line_prefix: &[u8], meta: &[u8], reset: &[u8]) {
    for header in more_headers.strings() {
        for line in header.split_inclusive(|&c| c == b'\n') {
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            msg.extend_from_slice(&[line_prefix, meta, line, reset, b"\n"].concat());
        }
    }
}

/// Returns `false` if there is no such algorithm.
pub(super) fn set_diff_algorithm(opts: &mut DiffOptions, alg: &[u8]) -> bool {
    let Some(value) = parse_algorithm_value(alg) else { return false };
    // clear out previous settings
    opts.xdl_opts &= !XDF_DIFF_ALGORITHM_MASK;
    opts.xdl_opts |= value;
    true
}

/// `fill_mmfile()` for both sides.
fn fill_both(o: &DiffOptions, one: &DiffFilespec, two: &DiffFilespec) -> (Rc<FileData>, Rc<FileData>) {
    match (fill_mmfile(o.repo, one), fill_mmfile(o.repo, two)) {
        (Some(one), Some(two)) => (one, two),
        _ => die!("unable to read files to diff"),
    }
}

/// The number of context lines that the environment asks for.
fn context_from_env() -> Option<i64> {
    let diffopts = crate::wrapper::getenv("GIT_DIFF_OPTS")?;
    let v = diffopts.strip_prefix(b"--unified=").or_else(|| diffopts.strip_prefix(b"-u"))?;
    Some(strtoumax(v).0 as i64)
}

/// What to show for a pair.
struct PatchRequest<'a> {
    names: [&'a [u8]; 2],
    xfrm_msg: &'a [u8],
    must_show_header: bool,
    complete_rewrite: bool,
    line_ranges: Option<Rc<RangeSet>>,
}

fn builtin_diff(one: &DiffFilespec, two: &DiffFilespec, o: &mut DiffOptions, request: PatchRequest<'_>) {
    diff_set_mnemonic_prefix(o, b"a/", b"b/");

    let is_gitlink_or_absent = |spec: &DiffFilespec| !spec.valid() || s_isgitlink(spec.mode.get());
    if o.submodule_format != DiffSubmoduleFormat::Short
        && is_gitlink_or_absent(one)
        && is_gitlink_or_absent(two)
        && !diff_filepair_is_phoney(one, two)
    {
        let show = match o.submodule_format {
            DiffSubmoduleFormat::Log => show_submodule_diff_summary,
            _ => show_submodule_inline_diff,
        };
        let path = one.path.borrow().clone();
        show(o, &path, &one.oid.get(), &two.oid.get(), two.dirty_submodule.get());
        o.found_changes = true;
        return;
    }

    show_patch(one, two, o, request);
    one.free_data();
    two.free_data();
}

/// The part of `builtin_diff()` up to `free_ab_and_return`.
fn show_patch(one: &DiffFilespec, two: &DiffFilespec, o: &mut DiffOptions, request: PatchRequest<'_>) {
    let r = o.repo;
    let meta = o.color(ColorDiff::Metainfo);
    let reset = o.color(ColorDiff::Reset);
    let line_prefix = o.prefix();
    let PatchRequest { names: [name_a, name_b], xfrm_msg, mut must_show_header, complete_rewrite, line_ranges } =
        request;

    let (mut textconv_one, mut textconv_two) = (None, None);
    if o.flags.allow_textconv {
        textconv_one = get_textconv(r, one);
        textconv_two = get_textconv(r, two);
    }
    let (textconv_one, textconv_two) = (textconv_one.as_deref(), textconv_two.as_deref());

    // Never use a non-valid filename anywhere if at all possible
    let name_a = if one.valid() { name_a } else { name_b };
    let name_b = if two.valid() { name_b } else { name_a };

    let mut prefixes = [&o.a_prefix, &o.b_prefix].map(|p| p.as_deref().unwrap_or(b""));
    if o.flags.reverse_diff {
        prefixes.reverse();
    }
    let a_one = quote_two(prefixes[0], strip_slash(name_a));
    let b_two = quote_two(prefixes[1], strip_slash(name_b));
    // Pairs generated from create_filepairs_for_header_only_notifications()
    // avoid the "/dev/null" special casing, because we do not want such pairs
    // shown as either "new file" or "deleted file" below.
    let phoney = diff_filepair_is_phoney(one, two);
    let label = |spec: &DiffFilespec, name: &Vec<u8>| {
        if spec.valid() || phoney { name.clone() } else { b"/dev/null".to_vec() }
    };
    let lbl = [label(one, &a_one), label(two, &b_two)];

    let (mode_one, mode_two) = (one.mode.get(), two.mode.get());
    let mut header = [&line_prefix, meta, b"diff --git ", &a_one, b" ", &b_two, reset, b"\n"].concat();
    let mode_line = |header: &mut Vec<u8>, what: &str, mode: u32| {
        addf!(*header, "{}{}{} {:06o}{}\n", b(&line_prefix), b(meta), what, mode, b(reset));
    };
    if lbl[0].starts_with(b"/") {
        // /dev/null
        mode_line(&mut header, "new file mode", mode_two);
        header.extend_from_slice(xfrm_msg);
        o.found_changes = true;
        must_show_header = true;
    } else if lbl[1].starts_with(b"/") {
        mode_line(&mut header, "deleted file mode", mode_one);
        header.extend_from_slice(xfrm_msg);
        o.found_changes = true;
        must_show_header = true;
    } else {
        if mode_one != mode_two {
            mode_line(&mut header, "old mode", mode_one);
            mode_line(&mut header, "new mode", mode_two);
            o.found_changes = true;
            must_show_header = true;
        }
        header.extend_from_slice(xfrm_msg);

        // we do not run diff between different kind
        // of objects.
        if (mode_one ^ mode_two) & S_IFMT != 0 {
            return;
        }
        if complete_rewrite
            && (textconv_one.is_some() || !diff_filespec_is_binary(r, one))
            && (textconv_two.is_some() || !diff_filespec_is_binary(r, two))
        {
            o.emit(DiffSymbol::Header, &header, 0);
            emit_rewrite_diff([name_a, name_b], one, two, [textconv_one, textconv_two], o);
            o.found_changes = true;
            return;
        }
    }

    if o.irreversible_delete && lbl[1].starts_with(b"/") {
        o.emit(DiffSymbol::Header, &header, 0);
        return;
    }

    if !o.flags.text
        && (textconv_one.is_none() && diff_filespec_is_binary(r, one)
            || textconv_two.is_none() && diff_filespec_is_binary(r, two))
    {
        let differ = |o: &mut DiffOptions| {
            let text = [&o.prefix(), &b"Binary files "[..], &lbl[0], b" and ", &lbl[1], b" differ\n"].concat();
            o.emit(DiffSymbol::BinaryFiles, &text, 0);
            o.found_changes = true;
        };
        let is_unread_file = |spec: &DiffFilespec| spec.data.borrow().is_none() && spec.mode.get() & S_IFMT == S_IFREG;
        if is_unread_file(one) && is_unread_file(two) && !o.flags.binary {
            if one.oid.get() == two.oid.get() {
                if must_show_header {
                    o.emit(DiffSymbol::Header, &header, 0);
                }
                return;
            }
            o.emit(DiffSymbol::Header, &header, 0);
            differ(o);
            return;
        }
        let (mf1, mf2) = fill_both(o, one, two);
        // Quite common confusing case
        if mf1[..] == mf2[..] {
            if must_show_header {
                o.emit(DiffSymbol::Header, &header, 0);
            }
            return;
        }
        o.emit(DiffSymbol::Header, &header, 0);
        if o.flags.binary {
            emit_binary_diff(o, &mf1, &mf2);
            o.found_changes = true;
        } else {
            differ(o);
        }
        return;
    }

    if must_show_header {
        o.emit(DiffSymbol::Header, &header, 0);
        header.clear();
    }

    let mf1 = fill_textconv(r, textconv_one, one);
    let mf2 = fill_textconv(r, textconv_two, two);
    let ws_rule = whitespace_rule_for(o, name_b, two);
    let pe = diff_funcname_pattern(o, one).or_else(|| diff_funcname_pattern(o, two));

    let (ignore_regex, anchors) = (o.ignore_regex.clone(), o.anchors.clone());
    let xpp = XpParam { flags: o.xdl_opts, ignore_regex: &ignore_regex, anchors: &anchors };
    let mut xecfg = XdEmitConf {
        ctxlen: i64::from(o.context),
        interhunkctxlen: i64::from(o.interhunkcontext),
        flags: XDL_EMIT_FUNCNAMES,
        find_func: None,
    };
    if o.flags.funccontext {
        xecfg.flags |= XDL_EMIT_FUNCCONTEXT;
    }
    if let Some(pe) = &pe {
        xdiff_set_find_func(&mut xecfg, pe.pattern.as_deref().unwrap_or(b""), pe.cflags);
    }
    if let Some(ctxlen) = context_from_env() {
        xecfg.ctxlen = ctxlen;
    }

    let mut ecbdata = EmitCallback::new(o, ws_rule);
    if ws_rule & WS_BLANK_AT_EOF != 0 {
        ecbdata.blank_at_eof = check_blank_at_eof(&mf1, &mf2);
    }
    if !ecbdata.opt.flags.suppress_diff_headers {
        ecbdata.label_path = Some(lbl);
        ecbdata.header = Some(header).filter(|header| !header.is_empty());
    }
    if ecbdata.opt.word_diff != DiffWordsType::None {
        ecbdata.diff_words = Some(words::DiffWords::new(ecbdata.opt, one, two));
    }

    let failed = || -> ! { die!("unable to generate diff for {}", b(&one.path())) };
    if !ecbdata.opt.has_file() {
        // Unlike the normal output case, we need to ignore the
        // result here, because aborting early is reported as an error.
        _ = xdi_diff_outf(
            &mf1,
            &mf2,
            None,
            Some(&|ecb: &mut EmitCallback<'_>, _: &[u8]| ecb.quick_consume()),
            &mut ecbdata,
            &xpp,
            &xecfg,
        );
    } else if let Some(line_ranges) = line_ranges {
        // Inflate ctxlen so that all changes within
        // any single range are merged into one xdiff
        // hunk and the inter-change context is emitted.
        // The callback clips back to range boundaries.
        //
        // The optimal ctxlen depends on where changes
        // fall within the range, which is only known
        // after xdiff runs; the max range span is the
        // upper bound that guarantees correctness in a
        // single pass.
        let max_span = line_ranges.ranges.iter().map(|r| r.end - r.start).max().unwrap_or(0);
        xecfg.ctxlen = xecfg.ctxlen.max(max_span);

        let mut state = LineRangeCallback {
            orig: ecbdata,
            ranges: &line_ranges,
            cur_range: 0,
            lno_post: 0,
            lno_pre: 0,
            func: Vec::new(),
            rhunk: Vec::new(),
            rhunk_old_begin: 0,
            rhunk_old_count: 0,
            rhunk_new_begin: 0,
            rhunk_new_count: 0,
            rhunk_active: false,
            rhunk_has_changes: false,
            pending_rm: Vec::new(),
            pending_rm_count: 0,
            pending_rm_pre_begin: 0,
            ret: false,
        };
        let hunk_fn = |s: &mut LineRangeCallback<'_, '_>, old_begin, _, new_begin, _, func: &[u8]| {
            s.hunk(old_begin, new_begin, func);
        };
        let line_fn = |s: &mut LineRangeCallback<'_, '_>, line: &[u8]| s.line(line);
        if xdi_diff_outf(&mf1, &mf2, Some(&hunk_fn), Some(&line_fn), &mut state, &xpp, &xecfg).is_err() {
            failed();
        }
        state.flush_rhunk();
        if state.ret {
            failed();
        }
        ecbdata = state.orig;
    } else {
        let line_fn = |ecb: &mut EmitCallback<'_>, line: &[u8]| ecb.consume(line);
        if xdi_diff_outf(&mf1, &mf2, None, Some(&line_fn), &mut ecbdata, &xpp, &xecfg).is_err() {
            failed();
        }
    }
    ecbdata.flush_words();
}

fn builtin_diffstat(
    names: (&[u8], Option<&[u8]>),
    specs: Option<(&DiffFilespec, &DiffFilespec)>,
    diffstat: &mut Diffstat,
    o: &DiffOptions,
    p: &DiffFilepair,
) {
    let r = o.repo;
    let (name_a, name_b) = names;
    let complete_rewrite = !p.is_unmerged.get() && p.status.get() == DIFF_STATUS_MODIFIED && p.score.get() != 0;

    let mut data = DiffstatFile {
        from_name: name_b.map(|_| name_a.to_vec()),
        name: name_b.unwrap_or(name_a).to_vec(),
        is_interesting: p.status.get() != DIFF_STATUS_UNKNOWN,
        ..Default::default()
    };
    if o.flags.stat_with_summary {
        data.comments = get_compact_summary(p, name_b.is_some());
    }

    let Some((one, two)) = specs else {
        data.is_unmerged = true;
        diffstat.push(data);
        return;
    };

    // saves some reads if true, not a guarantee of diff outcome
    let may_differ = !same_valid_oid(one, two);
    let mut unchanged = false;

    if diff_filespec_is_binary(r, one) || diff_filespec_is_binary(r, two) {
        data.is_binary = true;
        if may_differ {
            data.added = diff_filespec_size(r, two);
            data.deleted = diff_filespec_size(r, one);
        }
    } else if complete_rewrite {
        diff_populate_filespec(r, one, &PopulateOptions::default());
        diff_populate_filespec(r, two, &PopulateOptions::default());
        data.deleted = count_lines(&one.data()) as i64 as u64;
        data.added = count_lines(&two.data()) as i64 as u64;
    } else if may_differ {
        let (mf1, mf2) = fill_both(o, one, two);
        let xpp = XpParam { flags: o.xdl_opts, ignore_regex: &o.ignore_regex, anchors: &o.anchors };
        let xecfg = XdEmitConf {
            ctxlen: i64::from(o.context),
            interhunkctxlen: i64::from(o.interhunkcontext),
            flags: XDL_EMIT_NO_HUNK_HDR,
            find_func: None,
        };
        let consume = |x: &mut DiffstatFile, line: &[u8]| {
            match line[0] {
                b'+' => x.added += 1,
                b'-' => x.deleted += 1,
                _ => {}
            }
            false
        };
        if xdi_diff_outf(&mf1, &mf2, None, Some(&consume), &mut data, &xpp, &xecfg).is_err() {
            die!("unable to generate diffstat for {}", b(&one.path()));
        }

        // Omit diffstats of modified files where nothing changed.
        // Even if may_differ, this might be the case due to
        // ignoring whitespace changes, etc.
        //
        // But note that we special-case additions, deletions,
        // renames, and mode changes as adding an empty file,
        // for example is still of interest.
        unchanged = one.valid()
            && two.valid()
            && p.status.get() == DIFF_STATUS_MODIFIED
            && data.added == 0
            && data.deleted == 0
            && !p.mode_changed();
    }
    if !unchanged {
        diffstat.push(data);
    }

    one.free_data();
    two.free_data();
}

/// `struct checkdiff_t`
struct Checkdiff<'a> {
    filename: &'a [u8],
    lineno: i64,
    conflict_marker_size: i32,
    o: &'a DiffOptions,
    ws_rule: u32,
    status: u32,
    last_line_kind: u8,
}

impl Checkdiff<'_> {
    fn report(&self, what: &str) {
        let prefix = self.o.prefix();
        self.o.out().printf(format_args!("{}{}:{}: {}\n", b(&prefix), b(self.filename), self.lineno, what));
    }

    /// `checkdiff_consume()`
    fn consume(&mut self, line: &[u8]) -> bool {
        let last_line_kind = std::mem::replace(&mut self.last_line_kind, line[0]);
        match line[0] {
            b'+' => {
                self.lineno += 1;
                if is_conflict_marker_line(&line[1..], self.conflict_marker_size).is_some() {
                    self.status |= 1;
                    self.report("leftover conflict marker");
                }
                let bad = ws_check(&line[1..], self.ws_rule);
                if bad == 0 {
                    return false;
                }
                self.status |= bad;
                self.report(&format!("{}.", whitespace_error_string(bad)));
                let set = self.o.color(ColorDiff::FileNew);
                let reset = self.o.color(ColorDiff::Reset);
                let ws = self.o.color(ColorDiff::Whitespace);
                emit_line(self.o, set, reset, &line[..1]);
                ws_check_emit(&line[1..], self.ws_rule, &mut self.o.out(), set, reset, ws);
            }
            b' ' => self.lineno += 1,
            b'\\' if self.ws_rule & WS_INCOMPLETE_LINE != 0 && last_line_kind == b'+' => {
                // no newline at the end of the line
                self.status |= WS_INCOMPLETE_LINE;
                self.report(&format!("{}.", whitespace_error_string(WS_INCOMPLETE_LINE)));
            }
            _ => {}
        }
        false
    }
}

fn builtin_checkdiff(filename: &[u8], attr_path: &[u8], one: &DiffFilespec, two: &DiffFilespec, o: &mut DiffOptions) {
    let mut data = Checkdiff {
        filename,
        lineno: 0,
        conflict_marker_size: ll_merge_marker_size(Some(&o.repo.index()), attr_path),
        o,
        ws_rule: whitespace_rule_for(o, attr_path, two),
        status: 0,
        last_line_kind: 0,
    };
    let (mf1, mf2) = fill_both(o, one, two);

    // All the other codepaths check both sides, but not checking
    // the "old" side here is deliberate. We are checking the newly
    // introduced changes, and as long as the "new" side is text, we
    // can and should check what it introduces.
    if !diff_filespec_is_binary(o.repo, two) {
        // at least one context line
        let xecfg = XdEmitConf { ctxlen: 1, ..Default::default() };
        let hunk_fn = |data: &mut Checkdiff<'_>, _, _, nb: i64, _, _: &[u8]| data.lineno = nb - 1;
        let line_fn = |data: &mut Checkdiff<'_>, line: &[u8]| data.consume(line);
        if xdi_diff_outf(&mf1, &mf2, Some(&hunk_fn), Some(&line_fn), &mut data, &XpParam::default(), &xecfg).is_err() {
            die!("unable to generate checkdiff for {}", b(&one.path()));
        }

        if data.ws_rule & WS_BLANK_AT_EOF != 0 {
            let blank_at_eof = check_blank_at_eof(&mf1, &mf2).in_postimage;
            if blank_at_eof != 0 {
                let err = whitespace_error_string(WS_BLANK_AT_EOF);
                o.out().printf(format_args!("{}:{}: {}.\n", b(filename), blank_at_eof, err));
                data.status = 1; // report errors
            }
        }
    }
    let failed = data.status != 0;
    one.free_data();
    two.free_data();
    if failed {
        o.flags.check_failed = true;
    }
}

pub(super) fn similarity_index(p: &DiffFilepair) -> i32 {
    (f64::from(i32::from(p.score.get()) * 100) / MAX_SCORE) as i32
}

pub(super) fn diff_abbrev_oid(oid: &ObjectId, abbrev: i32) -> String {
    if crate::setup::have_repository() {
        return repo_find_unique_abbrev(the_repository(), oid, abbrev);
    }
    let mut hex = oid.to_string();
    let abbrev = if abbrev < 0 { FALLBACK_DEFAULT_ABBREV as usize } else { abbrev as usize };
    if abbrev > hex.len() {
        BUG!("oid abbreviation out of range: {}", abbrev);
    }
    if abbrev != 0 {
        hex.truncate(abbrev);
    }
    hex
}

/// Returns the message and whether it must be shown even if there is no
/// difference in contents.
fn fill_metainfo(
    name: &[u8],
    other: Option<&[u8]>,
    one: &DiffFilespec,
    two: &DiffFilespec,
    o: &DiffOptions,
    p: &DiffFilepair,
    use_color: GitColorbool,
) -> (Vec<u8>, bool) {
    let set = diff_get_color(use_color, ColorDiff::Metainfo);
    let reset = diff_get_color(use_color, ColorDiff::Reset);
    let line_prefix = o.prefix();
    let mut msg = Vec::new();
    let mut must_show_header = true;

    match p.status.get() {
        status @ (DIFF_STATUS_COPIED | DIFF_STATUS_RENAMED) => {
            let what = if status == DIFF_STATUS_COPIED { "copy" } else { "rename" };
            msg.extend_from_slice(&[&line_prefix[..], set].concat());
            addf!(msg, "similarity index {}%", similarity_index(p));
            for (direction, name) in [("from", name), ("to", other.unwrap_or(b""))] {
                msg.extend_from_slice(&[reset, b"\n", &line_prefix, set].concat());
                addf!(msg, "{} {} ", what, direction);
                quote_c_style(name, &mut msg, 0);
            }
            msg.extend_from_slice(reset);
            msg.push(b'\n');
        }
        DIFF_STATUS_MODIFIED if p.score.get() != 0 => {
            msg.extend_from_slice(&[&line_prefix[..], set].concat());
            addf!(msg, "dissimilarity index {}%{}\n", similarity_index(p), b(reset));
        }
        _ => must_show_header = false,
    }
    if let Some(more_headers) = additional_headers(o, name) {
        add_formatted_headers(&mut msg, more_headers, &line_prefix, set, reset);
        must_show_header = true;
    }
    if one.oid.get() != two.oid.get() {
        let hexsz = the_repository().hash_algo().hexsz() as i32;
        let mut abbrev = if o.abbrev != 0 { o.abbrev } else { crate::environment::DEFAULT_ABBREV.get() };
        if o.flags.full_index {
            abbrev = hexsz;
        }
        let is_binary = |spec| fill_mmfile(o.repo, spec).is_some() && diff_filespec_is_binary(o.repo, spec);
        if o.flags.binary && (is_binary(one) || is_binary(two)) {
            abbrev = hexsz;
        }
        msg.extend_from_slice(&[&line_prefix[..], set].concat());
        addf!(msg, "index {}..{}", diff_abbrev_oid(&one.oid.get(), abbrev), diff_abbrev_oid(&two.oid.get(), abbrev));
        if one.mode.get() == two.mode.get() {
            addf!(msg, " {:06o}", one.mode.get());
        }
        msg.extend_from_slice(reset);
        msg.push(b'\n');
    }
    (msg, must_show_header)
}

/// The names of a pair as shown and as used to look up attributes.
#[derive(Clone, Copy)]
struct PairNames<'a> {
    name: &'a [u8],
    other: Option<&'a [u8]>,
    attr_path: &'a [u8],
}

fn run_diff_cmd(
    pgm: Option<&ExternalDiff>,
    names: PairNames<'_>,
    specs: Option<(&DiffFilespec, &DiffFilespec)>,
    o: &mut DiffOptions,
    p: &DiffFilepair,
) {
    let PairNames { name, other, attr_path } = names;
    let mut drv = None;
    if o.flags.allow_external || !o.ignore_driver_algorithm {
        drv = userdiff_find_by_path(Some(&o.repo.index()), attr_path);
    }
    let from_driver = drv.as_ref().map(|drv| &drv.external).filter(|ext| o.flags.allow_external && ext.cmd.is_some());
    let pgm = from_driver.or(pgm);

    let mut msg = (Vec::new(), false);
    if let Some((one, two)) = specs {
        // don't use colors when the header is intended for an
        // external diff driver
        let use_color = if pgm.is_some() { GitColorbool::Never } else { o.use_color };
        msg = fill_metainfo(name, other, one, two, o, p, use_color);
    }
    let (xfrm_msg, must_show_header) = msg;

    if let Some(pgm) = pgm {
        run_external_diff(pgm, name, other, specs, Some(&xfrm_msg[..]).filter(|msg| !msg.is_empty()), o);
        return;
    }
    let Some((one, two)) = specs else {
        if o.has_file() {
            o.out().printf(format_args!("* Unmerged path {}\n", b(name)));
        }
        o.found_changes = true;
        return;
    };
    if !o.ignore_driver_algorithm
        && let Some(algorithm) = drv.as_ref().and_then(|drv| drv.algorithm.as_deref())
    {
        set_diff_algorithm(o, algorithm);
    }
    let request = PatchRequest {
        names: [name, other.unwrap_or(name)],
        xfrm_msg: &xfrm_msg,
        must_show_header,
        complete_rewrite: p.status.get() == DIFF_STATUS_MODIFIED && p.score.get() != 0,
        line_ranges: p.line_ranges.borrow().clone(),
    };
    builtin_diff(one, two, o, request);
    if matches!(p.status.get(), DIFF_STATUS_COPIED | DIFF_STATUS_RENAMED) {
        o.found_changes = true;
    }
}

/// Strip the prefix but do not molest /dev/null and absolute paths
pub(super) fn strip_prefix(prefix_length: usize, name: &[u8]) -> &[u8] {
    if is_absolute_path(name) { name } else { strip_slash(name.get(prefix_length..).unwrap_or(b"")) }
}

/// The paths of both sides of a pair, the second one only if it differs.
fn pair_paths(p: &DiffFilepair) -> (Rc<[u8]>, Option<Rc<[u8]>>) {
    let (one, two) = (p.one.path(), p.two.path());
    let other = (one != two).then_some(two);
    (one, other)
}

pub(super) fn run_diff(p: &DiffFilepair, o: &mut DiffOptions) {
    let mut pgm = external_diff();
    let (name, other) = pair_paths(p);
    let prefix_length = o.prefix_length;
    let mut names = PairNames {
        name: strip_prefix(prefix_length, &name),
        other: other.as_deref().map(|other| strip_prefix(prefix_length, other)),
        attr_path: &name,
    };
    if !o.flags.allow_external {
        pgm = None;
    }

    if p.is_unmerged.get() {
        names.other = None;
        run_diff_cmd(pgm, names, None, o, p);
        return;
    }

    let (one, two) = (&p.one, &p.two);
    diff_fill_oid_info(one);
    diff_fill_oid_info(two);

    if pgm.is_none() && one.valid() && two.valid() && p.type_changed() {
        // a filepair that changes between file and symlink
        // needs to be split into deletion and creation.
        let null = DiffFilespec::new(two.path());
        run_diff_cmd(None, names, Some((one, &null)), o, p);
        let null = DiffFilespec::new(one.path());
        run_diff_cmd(None, names, Some((&null, two)), o, p);
    } else {
        run_diff_cmd(pgm, names, Some((one, two)), o, p);
    }
}

pub(super) fn run_diffstat(p: &DiffFilepair, o: &mut DiffOptions, diffstat: &mut Diffstat) {
    let (name, other) = pair_paths(p);
    if !o.ignore_driver_algorithm
        && let Some(drv) = userdiff_find_by_path(Some(&o.repo.index()), &name)
        && let Some(algorithm) = &drv.algorithm
    {
        set_diff_algorithm(o, algorithm);
    }

    if p.is_unmerged.get() {
        builtin_diffstat((&name, None), None, diffstat, o, p);
        return;
    }

    let names =
        (strip_prefix(o.prefix_length, &name), other.as_deref().map(|other| strip_prefix(o.prefix_length, other)));
    diff_fill_oid_info(&p.one);
    diff_fill_oid_info(&p.two);
    builtin_diffstat(names, Some((&p.one, &p.two)), diffstat, o, p);
}

pub(super) fn run_checkdiff(p: &DiffFilepair, o: &mut DiffOptions) {
    if p.is_unmerged.get() {
        return;
    }
    let (name, other) = pair_paths(p);
    let attr_path = other.as_deref().unwrap_or(&name);
    diff_fill_oid_info(&p.one);
    diff_fill_oid_info(&p.two);
    builtin_checkdiff(strip_prefix(o.prefix_length, attr_path), attr_path, &p.one, &p.two, o);
}
