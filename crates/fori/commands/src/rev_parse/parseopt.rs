//! Shell option specifications. Borrow names and explanations from the
//! bounded input, and emit a command only after validating all options.
use crate::{ExitStatus, output_error};
use fori_core::{Error, Result};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
};

#[derive(Clone, Copy, PartialEq)]
enum Value {
    None,
    Required,
    Optional,
}
struct Switch<'a> {
    short: Option<u8>,
    long: &'a [u8],
    negate: bool,
    hidden: bool,
    value: Value,
    hint: &'a [u8],
    help: &'a [u8],
}
struct Spec<'a> {
    usage: Vec<&'a [u8]>,
    items: Vec<Switch<'a>>,
}
impl<'a> Spec<'a> {
    fn parse(input: &'a [u8]) -> Result<Self> {
        let mut lines = input.split(|&b| b == b'\n').map(|s| s.trim_ascii_end());
        let mut usage = Vec::new();
        loop {
            let line = lines.next().ok_or_else(|| Error::invalid("premature end of input"))?;
            if line == b"--" {
                break;
            }
            usage.push(line);
        }
        let mut items = Vec::new();
        for line in lines.filter(|l| !l.is_empty()) {
            let mut fields = line.splitn(2, u8::is_ascii_whitespace);
            let name = fields.next().unwrap_or_default();
            let mut item = Switch {
                short: None,
                long: b"",
                negate: true,
                hidden: false,
                value: Value::None,
                hint: b"",
                help: line.trim_ascii(),
            };
            if !name.is_empty()
                && let Some(help) = fields.next()
            {
                item.help = help.trim_ascii_start();
                let n = name.iter().position(|b| matches!(b, b'=' | b'?' | b'!' | b'*')).unwrap_or(name.len());
                let (names, mut flags) = name.split_at(n);
                if names.is_empty() {
                    return Err(Error::invalid("missing opt-spec before option flags"));
                }
                match names {
                    [short] => item.short = Some(*short),
                    [short, b',', long @ ..] => {
                        item.short = Some(*short);
                        item.long = long;
                    }
                    _ => item.long = names,
                }
                if names.iter().any(|b| !b.is_ascii_alphanumeric() && !matches!(b, b'-' | b'_' | b',' | b'.')) {
                    return Err(Error::invalid("invalid option name"));
                }
                while let Some((&flag, rest)) = flags.split_first() {
                    match flag {
                        b'=' => item.value = Value::Required,
                        b'?' => item.value = Value::Optional,
                        b'!' => item.negate = false,
                        b'*' => item.hidden = true,
                        _ => break,
                    }
                    flags = rest;
                }
                item.hint = flags;
            }
            items.push(item);
        }
        Ok(Self { usage, items })
    }
    fn help(&self, all: bool) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut description = false;
        for (i, line) in self.usage.iter().enumerate() {
            if line.is_empty() {
                description = true;
            } else {
                buf.extend_from_slice(if i == 0 {
                    b"usage: "
                } else if description {
                    b"    "
                } else {
                    b"   or: "
                });
                buf.extend_from_slice(line);
            }
            buf.push(b'\n');
        }
        buf.push(b'\n');
        let mut shown = false;
        for item in &self.items {
            if item.hidden && !all {
                continue;
            }
            if item.short.is_none() && item.long.is_empty() {
                if shown {
                    buf.push(b'\n');
                }
                buf.extend_from_slice(item.help);
                buf.push(b'\n');
                continue;
            }
            shown = true;
            item.describe(&mut buf, false);
            if item.negate && item.long.starts_with(b"no-") {
                item.describe(&mut buf, true);
            }
        }
        if shown {
            buf.push(b'\n');
        }
        buf
    }
    fn bad(&self, msg: &str) -> Result<ExitStatus> {
        let mut err = io::stderr().lock();
        writeln!(err, "error: {msg}").map_err(output_error)?;
        err.write_all(&self.help(false)).map_err(output_error)?;
        Ok(ExitStatus::Usage)
    }
    fn find(&self, name: &[u8]) -> std::result::Result<(&Switch<'a>, bool), String> {
        let mut candidate = None;
        for item in self.items.iter().filter(|s| !s.long.is_empty()) {
            if name == item.long {
                return Ok((item, false));
            }
            if item.negate
                && (name.strip_prefix(b"no-") == Some(item.long) || item.long.strip_prefix(b"no-") == Some(name))
            {
                return Ok((item, true));
            }
            for neg in [false, true] {
                if neg && !item.negate {
                    continue;
                }
                let matched = if neg {
                    b"no-".starts_with(name) || name.strip_prefix(b"no-").is_some_and(|n| item.long.starts_with(n))
                } else {
                    item.long.starts_with(name)
                };
                if !matched {
                    continue;
                }
                let display = |s: &Switch<'_>, negative| {
                    format!("--{}{}", if negative { "no-" } else { "" }, String::from_utf8_lossy(s.long))
                };
                if let Some(Ok((first, negative))) = candidate {
                    candidate = Some(Err(format!(
                        "ambiguous option: {} (could be {} or {})",
                        String::from_utf8_lossy(name),
                        display(first, negative),
                        display(item, neg)
                    )));
                } else if candidate.is_none() {
                    candidate = Some(Ok((item, neg)));
                }
            }
        }
        candidate.unwrap_or_else(|| Err(format!("unknown option `{}'", String::from_utf8_lossy(name))))
    }
}
impl Switch<'_> {
    fn describe(&self, out: &mut Vec<u8>, opposite: bool) {
        let start = out.len();
        out.extend_from_slice(b"    ");
        if let Some(short) = self.short
            && !opposite
        {
            out.extend_from_slice(&[b'-', short]);
            if !self.long.is_empty() {
                out.extend_from_slice(b", ");
            }
        }
        if !self.long.is_empty() {
            out.extend_from_slice(b"--");
            if self.negate && !self.long.starts_with(b"no-") {
                out.extend_from_slice(b"[no-]");
            }
            out.extend_from_slice(if opposite {
                self.long.strip_prefix(b"no-").unwrap_or(self.long)
            } else {
                self.long
            });
        }
        if self.value != Value::None {
            if self.value == Value::Required {
                out.push(b' ');
            } else {
                out.push(b'[');
                if !self.long.is_empty() {
                    out.push(b'=');
                }
            }
            if self.hint.is_empty() {
                out.extend_from_slice(b"...");
            } else {
                out.push(b'<');
                out.extend_from_slice(self.hint);
                out.push(b'>');
            }
            if self.value == Value::Optional {
                out.push(b']');
            }
        }
        let mut width = out.len().saturating_sub(start);
        if width >= 26 {
            out.push(b'\n');
            width = 0;
        }
        out.extend(std::iter::repeat_n(b' ', 26 - width));
        if opposite {
            out.extend_from_slice(b"opposite of --");
            out.extend_from_slice(self.long);
        } else {
            out.extend_from_slice(self.help);
        }
        out.push(b'\n');
    }
    fn emit(&self, buf: &mut Vec<u8>, neg: bool, value: Option<&[u8]>, stuck: bool) {
        let short = self.short.filter(|_| !neg && (!stuck || self.long.is_empty()));
        if let Some(c) = short {
            buf.extend_from_slice(&[b' ', b'-', c]);
        } else {
            buf.extend_from_slice(if neg { b" --no-" } else { b" --" });
            buf.extend_from_slice(self.long);
        }
        if let Some(v) = value {
            if !stuck {
                buf.push(b' ');
            } else if short.is_none() {
                buf.push(b'=');
            }
            quote(buf, v, true);
        }
    }
}
pub(super) fn quote(out: &mut Vec<u8>, word: &[u8], escape_bang: bool) {
    out.push(b'\'');
    for &byte in word {
        if byte == b'\'' || escape_bang && byte == b'!' {
            out.extend_from_slice(&[b'\'', b'\\', byte, b'\'']);
        } else {
            out.push(byte);
        }
    }
    out.push(b'\'');
}
pub(crate) fn run(args: &[OsString], out: &mut dyn Write) -> Result<ExitStatus> {
    let mut args = args.iter().map(|a| a.as_bytes());
    let (mut keep, mut stop, mut stuck) = (false, false, false);
    loop {
        match args.next() {
            Some(b"--keep-dashdash") => keep = true,
            Some(b"--stop-at-non-option") => stop = true,
            Some(b"--stuck-long") => stuck = true,
            Some(b"--") => break,
            _ => return Ok(ExitStatus::Usage),
        }
    }
    let mut input = Vec::new();
    const LIMIT: u64 = 4 * 1024 * 1024;
    io::stdin().lock().take(LIMIT + 1).read_to_end(&mut input).map_err(|e| Error::io("read options", "stdin", e))?;
    if input.len() as u64 > LIMIT {
        return Err(Error::invalid("option specification too large"));
    }
    let spec = Spec::parse(&input)?;
    let mut buf = b"set --".to_vec();
    let mut rest = Vec::new();
    while let Some(arg) = args.next() {
        if arg == b"--" {
            if keep {
                rest.push(arg);
            }
            rest.extend(args);
            break;
        }
        if !arg.starts_with(b"-") || arg == b"-" {
            rest.push(arg);
            if stop {
                rest.extend(args);
                break;
            }
            continue;
        }
        if matches!(arg, b"-h" | b"--help" | b"--help-all") {
            out.write_all(b"cat <<\\EOF\n")
                .and_then(|()| out.write_all(&spec.help(arg == b"--help-all")))
                .and_then(|()| out.write_all(b"EOF\nexit 0\n"))
                .map_err(output_error)?;
            return Ok(ExitStatus::Success);
        }
        if let Some(long) = arg.strip_prefix(b"--") {
            let mut split = long.splitn(2, |&b| b == b'=');
            let name = split.next().unwrap_or_default();
            let mut value = split.next();
            let (item, neg) = match spec.find(name) {
                Ok(pair) => pair,
                Err(msg) => return spec.bad(&msg),
            };
            if value.is_some() && (neg || item.value == Value::None) {
                return spec.bad("option takes no value");
            }
            if !neg && item.value == Value::Required && value.is_none() {
                value = args.next();
                if value.is_none() {
                    return spec.bad("option requires a value");
                }
            }
            item.emit(&mut buf, neg, value, stuck);
        } else {
            let mut letters = arg.strip_prefix(b"-").unwrap_or_default();
            while let Some((&letter, tail)) = letters.split_first() {
                let Some(item) = spec.items.iter().find(|s| s.short == Some(letter)) else {
                    return spec.bad(&format!("unknown switch `{}'", char::from(letter)));
                };
                let value = match item.value {
                    Value::None => None,
                    _ if !tail.is_empty() => Some(tail),
                    Value::Optional => None,
                    Value::Required => {
                        let Some(v) = args.next() else { return spec.bad("option requires a value") };
                        Some(v)
                    }
                };
                item.emit(&mut buf, false, value, stuck);
                if value.is_some() {
                    break;
                }
                letters = tail;
            }
        }
    }
    buf.extend_from_slice(b" --");
    for word in rest {
        buf.push(b' ');
        quote(&mut buf, word, true);
    }
    buf.push(b'\n');
    out.write_all(&buf).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
