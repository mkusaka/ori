//! `--word-diff`.
//!
//! The `--color-words` algorithm can be described as:
//!
//!   1. collect the minus/plus lines of a diff hunk, divided into
//!      minus-lines and plus-lines;
//!
//!   2. break both minus-lines and plus-lines into words and
//!      place them into two buffers with one word for each line;
//!
//!   3. use xdiff to run diff on the two buffers to get the words level diff;
//!
//! And for the common parts of the both file, we output the plus side text.
//! `current_plus` is used to trace the current position of the plus file
//! which printed. `last_minus` is used to trace the last minus word printed.
//!
//! For `--graph` to work with `--color-words`, we need to output the graph prefix
//! on each line of color words output. Generally, there are two conditions on
//! which we should output the prefix; see [`DiffWords::needs_prefix`].

use super::*;
use crate::color::GIT_COLOR_RESET;
use crate::ctype::isspace;
use crate::regex::{REG_EXTENDED, REG_NEWLINE};
use crate::usage::b;
use crate::xdiff::{XdEmitConf, XpParam};
use crate::xdiff_interface::xdi_diff_outf;

/// Lines to compare; `struct diff_words_buffer`.
#[derive(Default)]
struct DiffWordsBuffer {
    text: Vec<u8>,
    /// Begin and end of each word
    orig: Vec<(usize, usize)>,
}

impl DiffWordsBuffer {
    /// This function splits the words in the text, returns the list with
    /// newline separator, and saves the offsets of the original words.
    fn fill(&mut self, word_regex: Option<&Regex>) -> Vec<u8> {
        let mut out = Vec::new();
        // fake an empty "0th" word
        self.orig = vec![(0, 0)];
        let mut i = 0;
        while i < self.text.len() {
            let Some((begin, end)) = find_word_boundaries(&self.text, word_regex, i) else { break };
            // store original boundaries
            self.orig.push((begin, end));
            // store one word
            out.extend_from_slice(&self.text[begin..end]);
            out.push(b'\n');
            i = end;
        }
        out
    }
}

/// This function starts looking at `begin`.
fn find_word_boundaries(buffer: &[u8], word_regex: Option<&Regex>, mut begin: usize) -> Option<(usize, usize)> {
    if let Some(word_regex) = word_regex {
        while begin < buffer.len() {
            let mut m = [None];
            if !word_regex.exec_buf(&buffer[begin..], &mut m, 0) {
                return None;
            }
            let [Some(m)] = m else { return None };
            let word = &buffer[begin + m.start..begin + m.end];
            let len = word.iter().position(|&c| c == b'\n').unwrap_or(word.len());
            begin += m.start;
            if len > 0 {
                return Some((begin, begin + len));
            }
            begin += 1;
        }
    }

    // find the next word
    begin += buffer.get(begin..).unwrap_or(b"").iter().take_while(|&&c| isspace(c)).count();
    if begin >= buffer.len() {
        return None;
    }
    // find the end of the word
    let len = 1 + buffer[begin + 1..].iter().take_while(|&&c| !isspace(c)).count();
    Some((begin, begin + len))
}

#[derive(Clone, Copy)]
struct StyleElem {
    prefix: &'static [u8],
    suffix: &'static [u8],
    /// Empty if color is not enabled
    color: &'static [u8],
}

struct Style {
    new_word: StyleElem,
    old_word: StyleElem,
    ctx: StyleElem,
    newline: &'static [u8],
}

impl Style {
    fn new(o: &DiffOptions) -> Style {
        let elem = |prefix, suffix, color| StyleElem { prefix, suffix, color: o.color(color) };
        let (new, old, ctx) = (ColorDiff::FileNew, ColorDiff::FileOld, ColorDiff::Context);
        match o.word_diff {
            DiffWordsType::Porcelain => Style {
                new_word: elem(b"+", b"\n", new),
                old_word: elem(b"-", b"\n", old),
                ctx: elem(b" ", b"\n", ctx),
                newline: b"~\n",
            },
            DiffWordsType::Plain => Style {
                new_word: elem(b"{+", b"+}", new),
                old_word: elem(b"[-", b"-]", old),
                ctx: elem(b"", b"", ctx),
                newline: b"\n",
            },
            DiffWordsType::Color | DiffWordsType::None => Style {
                new_word: elem(b"", b"", new),
                old_word: elem(b"", b"", old),
                ctx: elem(b"", b"", ctx),
                newline: b"\n",
            },
        }
    }
}

/// `struct diff_words_data`
pub(super) struct DiffWords {
    minus: DiffWordsBuffer,
    plus: DiffWordsBuffer,
    current_plus: usize,
    last_minus: i64,
    word_regex: Option<Regex>,
    pub kind: DiffWordsType,
    style: Style,
}

fn write_helper(o: &mut DiffOptions, st_el: StyleElem, newline: &[u8], mut buf: &[u8]) {
    let mut print = false;
    let mut sb = Vec::new();
    while !buf.is_empty() {
        let p = buf.iter().position(|&c| c == b'\n');
        if print {
            sb.extend_from_slice(&o.prefix());
        }
        if p != Some(0) {
            sb.extend_from_slice(st_el.color);
            sb.extend_from_slice(st_el.prefix);
            sb.extend_from_slice(&buf[..p.unwrap_or(buf.len())]);
            sb.extend_from_slice(st_el.suffix);
            if !st_el.color.is_empty() {
                sb.extend_from_slice(GIT_COLOR_RESET);
            }
        }
        let Some(p) = p else { break };
        sb.extend_from_slice(newline);
        buf = &buf[p + 1..];
        print = true;
        if !buf.is_empty() {
            o.emit(DiffSymbol::WordDiff, &sb, 0);
            sb.clear();
        }
    }
    if !sb.is_empty() {
        o.emit(DiffSymbol::WordDiff, &sb, 0);
    }
}

impl DiffWords {
    /// `init_diff_words_data()`
    pub fn new(o: &DiffOptions, one: &DiffFilespec, two: &DiffFilespec) -> DiffWords {
        let from_driver = |spec: &DiffFilespec| load_driver(spec, Some(&o.repo.index())).word_regex.clone();
        let word_regex = o
            .word_regex
            .clone()
            .or_else(|| from_driver(one))
            .or_else(|| from_driver(two))
            .or_else(|| DIFF_WORD_REGEX_CFG.get());
        let word_regex = word_regex.map(|pattern| {
            Regex::new(&pattern, REG_EXTENDED | REG_NEWLINE)
                .unwrap_or_else(|_| die!("invalid regular expression: {}", b(&pattern)))
        });
        DiffWords {
            minus: DiffWordsBuffer::default(),
            plus: DiffWordsBuffer::default(),
            current_plus: 0,
            last_minus: 0,
            word_regex,
            kind: o.word_diff,
            style: Style::new(o),
        }
    }

    pub fn append_minus(&mut self, line: &[u8]) {
        self.minus.text.extend_from_slice(&line[1..]);
    }

    pub fn append_plus(&mut self, line: &[u8]) {
        self.plus.text.extend_from_slice(&line[1..]);
    }

    /// `color_words_output_graph_prefix()`
    fn needs_prefix(&self) -> bool {
        // The plus text must start as a new line, and if there is no minus
        // word printed, a graph prefix must be printed.
        self.last_minus == 0 && self.current_plus == 0
            // A graph prefix must be printed following a '\n'.
            || self.current_plus > 0 && self.plus.text[self.current_plus - 1] == b'\n'
    }

    /// `fn_out_diff_words_aux()`
    fn hunk(&mut self, opt: &mut DiffOptions, minus_first: i64, minus_len: i64, plus_first: i64, plus_len: i64) {
        // POSIX requires that first be decremented by one if len == 0...
        let bounds = |orig: &[(usize, usize)], first: i64, len: i64| match len {
            0 => (orig[first as usize].1, orig[first as usize].1),
            _ => (orig[first as usize].0, orig[(first + len - 1) as usize].1),
        };
        let (minus_begin, minus_end) = bounds(&self.minus.orig, minus_first, minus_len);
        let (plus_begin, plus_end) = bounds(&self.plus.orig, plus_first, plus_len);

        if self.needs_prefix() {
            // Upstream writes this even if the rest is buffered.
            let prefix = opt.prefix();
            opt.out().write(&prefix);
        }
        let style = &self.style;
        if self.current_plus != plus_begin {
            write_helper(opt, style.ctx, style.newline, &self.plus.text[self.current_plus..plus_begin]);
        }
        if minus_begin != minus_end {
            write_helper(opt, style.old_word, style.newline, &self.minus.text[minus_begin..minus_end]);
        }
        if plus_begin != plus_end {
            write_helper(opt, style.new_word, style.newline, &self.plus.text[plus_begin..plus_end]);
        }

        self.current_plus = plus_end;
        self.last_minus = minus_first;
    }

    /// this executes the word diff on the accumulated buffers
    fn show(&mut self, opt: &mut DiffOptions) {
        let line_prefix = opt.prefix();

        // special case: only removal
        if self.plus.text.is_empty() {
            opt.emit(DiffSymbol::WordDiff, &line_prefix, 0);
            write_helper(opt, self.style.old_word, self.style.newline, &self.minus.text);
            self.minus.text.clear();
            return;
        }

        self.current_plus = 0;
        self.last_minus = 0;

        let minus = self.minus.fill(self.word_regex.as_ref());
        let plus = self.plus.fill(self.word_regex.as_ref());
        let hunk_fn = |(words, opt): &mut (&mut DiffWords, &mut DiffOptions), mf, ml, pf, pl, _: &[u8]| {
            words.hunk(opt, mf, ml, pf, pl);
        };
        // as only the hunk header will be parsed, we need a 0-context
        let xecfg = XdEmitConf::default();
        if xdi_diff_outf(&minus, &plus, Some(&hunk_fn), None, &mut (&mut *self, &mut *opt), &XpParam::default(), &xecfg)
            .is_err()
        {
            die!("unable to generate word diff");
        }
        if self.current_plus != self.plus.text.len() {
            if self.needs_prefix() {
                opt.emit(DiffSymbol::WordDiff, &line_prefix, 0);
            }
            write_helper(opt, self.style.ctx, self.style.newline, &self.plus.text[self.current_plus..]);
        }
        self.minus.text.clear();
        self.plus.text.clear();
    }

    /// In "color-words" mode, show word-diff of words accumulated in the buffer
    pub fn flush(&mut self, opt: &mut DiffOptions) {
        if !self.minus.text.is_empty() || !self.plus.text.is_empty() {
            self.show(opt);
        }
    }
}
