use fori_core::{Error, Result};
use fori_repo::{Attribute, Conversion, Resolved, SafeCrlf};

#[derive(Default)]
struct Stats {
    crlf: bool,
    lf: bool,
    binary: bool,
}
fn stats(data: &[u8]) -> Stats {
    let mut s = Stats::default();
    let mut printable = 0usize;
    let mut control = 0usize;
    let mut bytes = data.strip_suffix(&[26]).unwrap_or(data).iter().peekable();
    while let Some(&b) = bytes.next() {
        match b {
            b'\r' if bytes.next_if_eq(&&b'\n').is_some() => s.crlf = true,
            b'\n' => s.lf = true,
            0 | b'\r' => s.binary = true,
            8 | 9 | 12 | 27 => printable += 1,
            1..=31 | 127 => control += 1,
            _ => printable += 1,
        }
    }
    s.binary |= printable >> 7 < control;
    s
}
/// The ls-files --eol vocabulary, before applying any conversion.
pub fn eol_info(data: &[u8]) -> &'static str {
    let s = stats(data);
    match (s.binary, s.lf, s.crlf) {
        (true, _, _) => "-text",
        (_, true, true) => "mixed",
        (_, true, false) => "lf",
        (_, false, true) => "crlf",
        _ => "none",
    }
}
pub(crate) fn contains_crlf(data: &[u8]) -> bool {
    let s = stats(data);
    s.crlf && !s.binary
}
fn ident(data: &mut Vec<u8>) {
    let mut read = 0;
    let mut write = 0;
    while let Some(tail) = data.get(read..) {
        let Some(pos) = memchr::memmem::find(tail, b"$Id:") else { break };
        let start = read + pos;
        let content = start + 4;
        let Some(rest) = data.get(content..) else { break };
        let Some(i) = memchr::memchr2(b'$', b'\n', rest) else { break };
        let end = content + i;
        if rest.get(i) == Some(&b'$') {
            data.copy_within(read..start + 3, write);
            write += pos + 3;
            read = end
        } else {
            data.copy_within(read..end, write);
            write += end - read;
            read = end
        }
    }
    let len = data.len();
    data.copy_within(read..len, write);
    data.truncate(write + (len - read));
}
#[derive(Clone, Copy)]
enum Text {
    Auto,
    Force,
    Input,
    Binary,
}
fn action(attr: Attribute<'_>) -> Option<Text> {
    match attr {
        Attribute::Unset => Some(Text::Binary),
        Attribute::Set => Some(Text::Force),
        Attribute::Value(b"auto") => Some(Text::Auto),
        Attribute::Value(b"input") => Some(Text::Input),
        _ => None,
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckoutEol {
    Off,
    Force,
    Auto,
}
impl CheckoutEol {
    pub fn select(config: &Conversion, attrs: &Resolved<'_>) -> Self {
        line_endings(config, attrs).1
    }
    pub fn convert(self, data: &[u8]) -> bool {
        match self {
            Self::Off => false,
            Self::Force => memchr::memchr(b'\n', data).is_some(),
            Self::Auto => {
                let s = stats(data);
                s.lf && !s.crlf && !s.binary
            }
        }
    }
}
/// Report the explicit attribute action, not the core.autocrlf fallback.
pub fn eol_attr(attrs: &Resolved<'_>) -> &'static str {
    let mode = action(attrs.get(b"text")).or_else(|| action(attrs.get(b"crlf")));
    match (mode, attrs.get(b"eol")) {
        (Some(Text::Binary), _) => "-text",
        (Some(Text::Auto), Attribute::Value(b"lf")) => "text=auto eol=lf",
        (Some(Text::Auto), Attribute::Value(b"crlf")) => "text=auto eol=crlf",
        (Some(Text::Auto), _) => "text=auto",
        (_, Attribute::Value(b"crlf")) => "text eol=crlf",
        (_, Attribute::Value(b"lf")) | (Some(Text::Input), _) => "text eol=lf",
        (Some(Text::Force), _) => "text",
        (None, _) => "",
    }
}
fn line_endings(config: &Conversion, attrs: &Resolved<'_>) -> (Text, CheckoutEol) {
    let mode = action(attrs.get(b"text")).or_else(|| action(attrs.get(b"crlf")));
    let eol = match attrs.get(b"eol") {
        Attribute::Value(b"lf") => Some(false),
        Attribute::Value(b"crlf") => Some(true),
        _ => None,
    };
    let mode = mode.unwrap_or(if eol.is_some() {
        Text::Force
    } else if config.auto || config.input {
        Text::Auto
    } else {
        Text::Binary
    });
    let checkout = if matches!(mode, Text::Binary) || !eol.unwrap_or(!matches!(mode, Text::Input) && config.crlf) {
        CheckoutEol::Off
    } else if matches!(mode, Text::Auto) {
        CheckoutEol::Auto
    } else {
        CheckoutEol::Force
    };
    (mode, checkout)
}
pub(crate) fn normalize(
    config: &Conversion,
    attrs: &Resolved<'_>,
    data: &mut Vec<u8>,
    writing: Option<&[u8]>,
    keep_crlf: bool,
    indexed: impl FnOnce() -> Result<bool>,
) -> Result<()> {
    let (mode, checkout) = line_endings(config, attrs);
    if !keep_crlf && !matches!(mode, Text::Binary) {
        let s = stats(data);
        let detect = matches!(mode, Text::Auto);
        if !(detect && s.binary) {
            let convert = s.crlf && (!detect || !indexed()?);
            let checkout = checkout != CheckoutEol::Off;
            let unsafe_change = convert && !checkout || s.lf && checkout && (!detect || !s.crlf || convert);
            if unsafe_change && let Some(name) = writing {
                let (old, new) = if checkout { ("LF", "CRLF") } else { ("CRLF", "LF") };
                if config.safe == SafeCrlf::Warn {
                    use std::io::Write;
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "warning: in the working copy of '{}', {old} will be replaced by {new} the next time Git touches it",
                        String::from_utf8_lossy(name)
                    );
                } else if config.safe == SafeCrlf::Reject {
                    return Err(Error::invalid(format!(
                        "{old} would be replaced by {new} in {}",
                        String::from_utf8_lossy(name)
                    )));
                }
            }
            if convert {
                let mut write = 0;
                for i in 0..data.len() {
                    let c = data[i];
                    if c != b'\r' || data.get(i + 1) != Some(&b'\n') {
                        data[write] = c;
                        write += 1
                    }
                }
                data.truncate(write)
            }
        }
    }
    if attrs.get(b"ident") == Attribute::Set {
        ident(data)
    }
    Ok(())
}
