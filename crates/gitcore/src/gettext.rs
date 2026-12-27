// Copyright (c) 2010 Ævar Arnfjörð Bjarmason

//! Translated messages and the character encoding of the locale. Ported from
//! gettext.c, together with the part of libintl that it needs: finding and
//! reading catalogues (`.mo` files).
//!
//! Upstream looks a message up by its C format, like "cannot open '%s'". The
//! formats of Rust are other strings, so that messages are looked up by their
//! text with [`ARG`] for each argument, which both kinds of formats lead to.
//! [`crate::gettext::message`] takes a format apart when the program is built.
//!
//! What to use for the marks of upstream:
//!
//! | C | Rust |
//! | --- | --- |
//! | `die(_("..."), ...)`, also `error`, `warning`, `usage`, `advise` | `die!("...", ...)` |
//! | `die("...", ...)`, if the text is in the catalogues all the same | `die!(raw "...", ...)` |
//! | `printf(_("..."), ...)`, also `strbuf_addf`, `xstrfmt` | `printf!(_("..."), ...)` |
//! | any other `_("...")`, `Q_()` | [`tr!`](crate::tr), [`trn!`](crate::trn) |
//! | `_(variable)`, for text marked by `N_()` | [`gettext`] |

mod outdated;

use crate::utf8::{Iconv, is_encoding_utf8, reencode_string_iconv, utf8_strwidth};
use crate::wrapper::getenv;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

pub use gitmacros::{c_format, message};

/// Stands for an argument in the text of a message.
pub const ARG: u8 = 1;

/// A message as `message!` makes it from a format and its arguments.
pub struct Msg<'a> {
    pub text: &'static str,
    /// The format in C, with "%ju" and "%llu" for `PRIuMAX` and `PRIu64`.
    pub format: &'static str,
    pub args: &'a [fmt::Arguments<'a>],
}

/// Set once by [`git_setup_gettext`].
static PODIR: OnceLock<Vec<u8>> = OnceLock::new();

static IN_SIGNAL: AtomicBool = AtomicBool::new(false);

/// For handlers of signals that may report something before the process ends:
/// a lookup could wait for one that the signal has interrupted.
pub fn in_signal() {
    IN_SIGNAL.store(true, Ordering::Relaxed);
}

fn getenv_set(name: &str) -> Option<Vec<u8>> {
    getenv(name).filter(|v| !v.is_empty())
}

pub fn is_utf8_locale() -> bool {
    is_encoding_utf8(Some(&locale_charset()))
}

fn locale_charset() -> Vec<u8> {
    // SAFETY: the result is NUL-terminated and copied at once, and only
    // setlocale() at startup would change it.
    unsafe { std::ffi::CStr::from_ptr(libc::nl_langinfo(libc::CODESET)) }.to_bytes().to_vec()
}

/// `setlocale()` for a category other than LC_ALL. `None` for `name` asks.
fn setlocale(category: libc::c_int, name: Option<&std::ffi::CStr>) -> Option<Vec<u8>> {
    // SAFETY: the strings are NUL-terminated, and the result is copied before
    // the next call. No other thread is using the locale: it is only changed
    // at startup, and by programs which ask for the preferred languages before
    // they send the first request.
    unsafe {
        let name = libc::setlocale(category, name.map_or(std::ptr::null(), std::ffi::CStr::as_ptr));
        (!name.is_null()).then(|| std::ffi::CStr::from_ptr(name).to_bytes().to_vec())
    }
}

/// The languages that the user prefers, like "ko:ja:en".
///
/// Upstream finds LC_MESSAGES set if its translations are installed. If those
/// of this port are not, it is looked up here and left alone.
pub fn get_preferred_languages() -> Option<Vec<u8>> {
    if let Some(languages) = getenv_set("LANGUAGE") {
        return Some(languages);
    }
    let name = if git_gettext_enabled() {
        setlocale(libc::LC_MESSAGES, None)
    } else {
        let name = setlocale(libc::LC_MESSAGES, Some(c""));
        setlocale(libc::LC_MESSAGES, Some(c"C"));
        name
    };
    name.filter(|n| !n.is_empty() && n != b"C" && n != b"POSIX")
}

pub fn git_gettext_enabled() -> bool {
    PODIR.get().is_some()
}

/// The catalogues are read when the first message is needed.
pub fn git_setup_gettext() {
    setup_gettext_in(getenv("GIT_TEXTDOMAINDIR").unwrap_or_else(|| crate::exec_cmd::system_path(b"share/locale")));
}

/// Does nothing if there is a directory already.
pub(crate) fn setup_gettext_in(podir: Vec<u8>) {
    if git_gettext_enabled() || !crate::abspath::is_directory(&podir) {
        return;
    }
    setlocale(libc::LC_MESSAGES, Some(c""));
    setlocale(libc::LC_TIME, Some(c""));
    let _ = PODIR.set(podir);
}

/// The number of columns of `s` in the current locale.
pub fn gettext_width(s: &[u8]) -> i32 {
    static IS_UTF8: OnceLock<bool> = OnceLock::new();
    if *IS_UTF8.get_or_init(is_utf8_locale) { utf8_strwidth(s) } else { s.len() as i32 }
}

// What follows does the work of libintl.

/// The names of the locales whose catalogues are to be searched, in order.
fn wanted_locales() -> Vec<Vec<u8>> {
    let mut locale = setlocale(libc::LC_MESSAGES, None).unwrap_or_default();
    // The libintl for macOS goes by the environment, because the system lacks
    // most locales.
    if cfg!(target_os = "macos") {
        if let Some(name) = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(getenv_set) {
            locale = name;
        }
    }
    let untranslated = |l: &[u8]| l.is_empty() || l == b"C" || l == b"POSIX";
    if untranslated(&locale) || locale.starts_with(b"C.") {
        return Vec::new();
    }
    let list = getenv_set("LANGUAGE").unwrap_or(locale);
    let mut names = Vec::new();
    for name in list.split(|&c| c == b':').filter(|n| !n.is_empty()) {
        if untranslated(name) {
            break;
        }
        // The name becomes a part of a path.
        if !name.contains(&b'/') {
            for name in expand_locale(name) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

/// `language[_territory][.codeset][@modifier]` and the less specific names
/// that also do, the best one first.
fn expand_locale(name: &[u8]) -> Vec<Vec<u8>> {
    let split = |s: &[u8], c: u8| match s.iter().position(|&x| x == c) {
        Some(pos) => (s[..pos].to_vec(), s[pos..].to_vec()),
        None => (s.to_vec(), Vec::new()),
    };
    let (rest, modifier) = split(name, b'@');
    let (rest, codeset) = split(&rest, b'.');
    let (language, territory) = split(&rest, b'_');
    // "UTF-8" is also looked for as "utf8", "8859-1" as "iso88591".
    let mut normalized: Vec<u8> =
        codeset.iter().filter(|c| c.is_ascii_alphanumeric()).map(u8::to_ascii_lowercase).collect();
    if !normalized.is_empty() {
        let prefix: &[u8] = if normalized.iter().all(u8::is_ascii_digit) { b".iso" } else { b"." };
        normalized.splice(..0, prefix.iter().copied());
    }
    let mut names: Vec<Vec<u8>> = Vec::new();
    for modifier in [&modifier[..], b""] {
        for territory in [&territory[..], b""] {
            for codeset in [&codeset[..], &normalized, b""] {
                let name = [&language[..], territory, codeset, modifier].concat();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

/// A message of a catalogue. A message with a plural has several translations.
#[derive(Debug, PartialEq)]
struct Entry {
    msgid: Vec<u8>,
    msgstr: Vec<u8>,
}

struct Catalogue {
    /// By [`key_of_format`] for messages, and by the msgid itself.
    entries: HashMap<Vec<u8>, usize>,
    messages: Vec<Entry>,
    charset: Vec<u8>,
    plural: Vec<u8>,
}

fn catalogues() -> &'static [Catalogue] {
    static CATALOGUES: OnceLock<Vec<Catalogue>> = OnceLock::new();
    let Some(podir) = PODIR.get() else { return &[] };
    CATALOGUES.get_or_init(|| {
        let read = |locale: Vec<u8>| {
            use std::os::unix::ffi::OsStrExt;
            let path = [podir, b"/".as_slice(), &locale, b"/LC_MESSAGES/git.mo"].concat();
            Catalogue::parse(&std::fs::read(std::ffi::OsStr::from_bytes(&path)).ok()?)
        };
        wanted_locales().into_iter().filter_map(read).collect()
    })
}

/// The fields of a `.mo` file. `None` where it is cut off or inconsistent.
struct Mo<'a> {
    data: &'a [u8],
    big_endian: bool,
}

impl<'a> Mo<'a> {
    fn u32(&self, at: usize) -> Option<usize> {
        let bytes = self.data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.big_endian { u32::from_be_bytes(bytes) } else { u32::from_le_bytes(bytes) } as usize)
    }

    fn bytes(&self, at: usize, len: usize) -> Option<&'a [u8]> {
        self.data.get(at..at.checked_add(len)?)
    }

    /// The string that entry `i` of a table describes.
    fn string(&self, table: usize, i: usize) -> Option<&'a [u8]> {
        let at = table.checked_add(i.checked_mul(8)?)?;
        self.bytes(self.u32(at.checked_add(4)?)?, self.u32(at)?)
    }

    /// A string with parts that depend on the system, like the "lu" that
    /// `PRIuMAX` stands for: fixed text and numbers of such parts in turn.
    fn system_dependent(&self, table: usize, i: usize, segments: usize) -> Option<Vec<u8>> {
        let mut at = self.u32(table.checked_add(i.checked_mul(4)?)?)?;
        let mut text = self.u32(at)?;
        let mut out = Vec::new();
        loop {
            let (len, part) = (self.u32(at.checked_add(4)?)?, self.u32(at.checked_add(8)?)?);
            out.extend_from_slice(self.bytes(text, len)?);
            if part == u32::MAX as usize {
                // The terminating NUL is part of the string here.
                return (out.pop()? == 0).then_some(out);
            }
            let name = self.string(segments, part)?;
            out.extend_from_slice(system_dependent_part(name.strip_suffix(b"\0").unwrap_or(name))?);
            // No text is used twice, so that the result is no longer than the file.
            text = text.checked_add(len)?;
            at = at.checked_add(8)?;
        }
    }
}

/// The value of a macro of `<inttypes.h>`. Only the kind of the conversion
/// matters here, so that the size does not have to be exact.
fn system_dependent_part(name: &[u8]) -> Option<&'static [u8]> {
    match name.strip_prefix(b"PRI") {
        Some([b'd', ..]) => Some(b"jd"),
        Some([b'i', ..]) => Some(b"ji"),
        Some([b'o', ..]) => Some(b"jo"),
        Some([b'u', ..]) => Some(b"ju"),
        Some([b'x', ..]) => Some(b"jx"),
        Some([b'X', ..]) => Some(b"jX"),
        // The flag for the digits of the locale.
        None if name == b"I" => Some(b""),
        _ => None,
    }
}

impl Catalogue {
    fn parse(data: &[u8]) -> Option<Catalogue> {
        let mut mo = Mo { data, big_endian: false };
        match mo.u32(0)? {
            0x9504_12de => {}
            0xde12_0495 => mo.big_endian = true,
            _ => return None,
        }
        let revision = mo.u32(4)?;
        if revision >> 16 > 1 {
            return None;
        }
        let (count, ids, strs) = (mo.u32(8)?, mo.u32(12)?, mo.u32(16)?);
        let mut messages = Vec::new();
        // Entries can share their text; a real catalogue hardly does it.
        let mut budget = data.len().saturating_mul(4);
        let mut add = |msgid: &[u8], msgstr: &[u8]| {
            budget = budget.checked_sub(msgid.len() + msgstr.len() + 1)?;
            messages.push(Entry { msgid: msgid.to_vec(), msgstr: msgstr.to_vec() });
            Some(())
        };
        for i in 0..count {
            add(mo.string(ids, i)?, mo.string(strs, i)?)?;
        }
        if revision & 0xffff > 0 {
            let (segments, count) = (mo.u32(32)?, mo.u32(36)?);
            let (ids, strs) = (mo.u32(40)?, mo.u32(44)?);
            for i in 0..count {
                // A string with an unknown part cannot be used, others can.
                let string = |table| mo.system_dependent(table, i, segments);
                mo.u32(ids.checked_add(i.checked_mul(4)?)?)?;
                if let (Some(msgid), Some(msgstr)) = (string(ids), string(strs)) {
                    add(&msgid, &msgstr)?;
                }
            }
        }

        let mut entries = HashMap::with_capacity(messages.len());
        for (i, entry) in messages.iter().enumerate() {
            let singular = entry.singular();
            if !outdated::OUTDATED.contains(&singular) {
                entries.entry(key_of_format(singular)).or_insert(i);
            }
            if singular.contains(&b'%') {
                entries.entry(singular.to_vec()).or_insert(i);
            }
        }
        let header = messages.iter().find(|e| e.msgid.is_empty()).map_or(&b""[..], |e| &e.msgstr);
        let after = |name: &[u8], end: &[u8]| {
            let pos = header.windows(name.len()).position(|w| w == name)? + name.len();
            let value = &header[pos..];
            Some(value[..value.iter().position(|c| end.contains(c)).unwrap_or(value.len())].to_vec())
        };
        let charset = after(b"charset=", b" \t\n\0").unwrap_or_default();
        let plural = after(b"plural=", b";\n\0").unwrap_or_default();
        Some(Catalogue { entries, messages, charset, plural })
    }

    /// The entry for `key`, with the translation for the number `n` in the
    /// charset of the locale.
    fn find(&self, key: &[u8], n: Option<u64>) -> Option<(&Entry, Cow<'_, [u8]>)> {
        let entry = &self.messages[*self.entries.get(key)?];
        let mut forms = entry.msgstr.split(|&c| c == 0);
        let form = match n {
            None => forms.next()?,
            Some(n) => {
                // Germanic plurals are what a missing expression stands for.
                let form = eval_plural(&self.plural, n).unwrap_or(u64::from(n != 1));
                let forms: Vec<&[u8]> = forms.collect();
                usize::try_from(form).ok().and_then(|i| forms.get(i).copied()).unwrap_or(forms[0])
            }
        };
        if form.is_empty() {
            return None;
        }
        let to = locale_charset();
        let (from, to) = (&self.charset[..], &to[..]);
        if from.is_empty()
            || from.eq_ignore_ascii_case(to)
            || is_encoding_utf8(Some(from)) && is_encoding_utf8(Some(to))
        {
            return Some((entry, Cow::Borrowed(form)));
        }
        // Characters that the locale lacks are replaced by similar ones.
        let mut conv = Iconv::open(&[to, b"//TRANSLIT"].concat(), from).or_else(|| Iconv::open(to, from))?;
        Some((entry, Cow::Owned(reencode_string_iconv(form, &mut conv, 0)?)))
    }
}

impl Entry {
    fn singular(&self) -> &[u8] {
        self.msgid.split(|&c| c == 0).next().unwrap_or_default()
    }
}

fn find(key: &[u8], n: Option<u64>) -> Option<(&'static Entry, Cow<'static, [u8]>)> {
    if !git_gettext_enabled() || key.is_empty() || IN_SIGNAL.load(Ordering::Relaxed) {
        return None;
    }
    // Callers use errno after they have reported something.
    let errno = crate::usage::errno();
    let found = catalogues().iter().find_map(|c| c.find(key, n));
    crate::usage::set_errno(errno);
    found
}

/// Translates a text without arguments.
pub fn gettext(msgid: &[u8]) -> Cow<'_, [u8]> {
    find(msgid, None).map_or(Cow::Borrowed(msgid), |(_, text)| text)
}

/// The translation of a text without arguments that `N_()` marks in C.
pub fn translated(text: &str) -> Translated {
    Translated(gettext(text.as_bytes()).into_owned())
}

/// The value of the expression for plurals, which is one of C, for `n`.
fn eval_plural(expression: &[u8], n: u64) -> Option<u64> {
    let mut parser = Plural { rest: expression, n, depth: 0 };
    let value = parser.conditional()?;
    parser.skip_space();
    parser.rest.is_empty().then_some(value?)
}

/// The inner `None` is a division by zero, which matters only if the value is
/// used.
type Value = Option<Option<u64>>;

struct Plural<'a> {
    rest: &'a [u8],
    n: u64,
    depth: u32,
}

impl Plural<'_> {
    fn skip_space(&mut self) {
        self.rest = self.rest.trim_ascii_start();
    }

    fn eat(&mut self, token: &[u8]) -> bool {
        self.skip_space();
        let Some(rest) = self.rest.strip_prefix(token) else { return false };
        self.rest = rest;
        true
    }

    fn conditional(&mut self) -> Value {
        self.depth += 1;
        if self.depth > 100 {
            return None;
        }
        let condition = self.binary(0)?;
        let value = if self.eat(b"?") {
            let yes = self.conditional()?;
            let no = if self.eat(b":") { self.conditional()? } else { return None };
            condition.and_then(|c| if c != 0 { yes } else { no })
        } else {
            condition
        };
        self.depth -= 1;
        Some(value)
    }

    fn binary(&mut self, level: usize) -> Value {
        const LEVELS: [&[&[u8]]; 6] =
            [&[b"||"], &[b"&&"], &[b"==", b"!="], &[b"<=", b">=", b"<", b">"], &[b"+", b"-"], &[b"*", b"/", b"%"]];
        let Some(operators) = LEVELS.get(level) else { return self.unary() };
        let mut left = self.binary(level + 1)?;
        while let Some(operator) = operators.iter().find(|o| self.eat(o)) {
            let right = self.binary(level + 1)?;
            left = left.and_then(|l| match *operator {
                b"||" if l != 0 => Some(1),
                b"&&" if l == 0 => Some(0),
                b"||" | b"&&" => right.map(|r| u64::from(r != 0)),
                _ => right.and_then(|r| match *operator {
                    b"==" => Some(u64::from(l == r)),
                    b"!=" => Some(u64::from(l != r)),
                    b"<=" => Some(u64::from(l <= r)),
                    b">=" => Some(u64::from(l >= r)),
                    b"<" => Some(u64::from(l < r)),
                    b">" => Some(u64::from(l > r)),
                    b"+" => Some(l.wrapping_add(r)),
                    b"-" => Some(l.wrapping_sub(r)),
                    b"*" => Some(l.wrapping_mul(r)),
                    b"/" => l.checked_div(r),
                    _ => l.checked_rem(r),
                }),
            });
        }
        Some(left)
    }

    fn unary(&mut self) -> Value {
        self.skip_space();
        if self.rest.starts_with(b"!") {
            self.rest = &self.rest[1..];
            self.depth += 1;
            let value = if self.depth > 100 { None } else { self.unary() };
            self.depth -= 1;
            return Some(value?.map(|v| u64::from(v == 0)));
        }
        if self.eat(b"(") {
            let value = self.conditional()?;
            return self.eat(b")").then_some(value);
        }
        if self.eat(b"n") {
            return Some(Some(self.n));
        }
        let digits = self.rest.iter().take_while(|c| c.is_ascii_digit()).count();
        let number = std::str::from_utf8(&self.rest[..digits]).ok()?.parse().ok()?;
        self.rest = &self.rest[digits..];
        Some(Some(number))
    }
}

/// A piece of a C format.
#[derive(Debug, PartialEq)]
enum Piece<'a> {
    Text(&'a [u8]),
    /// A conversion, with the number of its argument in the list of the C
    /// function, from 0. Widths and precisions given by `*` count as well.
    Conversion(usize),
}

/// Takes a C format apart. A "%" that starts no conversion is text.
fn pieces(format: &[u8]) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let (mut start, mut at, mut next) = (0, 0, 0);
    while let Some(pos) = format[at..].iter().position(|&c| c == b'%') {
        let percent = at + pos;
        let rest = &format[percent + 1..];
        if rest.first() == Some(&b'%') {
            // The second one is part of the next text.
            out.push(Piece::Text(&format[start..percent]));
            start = percent + 1;
            at = percent + 2;
            continue;
        }
        at = percent + 1;
        let Some((len, stars, number)) = conversion(rest) else { continue };
        out.push(Piece::Text(&format[start..percent]));
        out.push(Piece::Conversion(number.unwrap_or(next + stars)));
        next += stars + 1;
        at += len;
        start = at;
    }
    out.push(Piece::Text(&format[start..]));
    out.retain(|p| *p != Piece::Text(b""));
    out
}

/// The length of a conversion after its "%", how many `*` it has, and the
/// number of its argument if that is given.
fn conversion(format: &[u8]) -> Option<(usize, usize, Option<usize>)> {
    let digits = |at: usize| format[at..].iter().take_while(|c| c.is_ascii_digit()).count();
    let (mut at, mut stars, mut number) = (0, 0, None);
    let n = digits(0);
    if n > 0 && format.get(n) == Some(&b'$') {
        number = Some(std::str::from_utf8(&format[..n]).ok()?.parse::<usize>().ok()?.checked_sub(1)?);
        at = n + 1;
    }
    at += format[at..].iter().take_while(|c| b"-+ #0'".contains(c)).count();
    let mut size = |at: &mut usize| {
        if format.get(*at) == Some(&b'*') {
            stars += 1;
            *at += 1;
            let n = digits(*at);
            if n > 0 && format.get(*at + n) == Some(&b'$') {
                *at += n + 1;
            }
        } else {
            *at += digits(*at);
        }
    };
    size(&mut at);
    if format.get(at) == Some(&b'.') {
        at += 1;
        size(&mut at);
    }
    // msgfmt leaves this in plurals, since only the singular is looked up.
    if format[at..].starts_with(b"<PRI") {
        let len = format[at..].iter().position(|&c| c == b'>')?;
        return Some((at + len + 1, stars, number));
    }
    at += format[at..].iter().take_while(|c| b"hljztqL".contains(c)).count();
    b"diouxXeEfFgGaAcsp".contains(format.get(at)?).then_some((at + 1, stars, number))
}

/// The text of a C format, with [`ARG`] for each conversion.
fn key_of_format(format: &[u8]) -> Vec<u8> {
    if !format.contains(&b'%') {
        return format.to_vec();
    }
    let mut key = Vec::with_capacity(format.len());
    for piece in pieces(format) {
        match piece {
            Piece::Text(text) => key.extend_from_slice(text),
            Piece::Conversion(_) => key.push(ARG),
        }
    }
    key
}

impl Msg<'_> {
    pub(crate) fn untranslated(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, text) in self.text.split(char::from(ARG)).enumerate() {
            if let Some(arg) = i.checked_sub(1).and_then(|i| self.args.get(i)) {
                crate::strbuf::addf(&mut out, *arg);
            }
            out.extend_from_slice(text.as_bytes());
        }
        out
    }

    /// Fills in a translation. `None` if its conversions do not fit.
    fn fill(&self, msgid: &[u8], translation: &[u8]) -> Option<Vec<u8>> {
        let numbers = |p: &Piece<'_>| if let Piece::Conversion(n) = p { Some(*n) } else { None };
        let known: Vec<usize> = pieces(msgid).iter().filter_map(numbers).collect();
        if known.len() != self.args.len() {
            return None;
        }
        let mut out = Vec::new();
        for piece in pieces(translation) {
            match piece {
                Piece::Text(text) => out.extend_from_slice(text),
                Piece::Conversion(number) => {
                    let i = known.iter().position(|&n| n == number)?;
                    crate::strbuf::addf(&mut out, self.args[i]);
                }
            }
        }
        Some(out)
    }

    fn lookup(&self) -> Option<Vec<u8>> {
        let (entry, format) = find(self.text.as_bytes(), None)?;
        self.fill(entry.singular(), &format)
    }

    /// The message and its C format, both translated.
    pub(crate) fn translate(&self) -> Vec<u8> {
        // A report of nothing but arguments only passes on other text.
        let words = self.text.bytes().any(|c| c.is_ascii_alphabetic());
        words.then(|| self.lookup()).flatten().unwrap_or_else(|| self.untranslated())
    }
}

/// Text in the charset of the locale. Formatting it is lossless, see
/// [`crate::usage::b`].
#[derive(Debug)]
pub struct Translated(pub Vec<u8>);

impl fmt::Display for Translated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::usage::b(&self.0).fmt(f)
    }
}

impl From<Translated> for Vec<u8> {
    fn from(text: Translated) -> Vec<u8> {
        text.0
    }
}

impl AsRef<[u8]> for Translated {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

pub fn tr_msg(msg: &Msg<'_>) -> Translated {
    Translated(msg.lookup().unwrap_or_else(|| msg.untranslated()))
}

/// `ngettext()`. Both messages have the same arguments.
/// The format of a message as the C function gets it, for trace2.
pub(crate) fn recorded_format(format: &str, translated: bool) -> Vec<u8> {
    // By its own msgid, as others can have the same key.
    let found = if translated { find(format.as_bytes(), None) } else { None };
    of_platform(found.as_ref().map_or(format.as_bytes(), |(_, f)| f))
}

/// Writes "%ju" and "%llu" as the macros of `<inttypes.h>` do.
fn of_platform(format: &[u8]) -> Vec<u8> {
    let long = cfg!(all(target_pointer_width = "64", not(target_vendor = "apple")));
    let mut out = Vec::with_capacity(format.len());
    let mut at = 0;
    while let Some(pos) = format[at..].iter().position(|&c| c == b'%') {
        let percent = at + pos;
        out.extend_from_slice(&format[at..=percent]);
        at = percent + 1;
        match conversion(&format[at..]) {
            Some((len, ..)) if long => {
                let conversion = &format[at..at + len];
                let size = conversion.iter().position(|c| b"jl".contains(c)).unwrap_or(len);
                let kind = conversion.iter().rposition(|c| b"jl".contains(c)).map_or(len, |p| p + 1);
                out.extend_from_slice(&conversion[..size]);
                out.extend((size < kind).then_some(b'l'));
                out.extend_from_slice(&conversion[kind..]);
                at += len;
            }
            None if format.get(at) == Some(&b'%') => {
                out.push(b'%');
                at += 1;
            }
            _ => {}
        }
    }
    out.extend_from_slice(&format[at..]);
    out
}

/// `trn_msg()` for a report, with the format for trace2.
pub(crate) fn plural(n: u64, one: &Msg<'_>, many: &Msg<'_>) -> (Vec<u8>, Vec<u8>) {
    let text = trn_msg(n, one, many).0;
    let format = match find(one.text.as_bytes(), Some(n)) {
        Some((_, format)) => of_platform(&format),
        None => of_platform(if n == 1 { one.format } else { many.format }.as_bytes()),
    };
    (text, format)
}

pub fn trn_msg(n: u64, one: &Msg<'_>, many: &Msg<'_>) -> Translated {
    if let Some((entry, format)) = find(one.text.as_bytes(), Some(n)) {
        // The plural is the one that has all arguments.
        let plural = entry.msgid.split(|&c| c == 0).nth(1).unwrap_or(entry.singular());
        if let Some(text) = many.fill(plural, &format) {
            return Translated(text);
        }
    }
    Translated(if n == 1 { one } else { many }.untranslated())
}

/// `_("...")` for a format with its arguments. The result can be printed.
#[macro_export]
macro_rules! tr {
    ($fmt:literal $(, $a:expr)* $(,)?) => {
        $crate::gettext::message!(($crate::gettext::tr_msg) () ($crate::gettext::Msg) $fmt $(, $a)*)
    };
}

/// `format_args!()`, which translates a format that is marked as in C:
/// `fmt!(_("cannot open {}"), b(path))`. The macros that print or append text
/// use it, so that `printf!(_("..."), ...)` works as well.
#[macro_export]
macro_rules! fmt {
    (_($fmt:literal) $($a:tt)*) => { format_args!("{}", $crate::tr!($fmt $($a)*)) };
    ($($a:tt)*) => { format_args!($($a)*) };
}

/// `Q_("...", "...", n)` for formats with their arguments:
/// `trn!(n, "one file", "{} files", n)`. The singular may leave arguments out.
#[macro_export]
macro_rules! trn {
    ($n:expr, $one:literal, $many:literal $(, $a:expr)* $(,)?) => {
        $crate::gettext::message!(
            ($crate::gettext::trn_msg) ($n,) ($crate::gettext::Msg) $one $many $(, $a)*
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn number(n: usize, big_endian: bool) -> [u8; 4] {
        if big_endian { (n as u32).to_be_bytes() } else { (n as u32).to_le_bytes() }
    }

    fn mo(messages: &[(&[u8], &[u8])], big_endian: bool) -> Vec<u8> {
        let n = messages.len();
        let texts = 28 + 16 * n;
        let mut out: Vec<u8> =
            [0x9504_12de, 0, n, 28, 28 + 8 * n, 0, texts].into_iter().flat_map(|v| number(v, big_endian)).collect();
        let mut text = Vec::new();
        for s in messages.iter().map(|m| m.0).chain(messages.iter().map(|m| m.1)) {
            out.extend(number(s.len(), big_endian));
            out.extend(number(texts + text.len(), big_endian));
            text.extend_from_slice(s);
            text.push(0);
        }
        out.extend(text);
        out
    }

    const HEADER: (&[u8], &[u8]) =
        (b"", b"Content-Type: text/plain; charset=UTF-8\nPlural-Forms: nplurals=2; plural=(n > 1);\n");

    fn original(msg: &Msg<'_>) -> Vec<u8> {
        msg.untranslated()
    }

    macro_rules! msg {
        ($f:expr, $fmt:literal $(, $a:expr)*) => { message!(($f) () (Msg) $fmt $(, $a)*) };
    }

    #[test]
    fn formats_are_taken_apart() {
        let (name, width) = ("x", 5);
        assert_eq!(
            msg!(
                original,
                "a {{b}} 100% \u{e9}\
             c"
            ),
            "a {b} 100% \u{e9}c".as_bytes()
        );
        assert_eq!(msg!(original, r#"raw \n "{}""#, 1), b"raw \\n \"1\"");
        assert_eq!(msg!(original, "{}{name}{:03}{0}", 1, 2), b"1x0021");
        assert_eq!(msg!(original, "[{name:>width$}] [{:<1$}] [{:.*}]", 7, 3, 2.0625), b"[    x] [7  ] [2.062]");
        assert_eq!(msg!(original, "[{:>1$}] {v:?} {v:w$}", 7, 4, v = "q", w = 2), b"[   7] \"q\" q ");
        assert_eq!(msg!(original, "{:#o} {}", 8, crate::usage::b(b"\xff\xe9")), b"0o10 \xff\xe9");
    }

    #[test]
    fn arguments_are_evaluated_once_and_in_order() {
        let calls = RefCell::new(Vec::new());
        let arg = |n: i32| {
            calls.borrow_mut().push(n);
            n
        };
        assert_eq!(msg!(original, "{1} {0} {1} {2}", arg(1), arg(2), arg(3)), b"2 1 2 3");
        assert_eq!(*calls.borrow(), [1, 2, 3]);
    }

    #[test]
    fn keys_of_both_kinds_of_formats_agree() {
        let key = |msg: &Msg<'_>| msg.text.as_bytes().to_vec();
        assert_eq!(msg!(key, "{}% of '{}' at {}", 1, 2, 3), key_of_format(b"%d%% of '%.*s' at %08lx"));
        assert_eq!(key_of_format(b"100% (x) %-*s%1$s"), b"100% (x) \x01\x01");
        assert_eq!(key_of_format(b"%(refname) 5%"), b"%(refname) 5%");
        assert_eq!(key_of_format(b"%5<PRIuMAX> files"), b"\x01 files");
        assert_eq!(pieces(b"%.*s%d"), [Piece::Conversion(1), Piece::Conversion(2)]);
    }

    #[test]
    fn translations_reorder_arguments() {
        let fill = |id: &'static str, to: &'static str| move |msg: &Msg<'_>| msg.fill(id.as_bytes(), to.as_bytes());
        assert_eq!(msg!(fill("%s in %d", "%2$d: %1$s 1%%"), "{} in {}", "a", 2).unwrap(), b"2: a 1%");
        // The precision is an argument in C.
        assert_eq!(msg!(fill("%.*s in %s", "%3$s: %2$.*1$s"), "{} in {}", "a", "b").unwrap(), b"b: a");
        assert_eq!(msg!(fill("%s in %d", "%s %s %s"), "{} in {}", "a", 2), None);
        assert_eq!(msg!(fill("%s in %d", "%9$s"), "{} in {}", "a", 2), None);
        assert_eq!(msg!(fill("%s in %d", "nothing"), "{} in {}", "a", 2).unwrap(), b"nothing");
    }

    #[test]
    fn plural_expressions() {
        let forms = |e: &str| (0..12).map(|n| eval_plural(e.as_bytes(), n).unwrap().to_string()).collect::<String>();
        assert_eq!(forms("n != 1"), "101111111111");
        assert_eq!(forms(" n<=1 ?0 : 1"), "001111111111");
        let polish = "(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2)";
        assert_eq!(forms(polish), "201112222222");
        assert_eq!(forms("!(n - 3) * 2"), "000200000000");
        assert_eq!(forms("n && 6 / n > 2"), "011000000000");
        for bad in ["", "n +", "1 / 0", "n ? 1", "(n", "x", "n n", "99999999999999999999999"] {
            assert_eq!(eval_plural(bad.as_bytes(), 0), None, "{bad}");
        }
        assert_eq!(eval_plural("(".repeat(100_000).as_bytes(), 0), None);
        assert_eq!(eval_plural("!".repeat(100_000).as_bytes(), 0), None);
    }

    #[test]
    fn catalogues() {
        for big_endian in [false, true] {
            let data = mo(&[HEADER, (b"%d file\0%d files", b"%d fichier\0%d fichiers"), (b"empty", b"")], big_endian);
            let catalogue = Catalogue::parse(&data).unwrap();
            assert_eq!((&catalogue.charset[..], &catalogue.plural[..]), (&b"UTF-8"[..], &b"(n > 1)"[..]));
            let form = |n| catalogue.messages[1].msgstr.split(|&c| c == 0).nth(n).unwrap();
            assert_eq!(form(1), b"%d fichiers");
            assert_eq!(catalogue.entries[&b"\x01 file"[..]], 1);
            assert_eq!(catalogue.entries[&b"%d file"[..]], 1);
            assert!(catalogue.find(b"empty", None).is_none());
        }
    }

    #[test]
    fn formats_for_trace2() {
        assert_eq!(c_format!("100% {{x}} '{}' {name} {:>3}"), "100%% {x} '%s' %s %s");
        assert_eq!(c_format!("file {} has only {} lines"), "file %s has only %lu lines");
        // Other files have "%d" and "%.*s".
        assert_eq!(c_format!("invalid command '{}'"), "invalid command '%s'");
        let format = |msg: &Msg<'_>| msg.format;
        assert_eq!(msg!(format, "file {} has only {} lines", 1, 2), "file %s has only %lu lines");
        let long = cfg!(all(target_pointer_width = "64", not(target_vendor = "apple")));
        let expected = if long { "%08lx %lu %% %-5s %d" } else { "%08jx %llu %% %-5s %d" };
        assert_eq!(of_platform(b"%08jx %llu %% %-5s %d"), expected.as_bytes());
    }

    #[test]
    fn outdated_messages_are_not_used() {
        let old = b"Finding commits for commit graph in %d pack";
        let now = b"Finding commits for commit graph in %ju pack";
        for (msgid, found) in [(&old[..], false), (now, true)] {
            let catalogue = Catalogue::parse(&mo(&[HEADER, (msgid, b"x")], false)).unwrap();
            assert_eq!(catalogue.find(&key_of_format(msgid), None).is_some(), found);
        }
    }

    #[test]
    fn system_dependent_strings() {
        // "%<PRIuMAX> x" -> "x %<PRIuMAX>"
        let mut data: Vec<u8> = Vec::new();
        let mut push = |values: &[usize]| values.iter().for_each(|&v| data.extend(number(v, false)));
        // The header, up to 48; the segment names; the two tables; the strings.
        push(&[0x9504_12de, 1, 0, 48, 48, 0, 48, 1, 48, 1, 56, 60]);
        push(&[8, 104, 64, 84]);
        push(&[112, 1, 0, 3, u32::MAX as usize]);
        push(&[116, 3, 0, 1, u32::MAX as usize]);
        assert_eq!(data.len(), 104);
        data.extend_from_slice(b"PRIuMAX\0% x\0x %\0");
        let catalogue = Catalogue::parse(&data).unwrap();
        let (msgid, msgstr) = (b"%ju x".to_vec(), b"x %ju".to_vec());
        assert_eq!(catalogue.messages, [Entry { msgid, msgstr }]);
    }

    #[test]
    fn damaged_catalogues_do_no_harm() {
        let data = mo(&[HEADER, (b"%d file\0%d files", b"%d fichier\0%d fichiers"), (b"a", b"b")], false);
        let probe = |data: &[u8]| {
            if let Some(catalogue) = Catalogue::parse(data) {
                for key in [&b"\x01 file"[..], b"a", b""] {
                    for n in [None, Some(0), Some(u64::MAX)] {
                        let _ = catalogue.find(key, n);
                    }
                }
            }
        };
        for len in 0..data.len() {
            probe(&data[..len]);
        }
        for at in 0..data.len() {
            for value in [0, 1, 0x25, 0x7f, 0x80, 0xff] {
                let mut data = data.clone();
                data[at] = value;
                probe(&data);
                // The same as a file with system-dependent strings.
                data[4] = 1;
                probe(&data);
            }
        }
    }

    #[test]
    fn names_of_locales() {
        let names = |n: &str| {
            expand_locale(n.as_bytes()).iter().map(|n| String::from_utf8_lossy(n).into_owned()).collect::<Vec<_>>()
        };
        assert_eq!(names("is"), ["is"]);
        assert_eq!(names("pt_BR.UTF-8"), ["pt_BR.UTF-8", "pt_BR.utf8", "pt_BR", "pt.UTF-8", "pt.utf8", "pt"]);
        assert_eq!(names("ca@valencia"), ["ca@valencia", "ca"]);
        assert_eq!(names("de.8859-1"), ["de.8859-1", "de.iso88591", "de"]);
    }
}
