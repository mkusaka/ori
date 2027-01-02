use fori_core::{Error, Result};
use memchr::memmem::Finder;
use regex::bytes::{Regex, RegexBuilder};
use std::ops::Range;

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Syntax {
    #[default]
    Basic,
    Extended,
    Fixed,
    Perl,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Settings {
    pub syntax: Syntax,
    pub word: bool,
    pub fold: bool,
    pub utf: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Origin<'a> {
    Command,
    Header,
    Option,
    File(&'a [u8], usize),
}

impl Origin<'_> {
    pub(crate) fn compile(self, bytes: &[u8], settings: Settings) -> Result<Pattern> {
        Pattern::compile(bytes, settings).map_err(|err| {
            let fori_core::Reason::Invalid(detail) = err.reason() else { return err };
            if !matches!(settings.syntax, Syntax::Basic | Syntax::Extended) || bytes.contains(&0) {
                return err;
            }
            // Diagnostic layout from Git grep.c:compile_regexp_failed.
            let pattern = String::from_utf8_lossy(bytes);
            let source = match self {
                Self::Command => "command line",
                Self::Header => "header",
                Self::Option => "-e option",
                Self::File(path, n) => &format!("In '{}' at {n}", String::from_utf8_lossy(path)),
            };
            Error::invalid(format!("{source}, '{pattern}': {detail}"))
        })
    }
}

pub(crate) struct Pattern {
    engine: Engine,
    word: bool,
    input: Input,
}

enum Input {
    Bytes,
    Ascii,
    Utf8,
}

enum Engine {
    Literal(Box<Finder<'static>>),
    Posix(Vec<Branch>),
    #[cfg(not(feature = "pcre2"))]
    Double {
        utf: bool,
    },
    #[cfg(feature = "pcre2")]
    Perl(pcre2::bytes::Regex),
}

struct Branch {
    required: Option<Finder<'static>>,
    re: Regex,
}

fn word(byte: &u8) -> bool {
    *byte == b'_' || byte.is_ascii_alphanumeric()
}

pub(crate) fn fixed(s: &[u8]) -> bool {
    !s.iter().any(|b| b".*+?()[]{}\\^$|".contains(b))
}

impl Pattern {
    pub(crate) fn compile(bytes: &[u8], settings: Settings) -> Result<Self> {
        // Git recognizes this PCRE2 directive even on the literal fast path, except with -F.
        let bytes = match settings.syntax {
            Syntax::Basic | Syntax::Extended => bytes.strip_prefix(b"(*NO_JIT)").filter(|s| fixed(s)).unwrap_or(bytes),
            _ => bytes,
        };
        let literal = settings.syntax == Syntax::Fixed || fixed(bytes);
        if bytes.contains(&0) && settings.syntax != Syntax::Perl {
            // Diagnostic from Git grep.c:compile_regexp.
            return Err(Error::invalid(
                "given pattern contains NULL byte (via -f <file>). This is only supported with -P under PCRE v2",
            ));
        }
        let mut input = Input::Bytes;
        let engine = if settings.syntax == Syntax::Perl {
            #[cfg(not(feature = "pcre2"))]
            let settings = {
                // Unicode case folding and dot are available; the reduced class
                // tables below are valid only on ASCII input.
                if bytes
                    .windows(2)
                    .any(|s| s == b"\\p" || settings.utf && matches!(s, [b'\\', c] if b"dDwW".contains(c)))
                {
                    input = Input::Ascii;
                }
                Settings { utf: settings.utf && matches!(input, Input::Bytes), ..settings }
            };
            perl(bytes, settings)?
        } else if literal && !settings.fold {
            Engine::Literal(Box::new(Finder::new(bytes).into_owned()))
        } else {
            let text = std::str::from_utf8(bytes).map_err(|_| Error::unsupported("non-UTF-8 regular expression"))?;
            if literal && settings.utf && settings.fold && settings.word && cfg!(feature = "pcre2") {
                perl(regex::escape(text).as_bytes(), settings)?
            } else if literal && settings.utf && settings.fold && !settings.word {
                // Unicode literal matches can skip malformed bytes without losing byte offsets.
                Engine::Posix(branches(&regex::escape(text), true, true)?)
            } else {
                if settings.utf && (settings.fold || !literal && text.contains('[')) {
                    if !text.is_ascii() {
                        return Err(Error::unsupported("locale-dependent regular expression"));
                    }
                    input = Input::Ascii;
                } else if settings.utf && !literal && text.contains('.') {
                    // In a UTF-8 locale a dot consumes one character, not a byte.
                    // No folding or bracket collation is involved in this case.
                    input = Input::Utf8;
                }
                let translated = if literal { regex::escape(text) } else { translate(text, settings)? };
                Engine::Posix(branches(&translated, settings.fold, matches!(input, Input::Utf8))?)
            }
        };
        Ok(Self { engine, word: settings.word, input })
    }

    pub(super) fn accepts_bytes(&self) -> bool {
        matches!(self.input, Input::Bytes)
    }

    pub(super) fn possible(&self, data: &[u8]) -> bool {
        match &self.engine {
            Engine::Literal(finder) => finder.find(data).is_some(),
            Engine::Posix(branches) => branches.iter().any(|b| b.possible(data)),
            #[cfg(not(feature = "pcre2"))]
            Engine::Double { .. } => data.len() >= 2,
            #[cfg(feature = "pcre2")]
            Engine::Perl(_) => true,
        }
    }

    /// Count matching lines without searching each line separately.
    pub(super) fn count_literal_lines(&self, mut data: &[u8], limit: usize) -> Option<usize> {
        let Engine::Literal(finder) = &self.engine else { return None };
        let needle = finder.needle();
        if self.word || needle.is_empty() || needle.contains(&b'\n') {
            return None;
        }
        let mut count = 0;
        while count < limit {
            let Some(at) = finder.find(data) else { break };
            count += 1;
            let rest = &data[at + needle.len()..];
            let Some(end) = memchr::memchr(b'\n', rest) else { break };
            data = &rest[end + 1..];
        }
        Some(count)
    }

    pub(crate) fn find(&self, line: &[u8], mut start: usize) -> Result<Option<Range<usize>>> {
        // Highlighting and -o resume a line already checked at offset zero.
        if start == 0 {
            match self.input {
                Input::Ascii if !line.is_ascii() => {
                    return Err(Error::unsupported("locale-dependent pattern on non-ASCII input"));
                }
                Input::Utf8 if std::str::from_utf8(line).is_err() || memchr::memchr(0, line).is_some() => {
                    // A malformed line missing a required literal cannot match,
                    // even if another line in the file contains that literal.
                    if !self.possible(line) {
                        return Ok(None);
                    }
                    return Err(Error::unsupported("UTF-8 regular expression on binary input"));
                }
                _ => (),
            }
        }
        while let Some(rest) = line.get(start..) {
            let hit = match &self.engine {
                Engine::Literal(finder) => finder.find(rest).map(|at| {
                    let begin = start.saturating_add(at);
                    begin..begin.saturating_add(finder.needle().len())
                }),
                #[cfg(not(feature = "pcre2"))]
                Engine::Double { utf: false } => {
                    rest.windows(2).position(|p| p.first() == p.last()).map(|i| start + i..start + i + 2)
                }
                #[cfg(not(feature = "pcre2"))]
                Engine::Double { utf: true } => {
                    let text = std::str::from_utf8(line)
                        .map_err(|_| Error::unsupported("UTF-8 backreference on binary input"))?;
                    let offset = text.ceil_char_boundary(start);
                    let text = text.get(offset..).unwrap_or_default();
                    text.char_indices()
                        .zip(text.chars().skip(1))
                        .find_map(|((i, c), next)| (c == next).then_some(offset + i..offset + i + 2 * c.len_utf8()))
                }
                Engine::Posix(branches) => branches
                    .iter()
                    .filter(|b| b.possible(rest))
                    .filter_map(|b| b.re.find_at(line, start))
                    .min_by_key(|m| (m.start(), std::cmp::Reverse(m.end())))
                    .map(|m| m.range()),
                #[cfg(feature = "pcre2")]
                Engine::Perl(re) => re
                    .find_at(line, start)
                    .map_err(|_| Error::invalid("PCRE2 match failed"))?
                    .map(|m| m.start()..m.end()),
            };
            let Some(span) = hit else { break };
            if !self.word
                || (!span.is_empty()
                    && !line.get(..span.start).and_then(<[u8]>::last).is_some_and(word)
                    && !line.get(span.end).is_some_and(word))
            {
                return Ok(Some(span));
            }
            if span.start >= line.len() {
                break;
            }
            start = span.start.saturating_add(1);
        }
        Ok(None)
    }
}

impl Branch {
    fn possible(&self, bytes: &[u8]) -> bool {
        self.required.as_ref().is_none_or(|f| f.find(bytes).is_some())
    }
}

#[cfg(not(feature = "pcre2"))]
fn perl(bytes: &[u8], settings: Settings) -> Result<Engine> {
    // Use one leftmost-first regex, never the POSIX longest-alternative split.
    let unsupported = || Error::unsupported("Perl regular expressions without PCRE2");
    let bytes = bytes.strip_prefix(b"(*NO_JIT)").unwrap_or(bytes);
    let latin = !settings.utf && !bytes.is_ascii() && super::locale().ends_with(".iso88591");
    let decoded;
    let mut text = if latin {
        decoded = bytes.iter().copied().map(char::from).collect::<String>();
        decoded.as_str()
    } else {
        std::str::from_utf8(bytes).map_err(|_| unsupported())?
    };
    // A repeated single character needs no general backtracking engine.
    let named = text.strip_prefix("(?P<").and_then(|s| s.split_once(">.)(?P=")).is_some_and(|(name, tail)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.bytes().all(|b| word(&b))
            && tail.strip_suffix(')') == Some(name)
    });
    if !settings.fold && (text == r"(.)\1" || named) {
        return Ok(Engine::Double { utf: settings.utf });
    }
    let mut pattern = String::new();
    let mut class = false;
    while !text.is_empty() {
        if let Some(rest) = text.strip_prefix(r"\p{Ps}").filter(|_| !class) {
            pattern.push_str(r"[({\[]");
            text = rest;
        } else if let Some(rest) = text.strip_prefix(r"\p{Pe}").filter(|_| !class) {
            pattern.push_str(r"[)}\]]");
            text = rest;
        } else if let Some(rest) = text.strip_prefix(r"\x{") {
            let (hex, rest) = rest.split_once('}').ok_or_else(unsupported)?;
            let byte = u8::from_str_radix(hex, 16).map_err(|_| unsupported())?;
            if !byte.is_ascii() || hex.starts_with('+') {
                return Err(unsupported());
            }
            pattern.push_str(&format!(r"\x{byte:02x}"));
            text = rest;
        } else if let Some(rest) = text.strip_prefix('\\') {
            let mut chars = rest.chars();
            let escaped = chars.next().ok_or_else(unsupported)?;
            if !escaped.is_ascii_punctuation() && !"dDwWsSnrt".contains(escaped) {
                return Err(unsupported());
            }
            if settings.utf && matches!(escaped, 's' | 'S') {
                if class {
                    return Err(unsupported());
                }
                // Unicode White_Space, without requiring the optional Unicode Perl tables.
                pattern.push_str(if escaped == 's' { "[" } else { "[^" });
                pattern.push_str(
                    r"\x09-\x0d \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]",
                );
            } else {
                pattern.push('\\');
                pattern.push(escaped);
            }
            text = chars.as_str();
        } else {
            let mut chars = text.chars();
            let c = chars.next().ok_or_else(unsupported)?;
            if text.starts_with("(?") && !text.starts_with("(?i)") && !text.starts_with("(?:")
                || ["(*", "++", "*+", "?+", "&&", "--", "~~"].iter().any(|prefix| text.starts_with(prefix))
                || matches!(c, '{' | '}')
                || c == '[' && class
            {
                return Err(unsupported());
            }
            if c == '[' || c == ']' {
                class = c == '[';
            }
            if settings.utf || c.is_ascii() {
                pattern.push(c);
            } else if latin {
                if class {
                    return Err(unsupported());
                }
                let byte = c as u8;
                if settings.fold && matches!(byte, 0xc0..=0xd6 | 0xd8..=0xde | 0xe0..=0xf6 | 0xf8..=0xfe) {
                    pattern.push_str(&format!(r"[\x{byte:02x}\x{:02x}]", byte ^ 0x20));
                } else {
                    pattern.push_str(&format!(r"\x{byte:02x}"));
                }
            } else {
                // In byte mode a bracket expression sees each encoded byte separately.
                for byte in c.encode_utf8(&mut [0; 4]).as_bytes() {
                    pattern.push_str(&format!(r"\x{byte:02x}"));
                }
            }
            text = chars.as_str();
        }
    }
    let re = RegexBuilder::new(&pattern)
        .unicode(settings.utf)
        .multi_line(true)
        .case_insensitive(settings.fold)
        .build()
        .map_err(|_| Error::invalid("invalid Perl regular expression"))?;
    Ok(Engine::Posix(vec![Branch { required: None, re }]))
}

#[cfg(feature = "pcre2")]
fn perl(bytes: &[u8], settings: Settings) -> Result<Engine> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::unsupported("non-UTF-8 Perl pattern"))?;
    pcre2::bytes::RegexBuilder::new()
        .multi_line(true)
        .caseless(settings.fold)
        .ucp(settings.utf)
        .jit_if_available(!text.starts_with("(*NO_JIT)"))
        .build(text)
        .map(Engine::Perl)
        .map_err(|_| Error::invalid("invalid Perl regular expression"))
}

// Keep only operators whose byte semantics agree. Escapes such as \d are
// not interchangeable between POSIX, GNU BRE and Rust's regex syntax.
pub(crate) fn translate(text: &str, settings: Settings) -> Result<String> {
    if settings.utf && text.as_bytes().windows(2).any(|p| matches!(p, b"\\b" | b"\\B")) {
        return Err(Error::unsupported("locale-dependent word boundary"));
    }
    translate_posix(text, settings.syntax, false)
}

pub(crate) fn message_expression(text: &str) -> Result<String> {
    translate_posix(text, Syntax::Extended, true)
}

// regerror wording differs between Darwin and GNU (Git compat/regex/regcomp.c).
fn posix_error(darwin: &str, gnu: &str) -> Error {
    Error::invalid(if cfg!(target_os = "macos") { darwin } else { gnu })
}

fn parentheses() -> Error {
    posix_error("parentheses not balanced", r"Unmatched ( or \(")
}

// POSIX interval syntax and platform limits differ from Rust's repetition syntax.
fn interval(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, basic: bool, out: &mut String) -> Result<()> {
    let invalid = || posix_error("invalid repetition count(s)", r"Invalid content of \{\}");
    let number = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| -> Result<Option<u32>> {
        let mut value = None;
        while let Some(c) = chars.next_if(char::is_ascii_digit) {
            let n = value.unwrap_or(0) * 10 + u32::from(c) - u32::from('0');
            if n > if cfg!(target_os = "macos") { 255 } else { 32767 } {
                return Err(posix_error("maximum repetition exceeds 255", "Regular expression too big"));
            }
            value = Some(n);
        }
        Ok(value)
    };
    let min = number(chars)?;
    let comma = chars.next_if_eq(&',').is_some();
    let max = if comma { number(chars)? } else { None };
    if chars.peek().is_none() {
        return Err(posix_error("braces not balanced", r"Unmatched \{"));
    }
    if min.is_none() && (!comma || cfg!(target_os = "macos"))
        || basic && chars.next() != Some('\\')
        || chars.next() != Some('}')
        || max.is_some_and(|n| n < min.unwrap_or(0))
    {
        return Err(invalid());
    }
    out.push('{');
    out.push_str(&min.unwrap_or(0).to_string());
    if comma {
        out.push(',');
        if let Some(n) = max {
            out.push_str(&n.to_string());
        }
    }
    out.push('}');
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Previous {
    Start,
    Alternative,
    Anchor,
    Atom,
    Repeat,
}

fn translate_posix(text: &str, syntax: Syntax, message: bool) -> Result<String> {
    if !message && !text.is_ascii() {
        return Err(Error::unsupported("locale-dependent regular expression"));
    }
    let basic = syntax == Syntax::Basic;
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    use Previous::*;
    let darwin = cfg!(target_os = "macos");
    let empty = || Error::invalid("empty (sub)expression");
    let mut state = Start;
    let mut depth = 0usize;
    while let Some(mut c) = chars.next() {
        let prev = std::mem::replace(&mut state, Atom);
        let start = matches!(prev, Start | Alternative);
        // In BRE, grouping and interval operators are introduced by a backslash.
        let operator = if basic {
            if c == '\\'
                && let Some(op) = chars.next_if(|op| "+?|(){".contains(*op))
            {
                c = op;
                true
            } else {
                c == '*'
            }
        } else {
            true
        };
        if operator && matches!(c, '*' | '+' | '?' | '{') {
            if c == '{' && !basic && darwin && !chars.peek().is_some_and(char::is_ascii_digit) {
                out.push_str(r"\{");
                continue;
            }
            if c == '{' {
                interval(&mut chars, basic, &mut out)?;
            }
            if basic && c != '{' && (start || prev == Anchor) {
                out.push('\\');
                out.push(c);
                continue;
            }
            if start || prev == Anchor || darwin && prev == Repeat {
                return Err(posix_error("repetition-operator operand invalid", "Invalid preceding regular expression"));
            }
            if c != '{' {
                out.push(c);
            }
            state = Repeat;
            continue;
        }
        match c {
            '\\' => {
                let next = chars.next().ok_or_else(|| posix_error(r"trailing backslash (\)", "Trailing backslash"))?;
                if !basic && matches!(next, 'p' | 'P') {
                    out.push(next);
                } else if ".*+?()[]{}\\^$|".contains(next) {
                    out.push('\\');
                    out.push(next);
                } else if !message && matches!(next, 'b' | 'B') {
                    // Darwin ERE quotes these letters; Darwin BRE and GNU anchor them.
                    if basic || !darwin {
                        out.push('\\');
                    }
                    out.push(next);
                } else if message {
                    // BSD ERE treats these as quoted literals. GNU also has
                    // word and whitespace escapes, but not Perl's \d.
                    if !cfg!(target_os = "macos") {
                        if "wWsSbB".contains(next) {
                            out.push('\\');
                        } else if "123456789<>`'".contains(next) {
                            return Err(Error::unsupported("message expression escape"));
                        }
                    }
                    out.push(next);
                } else {
                    return Err(Error::unsupported("regular expression escape"));
                }
            }
            '[' => {
                out.push(c);
                if chars.next_if_eq(&'^').is_some() {
                    out.push('^');
                }
                let mut first = true;
                let mut previous = None;
                let mut range = None;
                let invalid_range = || posix_error("invalid character range", "Invalid range end");
                loop {
                    let Some(inner) = chars.next() else {
                        let gnu = if first { "Invalid regular expression" } else { "Unmatched [ or [^" };
                        return Err(posix_error("brackets ([ ]) not balanced", gnu));
                    };
                    // A leading ] or - and a trailing - are literal members.
                    if !first && inner == ']' {
                        out.push(inner);
                        break;
                    }
                    if !first && inner == '-' && range.is_none() && chars.peek() != Some(&']') {
                        range = Some(previous.take().ok_or_else(invalid_range)?);
                        out.push('-');
                        continue;
                    }
                    first = false;
                    if inner == '[' && chars.next_if_eq(&':').is_some() {
                        if range.is_some() {
                            return Err(invalid_range());
                        }
                        previous = None;
                        let name = chars.by_ref().take_while(|&c| c != ':').collect::<String>();
                        if chars.next() != Some(']') {
                            return Err(Error::unsupported("unfinished bracket class"));
                        }
                        // Expand in the C locale (or on ASCII-only input).
                        // In particular POSIX space includes vertical tab.
                        out.push_str(match name.as_str() {
                            "alnum" => "A-Za-z0-9",
                            "alpha" => "A-Za-z",
                            "blank" => " \t",
                            "cntrl" => "\x00-\x1f\x7f",
                            "digit" => "0-9",
                            "graph" => "!-~",
                            "lower" => "a-z",
                            "print" => " -~",
                            "punct" => r"!-/:-@\x5b-`{-~",
                            "space" => "\t-\r ",
                            "upper" => "A-Z",
                            "xdigit" => "A-Fa-f0-9",
                            "<" | ">" => return Err(Error::unsupported("word boundary bracket class")),
                            _ => return Err(posix_error("invalid character class", "Invalid character class name")),
                        });
                        continue;
                    }
                    if inner == '[' && matches!(chars.peek(), Some('.' | '=')) {
                        return Err(Error::unsupported("complex bracket expression"));
                    }
                    if let Some(start) = range.take() {
                        if start > inner {
                            return Err(invalid_range());
                        }
                    } else {
                        previous = Some(inner);
                    }
                    // Quote members that would start nested sets, set operators or escapes in Rust.
                    match inner {
                        '[' => out.push_str(r"\x5b"),
                        ']' => out.push_str(r"\x5d"),
                        '-' => out.push_str(r"\x2d"),
                        '\\' => out.push_str(r"\x5c"),
                        '&' => out.push_str(r"\x26"),
                        '~' => out.push_str(r"\x7e"),
                        '|' => out.push_str(r"\x7c"),
                        _ => out.push(inner),
                    }
                }
            }
            '(' if operator => {
                depth = depth.saturating_add(1);
                state = Start;
                out.push(c);
            }
            ')' if operator => {
                if depth == 0 {
                    if basic {
                        return Err(parentheses());
                    }
                    out.push('\\');
                } else if darwin && prev == Alternative {
                    return Err(empty());
                }
                depth = depth.saturating_sub(1);
                out.push(c);
            }
            '|' if operator => {
                if darwin && start {
                    if !basic {
                        return Err(empty());
                    }
                    out.push('\\');
                } else {
                    state = Alternative;
                }
                out.push(c);
            }
            '^' | '$' => {
                let anchor = !basic
                    || if c == '^' {
                        start
                    } else {
                        let mut tail = chars.clone();
                        tail.peek().is_none()
                            || tail.next() == Some('\\')
                                && (tail.peek() == Some(&')') || !darwin && tail.peek() == Some(&'|'))
                    };
                if anchor {
                    state = Anchor;
                } else {
                    out.push('\\');
                }
                out.push(c);
            }
            '+' | '?' | '(' | ')' | '{' | '}' | '|' if basic => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    if darwin && state == Alternative {
        return Err(empty());
    }
    if depth != 0 {
        return Err(parentheses());
    }
    Ok(out)
}

// Captures are not observable. Distribute a single unquantified group
// over its alternatives, without parsing escapes or bracket expressions a
// second time. Keep the common affixes from multiplying pattern storage.
fn distribute(text: &str) -> Option<String> {
    let (prefix, rest) = text.split_once('(')?;
    let (group, suffix) = rest.split_once(')')?;
    if !group.contains('|')
        || group.contains(['(', ')'])
        || prefix.contains(['\\', '['])
        || group.contains(['\\', '['])
        || prefix.contains([')', '|'])
        || suffix.contains(['(', ')', '|'])
        || suffix.starts_with(['*', '+', '?', '{'])
        || group.split('|').any(|part| part.is_empty() || part.starts_with(['*', '+', '?', '{']))
    {
        return None;
    }
    let mut result = String::new();
    for part in group.split('|') {
        if !result.is_empty() {
            result.push('|');
        }
        result.push_str(prefix);
        result.push_str(part);
        result.push_str(suffix);
        if result.len() > text.len().saturating_mul(4) {
            return None;
        }
    }
    Some(result)
}

// Greedy repetitions of distinct literal bytes cannot take input from
// a later atom, even when intervening atoms are optional.
fn disjoint_runs(text: &str) -> bool {
    let mut seen = [false; 128];
    let mut atoms = text.bytes().peekable();
    while let Some(b) = atoms.next() {
        let Some(used) = seen.get_mut(usize::from(b.to_ascii_lowercase())) else { return false };
        if !b.is_ascii_alphanumeric() || *used {
            return false;
        }
        *used = true;
        atoms.next_if(|c| matches!(c, b'+' | b'*' | b'?'));
    }
    true
}

// With a single greedy repetition and no nested alternatives, every
// successful path at a given start has fixed length except for that repeat.
// Compare top-level alternatives ourselves, preferring the longest tie.
fn branches(text: &str, fold: bool, utf: bool) -> Result<Vec<Branch>> {
    let expanded = distribute(text);
    let text = expanded.as_deref().unwrap_or(text);
    let mut result = Vec::new();
    let mut begin = 0;
    let mut variable = false;
    let mut multiple = false;
    let mut escaped = false;
    let mut class = false;
    let mut depth = 0usize;
    for (at, c) in text.char_indices().chain(std::iter::once((text.len(), '|'))) {
        if escaped {
            escaped = false;
            continue;
        }
        if class {
            class = c != ']';
            continue;
        }
        match c {
            '\\' => escaped = true,
            '[' => class = true,
            '(' => depth = depth.saturating_add(1),
            ')' => depth = depth.checked_sub(1).ok_or_else(parentheses)?,
            '*' | '+' | '?' | '{' => {
                multiple |= variable;
                variable = true;
            }
            '|' if depth != 0 => return Err(Error::unsupported("nested alternatives")),
            '|' => {
                let part = text.get(begin..at).ok_or_else(|| Error::invalid("invalid regular expression"))?;
                if multiple && !disjoint_runs(part) {
                    return Err(Error::unsupported("ambiguous regular expression"));
                }
                let re = RegexBuilder::new(part)
                    .unicode(utf)
                    .case_insensitive(fold)
                    .build()
                    .map_err(|_| Error::invalid("invalid regular expression"))?;
                result.push(Branch { required: required_literal(part, fold), re });
                begin = at.saturating_add(1);
                variable = false;
                multiple = false;
            }
            _ => (),
        }
    }
    if escaped || class || depth != 0 {
        return Err(Error::invalid("unfinished regular expression"));
    }
    Ok(result)
}

#[test]
fn literal_count_counts_lines_not_occurrences() -> Result<()> {
    let data = b"miss\nabab\n\nmiss\nab";
    let pattern = Pattern::compile(b"ab", Settings::default())?;
    assert_eq!(pattern.count_literal_lines(data, usize::MAX), Some(2));
    assert_eq!(pattern.count_literal_lines(data, 1), Some(1));
    assert_eq!(pattern.count_literal_lines(data, 0), Some(0));
    for needle in [b"".as_slice(), b"b\na"] {
        assert_eq!(Pattern::compile(needle, Settings::default())?.count_literal_lines(data, 2), None);
    }
    Ok(())
}

#[test]
fn perl_character_boundaries() -> Result<()> {
    let settings = Settings { syntax: Syntax::Perl, utf: true, fold: true, ..Default::default() };
    let sensitive = Settings { fold: false, ..settings };
    let spaced = "\u{2003}éé".as_bytes();
    assert_eq!(Pattern::compile(br"^\s", sensitive)?.find(spaced, 0)?, Some(0..3));
    assert_eq!(Pattern::compile(br"(.)\1", sensitive)?.find(spaced, 0)?, Some(3..7));
    let line = "Halló".as_bytes();
    assert_eq!(Pattern::compile(b"ll.", settings)?.find(line, 0)?, Some(2..6));
    assert_eq!(Pattern::compile("H.LLÓ".as_bytes(), settings)?.find(line, 0)?, Some(0..6));
    let data = "æ\0ð".as_bytes();
    assert_eq!(Pattern::compile("[Æ]\0Ð".as_bytes(), settings)?.find(data, 0)?, Some(0..5));
    let byte_mode = Settings { utf: false, ..settings };
    assert_eq!(Pattern::compile("[æ]\0ð".as_bytes(), byte_mode)?.find(data, 0)?, Some(1..5));
    Ok(())
}

#[test]
fn folded_literal_locale() -> Result<()> {
    let settings = Settings { fold: true, utf: true, ..Settings::default() };
    let data = b"\xe5a\xc3\xa6";
    for text in ["AÆ", "(*NO_JIT)AÆ"] {
        assert_eq!(Pattern::compile(text.as_bytes(), settings)?.find(data, 0)?, Some(1..4));
    }
    let fixed = Settings { syntax: Syntax::Fixed, ..settings };
    assert_eq!(Pattern::compile("(*NO_JIT)AÆ".as_bytes(), fixed)?.find(data, 0)?, None);
    assert_eq!(Pattern::compile("AÆ".as_bytes(), Settings { utf: false, ..fixed })?.find(data, 0)?, None);
    Ok(())
}

#[test]
fn malformed_line_without_required_literal() -> Result<()> {
    let pattern = Pattern::compile(b"A.", Settings { utf: true, ..Default::default() })?;
    assert_eq!(pattern.find(b"\x80", 0)?, None);
    assert!(pattern.find(b"A\x80", 0).is_err());
    assert_eq!(pattern.find(b"ASCII", 0)?, Some(0..2));
    Ok(())
}

#[test]
fn longest_at_first_position() -> Result<()> {
    let settings = Settings { syntax: Syntax::Extended, ..Default::default() };
    let pattern = Pattern::compile(b"a|ab|bcdef", settings)?;
    assert_eq!(pattern.find(b"abcdef", 0)?, Some(0..2));
    assert_eq!(pattern.find(b"abcdef", 1)?, Some(1..6));
    let class = Pattern::compile(b"[[:alpha:]_]+", settings)?;
    assert_eq!(class.find(b"3ab_C9", 0)?, Some(1..5));
    let punct = Pattern::compile(b"[[:punct:]]+", settings)?;
    assert_eq!(punct.find(b"a[]_`!b", 0)?, Some(1..6));
    let space = Pattern::compile(b"[[:space:]]", settings)?;
    assert_eq!(space.find(b"x\x0by", 0)?, Some(1..2));
    let optional = Pattern::compile(b"abc?", settings)?;
    assert!(optional.possible(b"ab"));
    assert_eq!(optional.find(b"ab", 0)?, Some(0..2));
    let grouped = Pattern::compile(b"^n(e|eed)le$", settings)?;
    assert_eq!(grouped.find(b"needle", 0)?, Some(0..6));
    assert_eq!(grouped.find(b"needle!", 0)?, None);
    assert_eq!(Pattern::compile(b"(a|ab)", settings)?.find(b"ab", 0)?, Some(0..2));
    let runs = Pattern::compile(b"a+b*c", settings)?;
    assert_eq!(runs.find(b".aaabbbc", 0)?, Some(1..8));
    assert_eq!(runs.find(b".aac", 0)?, Some(1..4));
    assert!(Pattern::compile(b"a+?b", settings).is_err());
    assert!(Pattern::compile(b"(a|ab)+", settings).is_err());
    assert!(Pattern::compile(b"(a|ab)?", settings).is_err());
    assert!(Pattern::compile(b"x(a|ab)(c|d)", settings).is_err());
    let suffix = Pattern::compile(b".*needle$", settings)?;
    assert!(!suffix.possible(b"haystack"));
    assert_eq!(suffix.find(b"the needle", 0)?, Some(0..10));
    Ok(())
}

#[test]
fn extended_is_not_perl() {
    let settings = Settings { syntax: Syntax::Extended, ..Default::default() };
    assert!(
        matches!(Pattern::compile(br"\p{Ps}.*?\p{Pe}", settings), Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)))
    );
}

#[test]
fn group_before_posix_class() -> Result<()> {
    let settings = Settings { syntax: Syntax::Extended, ..Default::default() };
    let pattern = Pattern::compile(br"(.|.)[\d]", settings)?;
    assert_eq!(pattern.find(b"1d", 0)?, Some(0..2));
    assert_eq!(pattern.find(b"12", 0)?, None);
    Ok(())
}

#[test]
fn posix_class_backslash_is_literal() -> Result<()> {
    for syntax in [Syntax::Basic, Syntax::Extended] {
        let settings = Settings { syntax, ..Default::default() };
        let class = Pattern::compile(br"[\d]", settings)?;
        assert_eq!(class.find(br"123d", 0)?, Some(3..4));
        assert_eq!(class.find(br"\", 0)?, Some(0..1));
        assert!(Pattern::compile(br"[a-\d]", settings).is_err());
        // The backslash is a member, the first ] closes the set, and the second is literal.
        let closing = Pattern::compile(br"[\]]", settings)?;
        assert_eq!(closing.find(br"x\]", 0)?, Some(1..3));
        assert_eq!(closing.find(b"]", 0)?, None);
    }
    Ok(())
}

#[test]
fn dot_respects_character_boundaries() -> Result<()> {
    let utf = Settings { utf: true, syntax: Syntax::Extended, ..Default::default() };
    let pattern = Pattern::compile(b"a.z|a..z", utf)?;
    assert_eq!(pattern.find("a🌴z".as_bytes(), 0)?, Some(0..6));
    assert_eq!(pattern.find("a長長z".as_bytes(), 0)?, Some(0..8));
    assert!(pattern.find(b"a\xffz", 0).is_err());
    let bytes = Pattern::compile(b"a.z", Settings { utf: false, ..utf })?;
    assert_eq!(bytes.find("aéz".as_bytes(), 0)?, None);
    Ok(())
}

#[test]
fn posix_word_boundary_escapes() -> Result<()> {
    let bytes = b"@if@ _ifi";
    let basic = Settings::default();
    assert_eq!(Pattern::compile(br"\bif\b", basic)?.find(bytes, 0)?, Some(1..3));
    assert_eq!(Pattern::compile(br"\Bif\B", basic)?.find(bytes, 0)?, Some(6..8));
    Ok(())
}

#[test]
fn whole_word_retries() -> Result<()> {
    let settings = Settings { syntax: Syntax::Fixed, word: true, ..Default::default() };
    assert_eq!(Pattern::compile(b"ab", settings)?.find(b"ab_ ab ab", 0)?, Some(4..6));
    assert_eq!(Pattern::compile(b"", settings)?.find(b"ab", 0)?, None);
    Ok(())
}

fn required_literal(text: &str, fold: bool) -> Option<Finder<'static>> {
    if fold {
        return None;
    }
    let bytes = text.strip_prefix('^').unwrap_or(text).as_bytes();
    let mut end = bytes.iter().position(|b| b".*+?()[]{}\\^$|".contains(b)).unwrap_or(bytes.len());
    if matches!(bytes.get(end), Some(b'*' | b'?' | b'{')) {
        end = end.saturating_sub(1);
    }
    let prefix = bytes.get(..end)?;
    let tail = bytes.strip_suffix(b"$").unwrap_or(bytes);
    let mut suffix = tail.rsplit(|b| b".*+?()[]{}\\^$|".contains(b)).next()?;
    // A final escape can be an anchor, not a literal needed by the match.
    if tail.strip_suffix(suffix).is_some_and(|head| head.ends_with(b"\\")) {
        suffix = b"";
    }
    let required = if suffix.len() > prefix.len() { suffix } else { prefix };
    (!required.is_empty()).then(|| Finder::new(required).into_owned())
}
