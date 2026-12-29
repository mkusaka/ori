use crate::{ExitStatus, output_error};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[derive(Clone, Copy, Default)]
enum Place {
    Start,
    Before,
    After,
    #[default]
    End,
}
#[derive(Clone, Copy, Default)]
enum Existing {
    Add,
    Replace,
    Different,
    #[default]
    Neighbor,
    Skip,
}
#[derive(Clone, Copy, Default)]
struct Policy {
    place: Place,
    existing: Existing,
    skip_missing: bool,
}
impl Policy {
    fn set(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        let bad = || Error::invalid("invalid trailer policy");
        match (key, value.to_ascii_lowercase().as_slice()) {
            (b"where", v) => {
                self.place = match v {
                    b"start" => Place::Start,
                    b"end" => Place::End,
                    b"before" => Place::Before,
                    b"after" => Place::After,
                    _ => return Err(bad()),
                }
            }
            (b"ifexists" | b"if-exists", v) => {
                self.existing = match v {
                    b"add" => Existing::Add,
                    b"replace" => Existing::Replace,
                    b"donothing" => Existing::Skip,
                    b"addifdifferent" => Existing::Different,
                    b"addifdifferentneighbor" => Existing::Neighbor,
                    _ => return Err(bad()),
                }
            }
            (b"ifmissing" | b"if-missing", v) => {
                self.skip_missing = match v {
                    b"add" => false,
                    b"donothing" => true,
                    _ => return Err(bad()),
                }
            }
            _ => return Err(bad()),
        }
        Ok(())
    }
}
struct Options<'a> {
    trim: bool,
    only: bool,
    unfold: bool,
    no_divider: bool,
    separators: &'a [u8],
    comment: &'a [u8],
    aliases: Vec<(&'a [u8], &'a [u8])>,
    rules: Vec<(&'a [u8], &'a [u8], &'a [u8])>,
    add: Vec<(&'a [u8], Policy)>,
}

fn configured(config: &Config) -> Result<(Options<'_>, Policy)> {
    let mut o = Options {
        trim: false,
        only: false,
        unfold: false,
        no_divider: false,
        separators: b":",
        comment: b"#",
        aliases: Vec::new(),
        rules: Vec::new(),
        add: Vec::new(),
    };
    let mut default = Policy::default();
    for (_, key, value) in config.entries() {
        if matches!(key, b"core.commentchar" | b"core.commentstring") {
            let v = value
                .filter(|v| !v.is_empty() && !v.contains(&b'\n'))
                .ok_or_else(|| Error::invalid("invalid comment prefix"))?;
            if !v.eq_ignore_ascii_case(b"auto") {
                o.comment = v;
            }
        }
        let Some(key) = key.strip_prefix(b"trailer.") else { continue };
        let value = value.ok_or_else(|| Error::invalid("missing trailer setting"))?;
        match key {
            b"separators" if !value.is_empty() => o.separators = value,
            b"where" | b"ifexists" | b"ifmissing" => default.set(key, value)?,
            _ => {
                let Some(dot) = key.iter().rposition(|&b| b == b'.') else {
                    return Err(Error::unsupported("trailer configuration"));
                };
                let (alias, suffix) = key.split_at(dot);
                match suffix {
                    b".key" => o.aliases.push((alias, value)),
                    b".where" | b".ifexists" | b".ifmissing" => o.rules.push((alias, &suffix[1..], value)),
                    _ => return Err(Error::unsupported("trailer configuration")),
                }
            }
        }
    }
    Ok((o, default))
}

/// Check for unsupported policies (notably external commands) without reading
/// the commit message, which may not exist until after the pre-commit hook.
pub(crate) fn check_commit(config: &Config) -> Result<()> {
    configured(config).map(|_| ())
}

/// Apply commit's --trailer arguments in memory using the same config snapshot.
pub(crate) fn commit(config: &Config, args: &[Vec<u8>], message: &mut Vec<u8>) -> Result<()> {
    let (mut opts, default) = configured(config)?;
    opts.no_divider = true;
    for arg in args {
        opts.add.push((arg, opts.policy(arg, default)?));
    }
    process(&opts, std::mem::take(message), message)
}

pub(super) fn run(config: &Config, cwd: &Path, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    let (mut o, default) = configured(config)?;
    let mut overrides = [None; 3];
    let mut only_input = false;
    let mut files = Vec::new();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                files.extend(args);
                break;
            }
            b"--trim-empty" => o.trim = true,
            b"--only-trailers" => o.only = true,
            b"--only-input" => only_input = true,
            b"--parse" => {
                only_input = true;
                o.unfold = true;
                o.only = true;
            }
            b"--unfold" => o.unfold = true,
            b"--no-divider" => o.no_divider = true,
            b"--no-trailer" => o.add.clear(),
            b"--no-where" => overrides[0] = None,
            b"--no-if-exists" => overrides[1] = None,
            b"--no-if-missing" => overrides[2] = None,
            b"--in-place" => return Err(Error::unsupported("in-place trailer editing")),
            _ if arg.starts_with(b"--") => {
                let mut fields = arg.strip_prefix(b"--").unwrap_or_default().splitn(2, |&b| b == b'=');
                let key = fields.next().unwrap_or_default();
                let Some(value) = fields.next().or_else(|| args.next()) else { return Ok(ExitStatus::Usage) };
                if key == b"trailer" {
                    let mut policy = o.policy(value, default)?;
                    for (key, value) in overrides.into_iter().flatten() {
                        policy.set(key, value)?;
                    }
                    o.add.push((value, policy));
                } else {
                    let slot = match key {
                        b"where" => 0,
                        b"if-exists" => 1,
                        b"if-missing" => 2,
                        _ => return Ok(ExitStatus::Usage),
                    };
                    if Policy::default().set(key, value).is_err() {
                        return Ok(ExitStatus::Usage);
                    }
                    overrides[slot] = Some((key, value));
                }
            }
            [b'-', ..] => return Ok(ExitStatus::Usage),
            _ => files.push(arg),
        }
    }
    if only_input && !o.add.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    if files.is_empty() {
        let mut data = Vec::new();
        io::stdin().lock().read_to_end(&mut data).map_err(|e| Error::io("read", "stdin", e))?;
        process(&o, data, out)?;
    } else {
        for name in files {
            let path = cwd.join(OsStr::from_bytes(name));
            process(&o, std::fs::read(&path).map_err(|e| Error::io("read", path, e))?, out)?;
        }
    }
    Ok(ExitStatus::Success)
}

#[derive(Clone, Copy)]
struct Field<'a> {
    key: &'a [u8],
    value: &'a [u8],
}
impl<'a> Options<'a> {
    fn policy(&self, arg: &'a [u8], mut policy: Policy) -> Result<Policy> {
        let name = self.field(arg, true).map_or_else(|| self.canonical(arg.trim_ascii()), |field| field.key);
        for &(alias, key, value) in &self.rules {
            if self.canonical(alias).eq_ignore_ascii_case(name) {
                policy.set(key, value)?;
            }
        }
        Ok(policy)
    }
    fn field(&self, line: &'a [u8], arg: bool) -> Option<Field<'a>> {
        let mut spaces = false;
        for (pos, &b) in line.iter().enumerate() {
            if self.separators.contains(&b) || arg && b == b'=' {
                let (key, value) = line.split_at(pos);
                if key.is_empty() || !spaces && value.starts_with(b"://") {
                    return None;
                }
                let (_, value) = value.split_first()?;
                return Some(Field { key: self.canonical(key.trim_ascii_end()), value: value.trim_ascii() });
            }
            if !spaces && (b.is_ascii_alphanumeric() || b == b'-') {
                continue;
            }
            if pos != 0 && matches!(b, b' ' | b'\t') {
                spaces = true;
            } else {
                break;
            }
        }
        None
    }
    fn canonical(&self, key: &'a [u8]) -> &'a [u8] {
        for &(alias, name) in self.aliases.iter().rev() {
            let end = name.iter().position(|c| self.separators.contains(c)).unwrap_or(name.len());
            if alias.eq_ignore_ascii_case(key)
                || name.get(..end).is_some_and(|v| v.trim_ascii_end().eq_ignore_ascii_case(key))
            {
                return name;
            }
        }
        key
    }
}

// Keep the trailing comments, blanks and diff out of the trailer parser.
fn bounds(o: &Options<'_>, data: &[u8]) -> (usize, usize) {
    let mut pos = 0;
    let mut end = 0;
    let mut paragraph = 0;
    let mut conflicts = false;
    let mut start = 0;
    for line in data.split_inclusive(|&c| c == b'\n') {
        if !o.no_divider && line.strip_prefix(b"---").and_then(|s| s.first()).is_some_and(u8::is_ascii_whitespace) {
            break;
        }
        if line
            .strip_prefix(o.comment)
            .is_some_and(|s| s.starts_with(b" ------------------------ >8 ------------------------"))
        {
            break;
        }
        pos += line.len();
        if line.starts_with(o.comment) {
            continue;
        }
        if line.trim_ascii().is_empty() {
            paragraph = pos;
        } else if line == b"Conflicts:\n" || conflicts && line.starts_with(b"\t") {
            conflicts = true;
        } else {
            conflicts = false;
            start = paragraph;
            end = pos;
        }
    }
    if start == 0 {
        return (end, end);
    }
    (start, end)
}

fn process(o: &Options<'_>, mut data: Vec<u8>, out: &mut dyn Write) -> Result<()> {
    if !data.is_empty() && !data.ends_with(b"\n") {
        data.push(b'\n');
    }
    let (mut start, end) = bounds(o, &data);
    let mut fields = Vec::new();
    let mut recognized = false;
    let mut trailers = 0usize;
    let block = data.get(start..end).ok_or_else(|| Error::invalid("invalid trailer section"))?;
    let mut lines = block.split_inclusive(|&b| b == b'\n').peekable();
    let mut rest = block;
    while let Some(line) = lines.next() {
        let mut len = line.len();
        let valid = o.field(line, false).is_some();
        if valid {
            while let Some(next) = lines.next_if(|s| matches!(s.first(), Some(b' ' | b'\t'))) {
                len += next.len();
            }
        }
        let (text, after) = rest.split_at_checked(len).ok_or_else(|| Error::invalid("invalid trailer length"))?;
        rest = after;
        if text.starts_with(o.comment) {
            continue;
        }
        if let Some(field) = o.field(text, false) {
            recognized |= text.starts_with(b"Signed-off-by: ") || o.aliases.iter().any(|(_, name)| *name == field.key);
            trailers += 1;
            fields.push(field);
        } else {
            if text.starts_with(b"(cherry picked from commit ") {
                recognized = true;
                trailers += 1;
            }
            fields.push(Field { key: b"", value: text });
        }
    }
    if trailers == 0 || trailers < fields.len() && (!recognized || trailers.saturating_mul(4) < fields.len()) {
        fields.clear();
        start = end;
    }
    for &(arg, policy) in &o.add {
        let field = o.field(arg, true).unwrap_or_else(|| Field { key: o.canonical(arg.trim_ascii()), value: b"" });
        if !field.key.is_empty() {
            insert(&mut fields, field, policy);
        }
    }
    let mut output = Vec::new();
    if !o.only {
        output.extend_from_slice(data.get(..start).ok_or_else(|| Error::invalid("invalid trailer start"))?);
        if start == end {
            output.push(b'\n');
        }
    }
    for field in fields {
        if field.key.is_empty() {
            if !o.only {
                output.extend_from_slice(field.value);
            }
            continue;
        }
        if o.trim && field.value.is_empty() {
            continue;
        }
        output.extend_from_slice(field.key);
        if !field.key.trim_ascii_end().last().is_some_and(|c| o.separators.contains(c)) {
            output.push(*o.separators.first().ok_or_else(|| Error::invalid("empty trailer separator"))?);
            output.push(b' ');
        }
        if o.unfold {
            for (i, line) in field.value.split(|&b| b == b'\n').enumerate() {
                if i != 0 {
                    output.push(b' ');
                }
                output.extend_from_slice(line.trim_ascii_start());
            }
        } else {
            output.extend_from_slice(field.value);
        }
        output.push(b'\n');
    }
    if !o.only {
        output.extend_from_slice(data.get(end..).ok_or_else(|| Error::invalid("invalid trailer end"))?);
    }
    out.write_all(&output).map_err(output_error)
}

fn insert<'a>(fields: &mut Vec<Field<'a>>, arg: Field<'a>, policy: Policy) {
    let forward = matches!(policy.place, Place::Start | Place::Before);
    // Trailer tokens match up to the shorter name, excluding trailing separators.
    let token_len = |key: &[u8]| key.iter().rposition(u8::is_ascii_alphanumeric).map_or(0, |i| i + 1);
    let len = token_len(arg.key);
    let same = |f: &Field<'_>| {
        let n = len.min(token_len(f.key));
        !f.key.is_empty() && f.key[..n].eq_ignore_ascii_case(&arg.key[..n])
    };
    let equal = |f: &Field<'_>| same(f) && f.value.eq_ignore_ascii_case(arg.value);
    let matched = if forward { fields.iter().position(same) } else { fields.iter().rposition(same) };
    let Some(index) = matched else {
        if !policy.skip_missing {
            if forward {
                fields.insert(0, arg);
            } else {
                fields.push(arg);
            }
        }
        return;
    };
    let mut at = match policy.place {
        Place::Start => 0,
        Place::Before => index,
        Place::After => index + 1,
        Place::End => fields.len(),
    };
    match policy.existing {
        Existing::Skip => return,
        Existing::Different if fields.iter().any(equal) => return,
        Existing::Neighbor => {
            let neighbor = if forward { fields.get(at) } else { at.checked_sub(1).and_then(|i| fields.get(i)) };
            if neighbor.is_some_and(equal) {
                return;
            }
        }
        Existing::Replace => {
            fields.remove(index);
            if index < at {
                at -= 1;
            }
        }
        _ => (),
    }
    fields.insert(at, arg);
}
