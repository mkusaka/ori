use fori_core::{Error, Result};
use fori_repo::{Attribute, Config, Resolved};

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
pub(crate) fn normalize(
    config: &Config,
    attrs: &Resolved<'_>,
    data: &mut Vec<u8>,
    writing: Option<&[u8]>,
    indexed: impl FnOnce() -> Result<bool>,
) -> Result<()> {
    let input = config.get("core.autocrlf").is_some_and(|v| v.eq_ignore_ascii_case(b"input"));
    let auto = !input && config.boolean("core.autocrlf", false)?;
    let mode = action(attrs.get(b"text")).or_else(|| action(attrs.get(b"crlf")));
    let eol = match attrs.get(b"eol") {
        Attribute::Value(b"lf") => Some(false),
        Attribute::Value(b"crlf") => Some(true),
        _ => None,
    };
    let mode = mode.unwrap_or(if eol.is_some() {
        Text::Force
    } else if auto || input {
        Text::Auto
    } else {
        Text::Binary
    });
    if !matches!(mode, Text::Binary) {
        let s = stats(data);
        let detect = matches!(mode, Text::Auto);
        if !(detect && s.binary) {
            let convert = s.crlf && (!detect || !indexed()?);
            let checkout = eol.unwrap_or(
                !matches!(mode, Text::Input)
                    && (auto || !input && config.get("core.eol").is_some_and(|v| v.eq_ignore_ascii_case(b"crlf"))),
            );
            let unsafe_change = convert && !checkout || s.lf && checkout && (!detect || !s.crlf || convert);
            if unsafe_change && let Some(name) = writing {
                if config.raw("core.safecrlf").is_none()
                    || config.get("core.safecrlf").is_some_and(|v| v.eq_ignore_ascii_case(b"warn"))
                {
                    use std::io::Write;
                    let (old, new) = if checkout { ("LF", "CRLF") } else { ("CRLF", "LF") };
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "warning: in the working copy of '{}', {old} will be replaced by {new} the next time Git touches it",
                        String::from_utf8_lossy(name)
                    );
                } else if config.boolean("core.safecrlf", false)? {
                    return Err(Error::invalid("irreversible line ending conversion"));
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
