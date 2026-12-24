//! Searching for patterns in files, objects and buffers. Ported from grep.c.
//!
//! A [`GrepOpt`] is set up with patterns and flags, compiled by
//! [`compile_grep_patterns`] and then applied to any number of sources. Worker
//! threads search with [`GrepParams`] in sources that went through
//! [`GrepSource::prepare`] on the main thread. All they use of a repository is
//! its object database, to read the object of the source.

mod pcre2;

use crate::color::{
    GIT_COLOR_BOLD_RED, GIT_COLOR_CYAN, GIT_COLOR_GREEN, GIT_COLOR_MAGENTA, GIT_COLOR_RESET, GitColorbool, color_parse,
    git_config_colorbool,
};
use crate::config::{config_error_nonbool, git_config_bool, lookup_config};
use crate::cstdlib::c_str;
use crate::ctype::{is_regex_special, isalnum, isalpha, isspace};
use crate::diff::{fill_textconv, want_color};
use crate::diffcore::{DiffFilespec, FileData};
use crate::gettext::is_utf8_locale;
use crate::hash::ObjectId;
use crate::odb::{Odb, obj_read_lock, obj_read_unlock};
use crate::parse_options::OptInt;
use crate::promisor_remote::repo_has_promisor_remote;
use crate::regex::{REG_EXTENDED, REG_ICASE, REG_NEWLINE, REG_NOTBOL, RegMatch, Regex};
use crate::replace_object::{prepare_replace_object, replace_refs_enabled};
use crate::repository::Repository;
use crate::usage::{b, errno, set_errno};
use crate::userdiff::{
    UserdiffDriver, UserdiffFuncname, userdiff_config, userdiff_find_by_name, userdiff_find_by_path,
    userdiff_get_textconv,
};
use crate::wrapper::{close, lstat, open, read_in_full, s_isreg};
use crate::xdiff::XdEmitConf;
use crate::xdiff::xutils::memchr;
use crate::xdiff_interface::{buffer_is_binary, xdiff_set_find_func};
use pcre2::Pcre2;
use std::borrow::Cow;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GrepPatToken {
    Pattern,
    PatternHead,
    PatternBody,
    And,
    OpenParen,
    CloseParen,
    Not,
    Or,
}

impl GrepPatToken {
    fn is_atom(self) -> bool {
        matches!(self, GrepPatToken::Pattern | GrepPatToken::PatternHead | GrepPatToken::PatternBody)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GrepContext {
    Head,
    Body,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GrepHeaderField {
    Author,
    Committer,
    Reflog,
}

const HEADER_FIELDS: [GrepHeaderField; 3] =
    [GrepHeaderField::Author, GrepHeaderField::Committer, GrepHeaderField::Reflog];

impl GrepHeaderField {
    /// The start of the header lines with this field.
    fn prefix(self) -> &'static [u8] {
        match self {
            GrepHeaderField::Author => b"author ",
            GrepHeaderField::Committer => b"committer ",
            GrepHeaderField::Reflog => b"reflog ",
        }
    }
}

/// Indexes into [`GrepParams::colors`]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GrepColor {
    Context,
    Filename,
    Function,
    Lineno,
    Columnno,
    MatchContext,
    MatchSelected,
    Selected,
    Sep,
}

pub const NR_GREP_COLORS: usize = 9;

const COLOR_GREP_SLOTS: [Option<&str>; NR_GREP_COLORS] = [
    Some("context"),
    Some("filename"),
    Some("function"),
    Some("lineNumber"),
    Some("column"),
    Some("matchContext"),
    Some("matchSelected"),
    Some("selected"),
    Some("separator"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum GrepPatternType {
    #[default]
    Unspecified,
    Bre,
    Ere,
    Fixed,
    Pcre,
}

/// How to treat binary files
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum GrepBinary {
    #[default]
    Default,
    Nomatch,
    Text,
}

macro_rules! option_enum {
    ($name:ident: $first:ident $(, $rest:ident)*) => {
        /// For options that set the variable, or reset it if negated.
        impl OptInt for $name {
            const BITS: u32 = 32;
            fn to_i64(self) -> i64 {
                self as i64
            }
            fn from_i64(v: i64) -> $name {
                $(if v == $name::$rest as i64 {
                    return $name::$rest;
                })*
                $name::$first
            }
        }
    };
}
option_enum!(GrepPatternType: Unspecified, Bre, Ere, Fixed, Pcre);
option_enum!(GrepBinary: Default, Nomatch, Text);

#[derive(Clone)]
enum Matcher {
    Posix(Arc<Regex>),
    Pcre(Pcre2),
}

/// `struct grep_pat`: a pattern or an operator between patterns
#[derive(Clone)]
pub struct GrepPat {
    pub origin: Option<Vec<u8>>,
    pub no: i32,
    pub token: GrepPatToken,
    pub pattern: Vec<u8>,
    pub field: GrepHeaderField,
    /// Set by compile_regexp()
    matcher: Option<Matcher>,
    word_regexp: bool,
}

/// A pattern in one of the lists
#[derive(Clone, Copy)]
enum PatRef {
    Pattern(usize),
    Header(usize),
}

#[derive(Clone)]
enum GrepNode {
    Atom(PatRef),
    Not(Box<GrepExpr>),
    And(Box<GrepExpr>, Box<GrepExpr>),
    True,
    Or(Box<GrepExpr>, Box<GrepExpr>),
}

#[derive(Clone)]
pub struct GrepExpr {
    node: GrepNode,
    hit: bool,
}

/// `struct grep_opt`, without the parts that are bound to the main thread
#[derive(Clone)]
pub struct GrepParams {
    pub pattern_list: Vec<GrepPat>,
    pub header_list: Vec<GrepPat>,
    pub pattern_expression: Option<Box<GrepExpr>>,

    pub linenum: bool,
    pub columnnum: bool,
    pub invert: bool,
    pub ignore_case: bool,
    pub status_only: bool,
    pub name_only: bool,
    pub unmatch_name_only: bool,
    pub count: bool,
    pub word_regexp: bool,
    pub all_match: bool,
    pub no_body_match: bool,
    pub body_hit: bool,
    pub binary: GrepBinary,
    pub allow_textconv: bool,
    pub use_reflog_filter: bool,
    pub relative: bool,
    pub pathname: bool,
    pub null_following_name: bool,
    pub only_matching: bool,
    pub color: GitColorbool,
    pub max_depth: i32,
    pub funcname: bool,
    pub funcbody: bool,
    pub extended_regexp_option: bool,
    pub pattern_type_option: GrepPatternType,
    pub ignore_locale: bool,
    /// Indexed by [`GrepColor`]
    pub colors: [Vec<u8>; NR_GREP_COLORS],
    pub pre_context: u32,
    pub post_context: u32,
    pub last_shown: u32,
    pub show_hunk_mark: bool,
    pub file_break: bool,
    pub heading: bool,
    pub max_count: i32,

    /// Collects the output instead of writing it to the standard output.
    pub output: Option<Vec<u8>>,
}

/// `struct grep_opt`. The fields of [`GrepParams`] can be used directly.
#[derive(Clone)]
pub struct GrepOpt {
    /// NEEDSWORK: See if we can remove this field, because the repository
    /// should probably be per-source.
    ///
    /// This is potentially the cause of at least one bug - "git grep"
    /// using the textconv attributes from the superproject on the
    /// submodules. See the failing "git grep --textconv" tests in
    /// t7814-grep-recurse-submodules.sh for more information.
    pub repo: &'static Repository,
    pub params: GrepParams,
}

impl Deref for GrepOpt {
    type Target = GrepParams;
    fn deref(&self) -> &GrepParams {
        &self.params
    }
}

impl DerefMut for GrepOpt {
    fn deref_mut(&mut self) -> &mut GrepParams {
        &mut self.params
    }
}

impl GrepOpt {
    /// `grep_init()`
    pub fn new(repo: &'static Repository) -> GrepOpt {
        GrepOpt { repo, params: GrepParams::default() }
    }
}

impl Default for GrepParams {
    /// `GREP_OPT_INIT`
    fn default() -> GrepParams {
        let mut colors: [Vec<u8>; NR_GREP_COLORS] = Default::default();
        for (slot, color) in [
            (GrepColor::Filename, GIT_COLOR_MAGENTA),
            (GrepColor::Lineno, GIT_COLOR_GREEN),
            (GrepColor::Columnno, GIT_COLOR_GREEN),
            (GrepColor::MatchContext, GIT_COLOR_BOLD_RED),
            (GrepColor::MatchSelected, GIT_COLOR_BOLD_RED),
            (GrepColor::Sep, GIT_COLOR_CYAN),
        ] {
            colors[slot as usize] = color.to_vec();
        }
        GrepParams {
            pattern_list: Vec::new(),
            header_list: Vec::new(),
            pattern_expression: None,
            linenum: false,
            columnnum: false,
            invert: false,
            ignore_case: false,
            status_only: false,
            name_only: false,
            unmatch_name_only: false,
            count: false,
            word_regexp: false,
            all_match: false,
            no_body_match: false,
            body_hit: false,
            binary: GrepBinary::Default,
            allow_textconv: false,
            use_reflog_filter: false,
            relative: true,
            pathname: true,
            null_following_name: false,
            only_matching: false,
            color: GitColorbool::Unknown,
            max_depth: -1,
            funcname: false,
            funcbody: false,
            extended_regexp_option: false,
            pattern_type_option: GrepPatternType::Unspecified,
            ignore_locale: false,
            colors,
            pre_context: 0,
            post_context: 0,
            last_shown: 0,
            show_hunk_mark: false,
            file_break: false,
            heading: false,
            max_count: -1,
            output: None,
        }
    }
}

fn parse_pattern_type_arg(opt: &[u8], arg: &[u8]) -> GrepPatternType {
    match arg {
        b"default" => GrepPatternType::Unspecified,
        b"basic" => GrepPatternType::Bre,
        b"extended" => GrepPatternType::Ere,
        b"fixed" => GrepPatternType::Fixed,
        b"perl" => GrepPatternType::Pcre,
        _ => die!("bad {} argument: {}", b(opt), b(arg)),
    }
}

/// `list_config_color_grep_slots()`: the names below `color.grep.`
pub fn color_grep_slots() -> impl Iterator<Item = &'static str> {
    COLOR_GREP_SLOTS.into_iter().flatten().chain(["match"])
}

/// Reads the variables that `opt` has defaults for.
pub fn grep_config(var: &[u8], value: Option<&[u8]>, opt: &mut GrepParams) -> i32 {
    if userdiff_config(var, value) < 0 {
        return -1;
    }

    match var {
        b"grep.extendedregexp" => opt.extended_regexp_option = git_config_bool(var, value),
        b"grep.patterntype" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            opt.pattern_type_option = parse_pattern_type_arg(var, value);
        }
        b"grep.linenumber" => opt.linenum = git_config_bool(var, value),
        b"grep.column" => opt.columnnum = git_config_bool(var, value),
        b"grep.fullname" => opt.relative = !git_config_bool(var, value),
        b"color.grep" => opt.color = git_config_colorbool(Some(var), value, git_config_bool),
        b"color.grep.match" => {
            if grep_config(b"color.grep.matchcontext", value, opt) < 0
                || grep_config(b"color.grep.matchselected", value, opt) < 0
            {
                return -1;
            }
        }
        _ => {
            let Some(slot) = var.strip_prefix(b"color.grep.") else { return 0 };
            let Some(slot) = lookup_config(&COLOR_GREP_SLOTS, slot) else { return -1 };
            let Some(value) = value else { return config_error_nonbool(var) };
            let Some(color) = color_parse(value) else { return -1 };
            opt.colors[slot] = color;
        }
    }
    0
}

/// `do_append_grep_pat()`: patterns are split into lines.
fn do_append_grep_pat(
    list: &mut Vec<GrepPat>,
    pat: &[u8],
    origin: Option<&[u8]>,
    no: i32,
    token: GrepPatToken,
    field: GrepHeaderField,
) {
    let mut append = |pattern: &[u8]| {
        list.push(GrepPat {
            origin: origin.map(<[u8]>::to_vec),
            no,
            token,
            pattern: pattern.to_vec(),
            field,
            matcher: None,
            word_regexp: false,
        });
    };
    if token.is_atom() {
        pat.split(|&c| c == b'\n').for_each(append);
    } else {
        append(pat);
    }
}

pub fn append_header_grep_pattern(opt: &mut GrepParams, field: GrepHeaderField, pat: &[u8]) {
    if field == GrepHeaderField::Reflog {
        opt.use_reflog_filter = true;
    }
    do_append_grep_pat(&mut opt.header_list, pat, Some(b"header"), 0, GrepPatToken::PatternHead, field);
}

/// Appends a pattern. `origin` and, unless zero, the line number `no` tell where
/// it comes from.
pub fn append_grep_pattern(opt: &mut GrepParams, pat: &[u8], origin: &[u8], no: i32, t: GrepPatToken) {
    append_grep_pat(opt, pat, Some(origin), no, t);
}

/// Like [`append_grep_pattern`], for patterns which may contain NUL bytes.
pub fn append_grep_pat(opt: &mut GrepParams, pat: &[u8], origin: Option<&[u8]>, no: i32, t: GrepPatToken) {
    do_append_grep_pat(&mut opt.pattern_list, pat, origin, no, t, GrepHeaderField::Author);
}

fn compile_regexp_failed(p: &GrepPat, pattern: &[u8], error: &[u8]) -> ! {
    let mut place = Vec::new();
    let origin = p.origin.as_deref();
    if p.no != 0 {
        addf!(place, "In '{}' at {}, ", b(origin.unwrap_or(b"(null)")), p.no);
    } else if let Some(origin) = origin {
        addf!(place, "{}, ", b(origin));
    }
    die!("{}'{}': {}", b(&place), b(c_str(pattern)), b(error));
}

fn is_fixed(s: &[u8]) -> bool {
    !s.iter().any(|&c| is_regex_special(c))
}

/// `has_non_ascii()` of pretty.c: high bit set, or ISO-2022-INT
fn has_non_ascii(s: &[u8]) -> bool {
    c_str(s).iter().any(|&c| !c.is_ascii() || c == 0o33)
}

/// Settings of [`GrepParams`] that affect the compilation of all patterns
struct Compiler {
    pattern_type: GrepPatternType,
    ignore_case: bool,
    ignore_locale: bool,
    word_regexp: bool,
}

impl Compiler {
    /// Resolves the type of the patterns first, if there are any.
    fn new(opt: &mut GrepParams) -> Compiler {
        if opt.pattern_type_option == GrepPatternType::Unspecified {
            opt.pattern_type_option =
                if opt.extended_regexp_option { GrepPatternType::Ere } else { GrepPatternType::Bre };
        }
        Compiler {
            pattern_type: opt.pattern_type_option,
            ignore_case: opt.ignore_case,
            ignore_locale: opt.ignore_locale,
            word_regexp: opt.word_regexp,
        }
    }

    fn compile_pcre2(&self, p: &GrepPat, pattern: &[u8], fixed: bool) -> Matcher {
        let literal = !self.ignore_case && fixed;
        let locale_tables = !self.ignore_locale && has_non_ascii(pattern);
        let utf = !self.ignore_locale && is_utf8_locale() && !literal;
        match Pcre2::new(pattern, self.ignore_case, locale_tables, utf) {
            Ok(re) => Matcher::Pcre(re),
            Err(error) => compile_regexp_failed(p, pattern, &error),
        }
    }

    fn compile(&self, p: &GrepPat) -> Matcher {
        const NO_JIT: &[u8] = b"(*NO_JIT)";
        let pattern = &p.pattern[..];
        let fixed = self.pattern_type == GrepPatternType::Fixed;

        if self.pattern_type != GrepPatternType::Pcre && pattern.contains(&0) {
            die!("given pattern contains NULL byte (via -f <file>). This is only supported with -P under PCRE v2");
        }

        if is_fixed(pattern) || !fixed && pattern.strip_prefix(NO_JIT).is_some_and(is_fixed) {
            return self.compile_pcre2(p, pattern, true);
        }
        if fixed {
            // There is the PCRE2_LITERAL flag, but it's
            // only in PCRE v2 10.30 and later. Needing to
            // ifdef our way around that and dealing with
            // it + PCRE2_MULTILINE being an error is more
            // complex than just quoting this ourselves.
            return self.compile_pcre2(p, &[b"\\Q", pattern, b"\\E"].concat(), true);
        }
        if self.pattern_type == GrepPatternType::Pcre {
            return self.compile_pcre2(p, pattern, false);
        }

        let mut regflags = REG_NEWLINE;
        if self.ignore_case {
            regflags |= REG_ICASE;
        }
        if self.pattern_type == GrepPatternType::Ere {
            regflags |= REG_EXTENDED;
        }
        match Regex::new(pattern, regflags) {
            Ok(re) => Matcher::Posix(Arc::new(re)),
            Err(error) => compile_regexp_failed(p, pattern, error.as_bytes()),
        }
    }
}

/// `compile_regexp()` for the patterns in a list. Returns whether there is
/// anything else.
fn compile_list(opt: &mut GrepParams, list: fn(&mut GrepParams) -> &mut Vec<GrepPat>) -> bool {
    let mut extended = false;
    for i in 0..list(opt).len() {
        if !list(opt)[i].token.is_atom() {
            extended = true;
            continue;
        }
        let compiler = Compiler::new(opt);
        let p = &mut list(opt)[i];
        p.word_regexp = compiler.word_regexp;
        p.matcher = Some(compiler.compile(p));
    }
    extended
}

impl GrepExpr {
    fn new(node: GrepNode) -> Box<GrepExpr> {
        Box::new(GrepExpr { node, hit: false })
    }
}

fn grep_or_expr(left: Box<GrepExpr>, right: Box<GrepExpr>) -> Box<GrepExpr> {
    GrepExpr::new(GrepNode::Or(left, right))
}

/// The tokens of the pattern list while they are turned into an expression
struct Parser<'a> {
    list: &'a [GrepPat],
    pos: usize,
}

impl Parser<'_> {
    fn token(&self) -> Option<GrepPatToken> {
        self.list.get(self.pos).map(|p| p.token)
    }

    fn at_last(&self) -> bool {
        self.pos + 1 >= self.list.len()
    }

    fn atom(&mut self) -> Option<Box<GrepExpr>> {
        match self.token()? {
            token if token.is_atom() => {
                self.pos += 1;
                Some(GrepExpr::new(GrepNode::Atom(PatRef::Pattern(self.pos - 1))))
            }
            GrepPatToken::OpenParen => {
                self.pos += 1;
                let x = self.or();
                if self.token() != Some(GrepPatToken::CloseParen) {
                    die!("unmatched ( for expression group");
                }
                self.pos += 1;
                x
            }
            _ => None,
        }
    }

    fn not(&mut self) -> Option<Box<GrepExpr>> {
        if self.token()? != GrepPatToken::Not {
            return self.atom();
        }
        if self.at_last() {
            die!("--not not followed by pattern expression");
        }
        self.pos += 1;
        let Some(x) = self.not() else {
            die!("--not followed by non pattern expression");
        };
        Some(GrepExpr::new(GrepNode::Not(x)))
    }

    fn and(&mut self) -> Option<Box<GrepExpr>> {
        let x = self.not();
        if self.token() != Some(GrepPatToken::And) {
            return x;
        }
        let Some(x) = x else {
            die!("--and not preceded by pattern expression");
        };
        if self.at_last() {
            die!("--and not followed by pattern expression");
        }
        self.pos += 1;
        let Some(y) = self.and() else {
            die!("--and not followed by pattern expression");
        };
        Some(GrepExpr::new(GrepNode::And(x, y)))
    }

    fn or(&mut self) -> Option<Box<GrepExpr>> {
        let x = self.and()?;
        let Some(p) = self.list.get(self.pos).filter(|p| p.token != GrepPatToken::CloseParen) else {
            return Some(x);
        };
        let Some(y) = self.or() else {
            die!("not a pattern expression {}", b(c_str(&p.pattern)));
        };
        Some(grep_or_expr(x, y))
    }
}

fn prep_header_patterns(opt: &mut GrepParams) -> Option<Box<GrepExpr>> {
    if opt.header_list.is_empty() {
        return None;
    }
    if opt.header_list.iter().any(|p| p.token != GrepPatToken::PatternHead) {
        BUG!("a non-header pattern in grep header list.");
    }
    compile_list(opt, |opt| &mut opt.header_list);

    let mut header_expr = GrepExpr::new(GrepNode::True);
    for field in HEADER_FIELDS {
        let atoms = opt.header_list.iter().enumerate().filter(|(_, p)| p.field == field);
        let group = atoms
            .map(|(i, _)| GrepExpr::new(GrepNode::Atom(PatRef::Header(i))))
            .reduce(|group, h| grep_or_expr(h, group));
        if let Some(group) = group {
            header_expr = grep_or_expr(group, header_expr);
        }
    }
    Some(header_expr)
}

/// Replaces the `True` at the end of the chain `x` by `y`.
fn grep_splice_or(x: &mut GrepExpr, y: Box<GrepExpr>) {
    let GrepNode::Or(_, right) = &mut x.node else {
        BUG!("header patterns are not combined by OR");
    };
    if matches!(right.node, GrepNode::True) {
        *right = y;
    } else {
        grep_splice_or(right, y);
    }
}

pub fn compile_grep_patterns(opt: &mut GrepParams) {
    let header_expr = prep_header_patterns(opt);
    let extended = compile_list(opt, |opt| &mut opt.pattern_list);

    if !(extended || opt.all_match || opt.no_body_match || header_expr.is_some()) {
        return;
    }

    let mut parser = Parser { list: &opt.pattern_list, pos: 0 };
    let mut expression = parser.or();
    if let Some(p) = parser.list.get(parser.pos) {
        die!("incomplete pattern expression group: {}", b(c_str(&p.pattern)));
    }

    if opt.no_body_match {
        expression = expression.map(|x| GrepExpr::new(GrepNode::Not(x)));
    }

    let Some(mut header_expr) = header_expr else {
        opt.pattern_expression = expression;
        return;
    };

    opt.pattern_expression = Some(match expression {
        None => header_expr,
        Some(x) if opt.all_match => {
            grep_splice_or(&mut header_expr, x);
            header_expr
        }
        Some(x) => grep_or_expr(x, header_expr),
    });
    opt.all_match = true;
}

/// `free_grep_patterns()`
pub fn free_grep_patterns(opt: &mut GrepParams) {
    opt.pattern_list.clear();
    opt.header_list.clear();
    opt.pattern_expression = None;
}

fn word_char(ch: u8) -> bool {
    isalnum(ch) || ch == b'_'
}

/// `patmatch()`: fails if the C library cannot search in the line.
fn patmatch(p: &GrepPat, line: &[u8], eflags: i32) -> Result<Option<RegMatch>, i32> {
    match &p.matcher {
        Some(Matcher::Pcre(re)) => Ok(re.exec(line, eflags & REG_NOTBOL != 0)),
        Some(Matcher::Posix(re)) => {
            let mut pmatch = [None];
            re.try_exec_buf(line, &mut pmatch, eflags).map(|_| pmatch[0])
        }
        // An operator in the list of an expression without any pattern.
        None => Err(libc::REG_BADPAT),
    }
}

fn strip_timestamp(line: &[u8]) -> &[u8] {
    // The first byte cannot end the name.
    match line.iter().rposition(|&c| c == b'>') {
        Some(end) if end > 0 => &line[..=end],
        _ => line,
    }
}

fn headerless_match_one_pattern(p: &GrepPat, line: &[u8], ctx: GrepContext, mut eflags: i32) -> Option<RegMatch> {
    if p.token != GrepPatToken::Pattern && (p.token == GrepPatToken::PatternHead) != (ctx == GrepContext::Head) {
        return None;
    }

    let mut start = 0;
    loop {
        let rest = &line[start..];
        let m = patmatch(p, rest, eflags).ok().flatten()?;
        if !p.word_regexp {
            return Some(RegMatch { start: start + m.start, end: start + m.end });
        }
        if rest.len() < m.start || rest.len() < m.end {
            die!("regexp returned nonsense");
        }

        // Match beginning must be either beginning of the
        // line, or at word boundary (i.e. the last char must
        // not be a word char).  Similarly, match end must be
        // either end of the line, or at word boundary
        // (i.e. the next char must not be a word char).
        //
        // Words consist of at least one character.
        if (m.start == 0 || !word_char(rest[m.start - 1]))
            && (m.end == rest.len() || !word_char(rest[m.end]))
            && m.start != m.end
        {
            return Some(RegMatch { start: start + m.start, end: start + m.end });
        }

        // There could be more than one match on the
        // line, and the first match might not be
        // strict word match.  But later ones could be!
        // Forward to the next possible start, i.e. the
        // next position following a non-word char.
        start += m.start + 1;
        while start < line.len() && word_char(line[start - 1]) {
            start += 1;
        }
        eflags |= REG_NOTBOL;
        if start >= line.len() {
            return None;
        }
    }
}

/// The offsets of a match in a header are relative to the end of the field name.
fn match_one_pattern(p: &GrepPat, mut line: &[u8], ctx: GrepContext) -> Option<RegMatch> {
    if p.token == GrepPatToken::PatternHead {
        line = line.strip_prefix(p.field.prefix())?;
        if p.field != GrepHeaderField::Reflog {
            line = strip_timestamp(line);
        }
    }
    headerless_match_one_pattern(p, line, ctx, 0)
}

/// Evaluates an expression for a line
struct Evaluator<'a> {
    patterns: &'a [GrepPat],
    headers: &'a [GrepPat],
    columnnum: bool,
    body_hit: bool,
    line: &'a [u8],
    ctx: GrepContext,
}

/// The earliest match in the line, if there is one
type Column = Option<usize>;

fn update_column(col: &mut Column, m: RegMatch) {
    if col.is_none_or(|col| m.start < col) {
        *col = Some(m.start);
    }
}

impl Evaluator<'_> {
    fn eval(&mut self, x: &mut GrepExpr, col: &mut Column, icol: &mut Column, collect_hits: bool) -> bool {
        let h = match &mut x.node {
            GrepNode::True => true,
            GrepNode::Atom(atom) => {
                let p = match *atom {
                    PatRef::Pattern(i) => &self.patterns[i],
                    PatRef::Header(i) => &self.headers[i],
                };
                let m = match_one_pattern(p, self.line, self.ctx);
                if let Some(m) = m {
                    update_column(col, m);
                }
                if p.token == GrepPatToken::PatternBody {
                    self.body_hit |= m.is_some();
                }
                m.is_some()
            }
            // Upon visiting a NOT, col and icol become swapped.
            GrepNode::Not(x) => !self.eval(x, icol, col, false),
            GrepNode::And(left, right) => {
                let h = self.eval(left, col, icol, false);
                // Don't short-circuit AND when given --column, since a
                // NOT earlier in the tree may turn this into an OR. In
                // this case, see the below comment.
                if h || self.columnnum { h & self.eval(right, col, icol, false) } else { h }
            }
            GrepNode::Or(left, right) => {
                if !(collect_hits || self.columnnum) {
                    // Don't short-circuit OR when given --column (or
                    // collecting hits) to ensure we don't skip a later
                    // child that would produce an earlier match.
                    return self.eval(left, col, icol, false) || self.eval(right, col, icol, false);
                }
                let h = self.eval(left, col, icol, false);
                if collect_hits {
                    left.hit |= h;
                }
                h | self.eval(right, col, icol, collect_hits)
            }
        };
        if collect_hits {
            x.hit |= h;
        }
        h
    }
}

fn match_line(
    opt: &mut GrepParams,
    line: &[u8],
    col: &mut Column,
    icol: &mut Column,
    ctx: GrepContext,
    collect_hits: bool,
) -> bool {
    if let Some(x) = &mut opt.pattern_expression {
        let mut evaluator = Evaluator {
            patterns: &opt.pattern_list,
            headers: &opt.header_list,
            columnnum: opt.columnnum,
            body_hit: opt.body_hit,
            line,
            ctx,
        };
        let hit = evaluator.eval(x, col, icol, collect_hits);
        opt.body_hit = evaluator.body_hit;
        return hit;
    }

    // we do not call with collect_hits without being extended
    let mut hit = false;
    for p in &opt.pattern_list {
        if let Some(m) = match_one_pattern(p, line, ctx) {
            hit = true;
            if !opt.columnnum {
                // Without --column, any single match on a line
                // is enough to know that it needs to be
                // printed. With --column, scan _all_ patterns
                // to find the earliest.
                break;
            }
            update_column(col, m);
        }
    }
    hit
}

/// Finds the first and longest match in a line, which is a header without the
/// name of its field, or a line of the body.
///
/// `field` is only used to filter header patterns (where appropriate).
pub fn grep_next_match(
    opt: &GrepParams,
    line: &[u8],
    ctx: GrepContext,
    field: Option<GrepHeaderField>,
    eflags: i32,
) -> Option<RegMatch> {
    if line.is_empty() {
        return None;
    }
    let list = if ctx == GrepContext::Head { &opt.header_list } else { &opt.pattern_list };
    let mut best: Option<RegMatch> = None;
    for p in list.iter().filter(|p| p.token.is_atom()) {
        if p.token == GrepPatToken::PatternHead && field.is_some_and(|field| p.field != field) {
            continue;
        }
        if let Some(m) = headerless_match_one_pattern(p, line, ctx, eflags)
            && best.is_none_or(|best| m.start < best.start || m.start == best.start && m.end >= best.end)
        {
            best = Some(m);
        }
    }
    best
}

impl GrepParams {
    /// Calls `opt->output()` for each part.
    fn write_all(output: &mut Option<Vec<u8>>, parts: &[&[u8]]) {
        match output {
            Some(out) => parts.iter().for_each(|part| out.extend_from_slice(part)),
            None => {
                let mut out = crate::stdio::stdout();
                parts.iter().for_each(|part| out.write(part));
            }
        }
    }

    fn write(&mut self, data: &[u8]) {
        GrepParams::write_all(&mut self.output, &[data]);
    }

    fn output_color(&mut self, data: &[u8], color: Option<GrepColor>) {
        match color.map(|color| &self.colors[color as usize]).filter(|color| !color.is_empty()) {
            Some(color) if want_color(self.color) => {
                GrepParams::write_all(&mut self.output, &[color, data, GIT_COLOR_RESET]);
            }
            _ => self.write(data),
        }
    }

    fn output_sep(&mut self, sign: u8) {
        if self.null_following_name {
            self.write(b"\0");
        } else {
            self.output_color(&[sign], Some(GrepColor::Sep));
        }
    }

    fn show_name(&mut self, name: &[u8]) {
        self.output_color(name, Some(GrepColor::Filename));
        self.write(if self.null_following_name { b"\0" } else { b"\n" });
    }

    /// `cno` is the 1-indexed offset from the start of a non-context
    /// line to its first match. Otherwise, it is 0 indicating that we are
    /// being called with a context line.
    fn show_line_header(&mut self, name: &[u8], lno: u32, cno: usize, sign: u8) {
        if self.heading && self.last_shown == 0 {
            self.output_color(name, Some(GrepColor::Filename));
            self.write(b"\n");
        }
        self.last_shown = lno;

        if !self.heading && self.pathname {
            self.output_color(name, Some(GrepColor::Filename));
            self.output_sep(sign);
        }
        if self.linenum {
            self.output_color((lno as i32).to_string().as_bytes(), Some(GrepColor::Lineno));
            self.output_sep(sign);
        }
        if self.columnnum && cno != 0 {
            self.output_color(cno.to_string().as_bytes(), Some(GrepColor::Columnno));
            self.output_sep(sign);
        }
    }

    fn show_line(&mut self, line: &[u8], name: &[u8], lno: u32, cno: usize, sign: u8) {
        if self.file_break && self.last_shown == 0 {
            if self.show_hunk_mark {
                self.write(b"\n");
            }
        } else if self.pre_context != 0 || self.post_context != 0 || self.funcbody {
            let gap = if self.last_shown == 0 { self.show_hunk_mark } else { lno > self.last_shown.wrapping_add(1) };
            if gap {
                self.output_color(b"--", Some(GrepColor::Sep));
                self.write(b"\n");
            }
        }
        if !self.only_matching {
            // In case the line we're being called with contains more than
            // one match, leave printing each header to the loop below.
            self.show_line_header(name, lno, cno, sign);
        }
        let mut match_color = None;
        let mut line_color = None;
        let mut pos = 0;
        let colored = want_color(self.color);
        if colored || self.only_matching {
            if colored {
                match_color = Some(if sign == b':' { GrepColor::MatchSelected } else { GrepColor::MatchContext });
                line_color = match sign {
                    b':' => Some(GrepColor::Selected),
                    b'-' => Some(GrepColor::Context),
                    b'=' => Some(GrepColor::Function),
                    _ => None,
                };
            }
            let mut eflags = 0;
            while let Some(m) = grep_next_match(self, &line[pos..], GrepContext::Body, None, eflags) {
                if m.start == m.end {
                    break;
                }
                let (start, end) = (pos + m.start, pos + m.end);
                if self.only_matching {
                    self.show_line_header(name, lno, start + 1, sign);
                } else {
                    self.output_color(&line[pos..start], line_color);
                }
                self.output_color(&line[start..end], match_color);
                if self.only_matching {
                    self.write(b"\n");
                }
                pos = end;
                eflags = REG_NOTBOL;
            }
        }
        if !self.only_matching {
            self.output_color(&line[pos..], line_color);
            self.write(b"\n");
        }
    }
}

/// Where a source comes from
enum GrepSourceType {
    Oid(ObjectId),
    File(Vec<u8>),
    Buf,
}

/// The properties of a [`UserdiffDriver`] that matter here
struct Driver {
    binary: i32,
    funcname: UserdiffFuncname,
}

/// The object database for a worker thread
struct WorkerOdb(&'static Odb);
// SAFETY: a worker only reads objects with it. While there are workers,
// `enable_obj_read_lock()` is in force, so that this uses the database only with
// the global lock held; the main thread takes the same lock for all it does with
// the database. What else reading looks at, the settings and the replacements,
// was filled in by `GrepSource::prepare()` before the worker got the source, and
// sources of repositories that may have to fetch objects do not get here.
unsafe impl Send for WorkerOdb {}

/// `struct grep_source`
pub struct GrepSource<'a> {
    pub name: Option<Vec<u8>>,
    ty: GrepSourceType,
    buf: Option<Cow<'a, [u8]>>,
    /// for attribute lookups
    path: Option<Vec<u8>>,
    driver: Option<Driver>,
    /// Whether `buf` is the text that textconv made.
    converted: bool,
    /// Whether a worker thread may search in the source.
    prepared: bool,
    /// Where such a worker reads the object from
    odb: Option<WorkerOdb>,
}

impl<'a> GrepSource<'a> {
    fn new(ty: GrepSourceType, name: Option<&[u8]>, path: Option<&[u8]>) -> GrepSource<'a> {
        GrepSource {
            name: name.map(<[u8]>::to_vec),
            ty,
            buf: None,
            path: path.map(<[u8]>::to_vec),
            driver: None,
            converted: false,
            prepared: false,
            odb: None,
        }
    }

    /// `grep_source_init_file()`
    pub fn file(name: &[u8], path: &[u8]) -> GrepSource<'a> {
        GrepSource::new(GrepSourceType::File(path.to_vec()), Some(name), Some(path))
    }

    /// `grep_source_init_oid()`. The object is read from [`GrepOpt::repo`].
    pub fn oid(name: &[u8], path: Option<&[u8]>, oid: &ObjectId) -> GrepSource<'a> {
        GrepSource::new(GrepSourceType::Oid(*oid), Some(name), path)
    }

    /// `grep_source_init_buf()`
    fn buffer(buf: &'a [u8]) -> GrepSource<'a> {
        GrepSource { buf: Some(Cow::Borrowed(buf)), ..GrepSource::new(GrepSourceType::Buf, None, None) }
    }

    fn name(&self) -> &[u8] {
        self.name.as_deref().unwrap_or_default()
    }

    /// `grep_source_load()`: returns false if there is nothing to search.
    fn load(&mut self, repo: Option<&'static Repository>) -> bool {
        if self.buf.is_some() {
            return true;
        }
        let buf = match &self.ty {
            GrepSourceType::File(filename) => load_file(filename),
            GrepSourceType::Oid(oid) => {
                let odb = match (repo, &self.odb) {
                    (Some(repo), _) => repo.objects(),
                    (None, Some(odb)) => odb.0,
                    // The object has been tried before.
                    (None, None) => return false,
                };
                let object = odb.read_object(oid);
                if object.is_none() {
                    error!("'{}': unable to read {}", b(self.name()), oid);
                }
                object.map(|(_, data)| data)
            }
            GrepSourceType::Buf => None,
        };
        self.buf = buf.map(Cow::Owned);
        self.buf.is_some()
    }

    fn find_driver(&self, repo: Option<&'static Repository>) -> Rc<UserdiffDriver> {
        let by_path = match (&self.path, repo) {
            (Some(path), Some(repo)) => userdiff_find_by_path(Some(&repo.index()), path),
            (Some(_), None) => BUG!("attributes of '{}' not prepared", b(self.name())),
            (None, _) => None,
        };
        by_path
            .or_else(|| userdiff_find_by_name(b"default"))
            .unwrap_or_else(|| BUG!("the default driver does not exist"))
    }

    fn set_driver(&mut self, driver: &UserdiffDriver) -> &Driver {
        self.driver.insert(Driver { binary: driver.binary, funcname: driver.funcname.clone() })
    }

    /// `grep_source_load_driver()`
    fn load_driver(&mut self, repo: Option<&'static Repository>) -> &Driver {
        if self.driver.is_none() {
            let driver = self.find_driver(repo);
            self.set_driver(&driver);
        }
        self.driver.as_ref().unwrap_or_else(|| BUG!("driver not set"))
    }

    fn is_binary(&mut self, repo: Option<&'static Repository>) -> bool {
        match self.load_driver(repo).binary {
            -1 => self.load(repo) && self.buf.as_deref().is_some_and(buffer_is_binary),
            binary => binary != 0,
        }
    }

    /// Installs the text that a textconv filter makes from the source, if there
    /// is a filter for it.
    fn convert(&mut self, repo: &'static Repository) {
        let driver = self.find_driver(Some(repo));
        self.set_driver(&driver);
        // This might set up the cache of the filter from the object database.
        obj_read_lock();
        let textconv = userdiff_get_textconv(repo, &driver);
        obj_read_unlock();
        let Some(textconv) = textconv else { return };

        // The textconv interface is intimately tied to diff_filespecs, so we
        // have to pretend to be one. If we could unify the grep_source
        // and diff_filespec structs, this mess could just go away.
        let df = DiffFilespec::new(self.path.clone().unwrap_or_default());
        match &self.ty {
            GrepSourceType::Oid(oid) => df.fill(oid, true, 0o100644),
            GrepSourceType::File(_) => df.fill(&repo.null_oid(), false, 0o100644),
            GrepSourceType::Buf => BUG!("attempt to textconv something without a path?"),
        }
        // fill_textconv() writes to the object database and might do more that
        // must not happen while another thread reads objects.
        obj_read_lock();
        let text = fill_textconv(repo, Some(&textconv), &df);
        obj_read_unlock();
        self.buf = Some(Cow::Owned(match Rc::try_unwrap(text) {
            Ok(FileData::Owned(text)) => text,
            Ok(text) => text.to_vec(),
            Err(text) => text.to_vec(),
        }));
        self.converted = true;
    }

    /// Does everything that needs more of a repository than reading the object,
    /// so that a worker thread can search in the source.
    pub fn prepare(&mut self, opt: &GrepOpt) {
        let repo = Some(opt.repo);
        if opt.allow_textconv {
            self.convert(opt.repo);
        }
        if opt.binary != GrepBinary::Text || opt.funcname || opt.funcbody {
            self.load_driver(repo);
        }
        if matches!(self.ty, GrepSourceType::Oid(_)) && !self.converted {
            if !repo_has_promisor_remote(opt.repo) {
                obj_read_lock();
                if replace_refs_enabled(opt.repo) {
                    prepare_replace_object(opt.repo);
                }
                obj_read_unlock();
                self.odb = Some(WorkerOdb(opt.repo.objects()));
                self.prepared = true;
                return;
            }
            // Fetching a missing object uses much of the main thread's state, and
            // no other thread could read objects in the meantime.
            // Like the search, which reports an unreadable object twice.
            let binary = opt.binary != GrepBinary::Text && self.is_binary(repo);
            if !(binary && opt.binary == GrepBinary::Nomatch) {
                self.load(repo);
            }
        }
        self.prepared = true;
    }
}

/// `grep_source_load_file()`
fn load_file(filename: &[u8]) -> Option<Vec<u8>> {
    let failed = || {
        if errno() != libc::ENOENT {
            error_errno!("failed to stat '{}'", b(filename));
        }
        None
    };
    let Some(st) = lstat(filename) else { return failed() };
    if !s_isreg(st.st_mode) {
        return None;
    }
    let fd = open(filename, libc::O_RDONLY, 0);
    if fd < 0 {
        return failed();
    }
    let mut data = vec![0; st.st_size as usize];
    let read = read_in_full(fd, &mut data);
    if read != data.len() as isize {
        if read >= 0 {
            set_errno(libc::EIO);
        }
        error_errno!("'{}': short read", b(filename));
        close(fd);
        return None;
    }
    close(fd);
    Some(data)
}

/// How to recognize lines with function names
enum FuncnameFinder {
    /// The driver has not been looked at.
    Unknown,
    Driver(XdEmitConf<'static>),
    Default,
}

/// The state while searching in a source
struct Search<'s, 'a> {
    repo: Option<&'static Repository>,
    gs: &'s mut GrepSource<'a>,
    finder: FuncnameFinder,
}

fn is_empty_line(line: &[u8]) -> bool {
    line.iter().all(|&c| isspace(c))
}

/// The end of the line that starts at `bol`, without its terminator
fn end_of_line(buf: &[u8], bol: usize) -> usize {
    memchr(b'\n', &buf[bol..]).map_or(buf.len(), |len| bol + len)
}

/// The start of the line that ends before `eol`
fn start_of_line(buf: &[u8], eol: usize) -> usize {
    buf[..eol].iter().rposition(|&c| c == b'\n').map_or(0, |nl| nl + 1)
}

fn should_lookahead(opt: &GrepParams) -> bool {
    // punt for too complex stuff, and for "header only" and stuff
    opt.pattern_expression.is_none() && !opt.invert && opt.pattern_list.iter().all(|p| p.token == GrepPatToken::Pattern)
}

enum LookAhead {
    /// The start of the next line with a possible hit and its number
    Line(usize, u32),
    NoHit,
    /// The rest cannot be searched as a whole.
    Failed,
}

fn look_ahead(opt: &GrepParams, buf: &[u8], bol: usize, lno: u32) -> LookAhead {
    let mut earliest = None;
    for p in &opt.pattern_list {
        match patmatch(p, &buf[bol..], 0) {
            Err(_) => return LookAhead::Failed,
            Ok(None) => {}
            Ok(Some(m)) => update_column(&mut earliest, m),
        }
    }
    let Some(earliest) = earliest else { return LookAhead::NoHit };
    // find the beginning of the line
    let skipped = &buf[bol..bol + earliest];
    let skipped = &skipped[..start_of_line(skipped, skipped.len())];
    let lines = skipped.iter().filter(|&&c| c == b'\n').count() as u32;
    LookAhead::Line(bol + skipped.len(), lno.wrapping_add(lines))
}

impl Search<'_, '_> {
    fn buf(&self) -> &[u8] {
        self.gs.buf.as_deref().unwrap_or_default()
    }

    fn match_funcname(&mut self, bol: usize, eol: usize) -> bool {
        if matches!(self.finder, FuncnameFinder::Unknown) {
            let funcname = &self.gs.load_driver(self.repo).funcname;
            self.finder = match &funcname.pattern {
                Some(pattern) => {
                    let mut xecfg = XdEmitConf::default();
                    xdiff_set_find_func(&mut xecfg, pattern, funcname.cflags);
                    FuncnameFinder::Driver(xecfg)
                }
                None => FuncnameFinder::Default,
            };
        }

        let line = &self.buf()[bol..eol];
        if let FuncnameFinder::Driver(xecfg) = &self.finder {
            return xecfg.find_func.as_ref().is_some_and(|find_func| find_func(line, &mut [0]).is_some());
        }
        line.first().is_some_and(|&c| isalpha(c) || c == b'_' || c == b'$')
    }

    fn show_line(&self, opt: &mut GrepParams, bol: usize, eol: usize, lno: u32, cno: usize, sign: u8) {
        opt.show_line(&self.buf()[bol..eol], self.gs.name(), lno, cno, sign);
    }

    fn show_funcname_line(&mut self, opt: &mut GrepParams, mut bol: usize, mut lno: u32) {
        while bol > 0 {
            let eol = bol - 1;
            bol = start_of_line(self.buf(), eol);
            lno = lno.wrapping_sub(1);

            if lno <= opt.last_shown {
                break;
            }

            if self.match_funcname(bol, eol) {
                self.show_line(opt, bol, eol, lno, 0, b'=');
                break;
            }
        }
    }

    fn show_pre_context(&mut self, opt: &mut GrepParams, mut bol: usize, end: usize, lno: u32) {
        let mut cur = lno;
        let mut from = 1;
        let mut funcname_lno = 0;
        let mut funcname_needed = opt.funcname;
        let mut comment_needed = false;

        if opt.pre_context < lno {
            from = lno - opt.pre_context;
        }
        if from <= opt.last_shown {
            from = opt.last_shown + 1;
        }
        let orig_from = from;
        if opt.funcbody {
            if self.match_funcname(bol, end) {
                comment_needed = true;
            } else {
                funcname_needed = true;
            }
            from = opt.last_shown + 1;
        }

        // Rewind.
        while bol > 0 && cur > from {
            let next_bol = bol;
            let eol = bol - 1;
            bol = start_of_line(self.buf(), eol);
            cur -= 1;
            if comment_needed && (is_empty_line(&self.buf()[bol..eol]) || self.match_funcname(bol, eol)) {
                comment_needed = false;
                from = orig_from;
                if cur < from {
                    cur += 1;
                    bol = next_bol;
                    break;
                }
            }
            if funcname_needed && self.match_funcname(bol, eol) {
                funcname_lno = cur;
                funcname_needed = false;
                if opt.funcbody {
                    comment_needed = true;
                } else {
                    from = orig_from;
                }
            }
        }

        // We need to look even further back to find a function signature.
        if opt.funcname && funcname_needed {
            self.show_funcname_line(opt, bol, cur);
        }

        // Back forward.
        while cur < lno {
            let sign = if cur == funcname_lno { b'=' } else { b'-' };
            let eol = end_of_line(self.buf(), bol);
            self.show_line(opt, bol, eol, cur, 0, sign);
            bol = eol + 1;
            cur += 1;
        }
    }
}

fn grep_source_1(
    opt: &mut GrepParams,
    repo: Option<&'static Repository>,
    gs: &mut GrepSource<'_>,
    collect_hits: bool,
) -> bool {
    if !opt.status_only && gs.name.is_none() {
        BUG!("grep call which could print a name requires grep_source.name be non-NULL");
    }

    if opt.pre_context != 0 || opt.post_context != 0 || opt.file_break || opt.funcbody {
        // Show hunk marks, except for the first file.
        //
        // If we're using threads then we can't easily identify
        // the first file.  Always put hunk marks in that case
        // and skip the very first one later in work_done().
        if opt.last_shown != 0 || opt.output.is_some() {
            opt.show_hunk_mark = true;
        }
    }
    opt.last_shown = 0;

    if opt.allow_textconv && !gs.converted && !gs.prepared {
        let Some(repo) = repo else { BUG!("textconv without a repository") };
        gs.convert(repo);
    }

    // We know the result of a textconv is text, so we only have to care
    // about binary handling if we are not using it.
    let mut binary_match_only = false;
    if !gs.converted {
        match opt.binary {
            GrepBinary::Default => binary_match_only = gs.is_binary(repo),
            GrepBinary::Nomatch if gs.is_binary(repo) => return false, // Assume unmatch
            GrepBinary::Nomatch | GrepBinary::Text => {}
        }
    }

    let mut try_lookahead = should_lookahead(opt);

    if !gs.load(repo) {
        return false;
    }

    let mut search = Search { repo, gs, finder: FuncnameFinder::Unknown };
    let size = search.buf().len();
    let mut lno = 1u32;
    let mut last_hit = 0u32;
    let mut count = 0u32;
    let mut show_function = false;
    let mut peek_bol = None;
    let mut ctx = GrepContext::Head;
    let mut bol = 0;
    while bol < size {
        // look_ahead() skips quickly to the line that possibly
        // has the next hit; don't call it if we need to do
        // something more than just skipping the current line
        // in response to an unmatch for the current line.  E.g.
        // inside a post-context window, we will show the current
        // line as a context around the previous hit when it
        // doesn't hit.
        let in_context = |lno: u32| last_hit != 0 && lno <= last_hit.wrapping_add(opt.post_context);
        if try_lookahead && !(last_hit != 0 && show_function || in_context(lno)) {
            match look_ahead(opt, search.buf(), bol, lno) {
                LookAhead::Failed => try_lookahead = false,
                LookAhead::NoHit => break,
                LookAhead::Line(start, no) => (bol, lno) = (start, no),
            }
        }
        let in_context = in_context(lno);
        let eol = end_of_line(search.buf(), bol);

        if ctx == GrepContext::Head && eol == bol {
            ctx = GrepContext::Body;
        }

        let (mut col, mut icol) = (None, None);
        let mut hit = match_line(opt, &search.buf()[bol..eol], &mut col, &mut icol, ctx, collect_hits);

        'line: {
            if collect_hits {
                break 'line;
            }

            // "grep -v -e foo -e bla" should list lines
            // that do not have either, so inversion should
            // be done outside.
            if opt.invert {
                hit = !hit;
            }
            if opt.unmatch_name_only {
                if hit {
                    return false;
                }
                break 'line;
            }
            if hit && (opt.max_count < 0 || count < opt.max_count as u32) {
                count += 1;
                if opt.status_only {
                    return true;
                }
                if opt.name_only {
                    opt.show_name(search.gs.name());
                    return true;
                }
                if opt.count {
                    break 'line;
                }
                if binary_match_only {
                    opt.write(b"Binary file ");
                    opt.output_color(search.gs.name(), Some(GrepColor::Filename));
                    opt.write(b" matches\n");
                    return true;
                }
                // Hit at this line.  If we haven't shown the
                // pre-context lines, we would need to show them.
                if opt.pre_context != 0 || opt.funcbody {
                    search.show_pre_context(opt, bol, eol, lno);
                } else if opt.funcname {
                    search.show_funcname_line(opt, bol, lno);
                }
                // Without a match on the line, we are inverted and
                // being asked to show all lines that _don't_
                // match a given expression. Therefore, suggest that
                // the whole line matches.
                let cno = if opt.invert { icol } else { col }.unwrap_or(0);
                search.show_line(opt, bol, eol, lno, cno + 1, b':');
                last_hit = lno;
                if opt.funcbody {
                    show_function = true;
                }
                break 'line;
            }
            if show_function && peek_bol.is_none_or(|peek_bol| peek_bol < bol) {
                // Trailing empty lines are not interesting.
                // Peek past them to see if they belong to the
                // body of the current function.
                let (mut start, mut end) = (bol, eol);
                while start < size && is_empty_line(&search.buf()[start..end]) {
                    start = end + 1;
                    end = if start < size { end_of_line(search.buf(), start) } else { start };
                }
                peek_bol = Some(start);

                if start >= size || search.match_funcname(start, end) {
                    show_function = false;
                }
            }
            if show_function || in_context {
                // If the last hit is within the post context,
                // we need to show this line.
                search.show_line(opt, bol, eol, lno, col.map_or(0, |col| col + 1), b'-');
            }
        }

        bol = eol + 1;
        lno = lno.wrapping_add(1);
    }

    if collect_hits {
        return false;
    }

    if opt.status_only {
        return opt.unmatch_name_only;
    }
    let name = search.gs.name();
    if opt.unmatch_name_only {
        // We did not see any hit, so we want to show this
        opt.show_name(name);
        return true;
    }

    // NEEDSWORK:
    // The real "grep -c foo *.c" gives many "bar.c:0" lines,
    // which feels mostly useless but sometimes useful.  Maybe
    // make it another option?  For now suppress them.
    if opt.count && count != 0 {
        if opt.pathname {
            opt.output_color(name, Some(GrepColor::Filename));
            opt.output_sep(b':');
        }
        opt.write(format!("{count}\n").as_bytes());
        return true;
    }
    last_hit != 0
}

/// All-hit markers are meaningful only at the very top level
/// OR node.
fn clr_hit_marker(x: &mut GrepExpr) {
    x.hit = false;
    if let GrepNode::Or(left, right) = &mut x.node {
        left.hit = false;
        clr_hit_marker(right);
    }
}

/// Top level nodes have hit markers.  See if they all are hits
fn chk_hit_marker(x: &GrepExpr) -> bool {
    match &x.node {
        GrepNode::Or(left, right) => left.hit && chk_hit_marker(right),
        _ => x.hit,
    }
}

fn grep_source_passes(opt: &mut GrepParams, repo: Option<&'static Repository>, gs: &mut GrepSource<'_>) -> bool {
    // we do not have to do the two-pass grep when we do not check
    // buffer-wide "all-match".
    if !opt.all_match && !opt.no_body_match {
        return grep_source_1(opt, repo, gs, false);
    }

    // Otherwise the toplevel "or" terms hit a bit differently.
    // We first clear hit markers from them.
    if let Some(x) = &mut opt.pattern_expression {
        clr_hit_marker(x);
    }
    opt.body_hit = false;
    grep_source_1(opt, repo, gs, true);

    if opt.all_match && !opt.pattern_expression.as_deref().is_some_and(chk_hit_marker) {
        return false;
    }
    if opt.no_body_match && opt.body_hit {
        return false;
    }

    grep_source_1(opt, repo, gs, false)
}

/// Shows the matches in a source, and returns whether there are any.
pub fn grep_source(opt: &mut GrepOpt, gs: &mut GrepSource<'_>) -> bool {
    let repo = opt.repo;
    grep_source_passes(&mut opt.params, Some(repo), gs)
}

/// [`grep_source`] for threads other than the main one, after
/// [`GrepSource::prepare`].
pub fn grep_prepared_source(opt: &mut GrepParams, gs: &mut GrepSource<'_>) -> bool {
    if !gs.prepared {
        BUG!("source '{}' not prepared", b(gs.name()));
    }
    grep_source_passes(opt, None, gs)
}

/// Searches in a buffer; [`GrepParams::status_only`] must be set.
pub fn grep_buffer(opt: &mut GrepOpt, buf: &[u8]) -> bool {
    grep_source(opt, &mut GrepSource::buffer(buf))
}
