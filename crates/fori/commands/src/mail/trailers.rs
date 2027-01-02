use crate::{ExitStatus, diff_tree::Destination, output_error};
use fori_core::{Error, Result};
use fori_repo::{Config, Scope};
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};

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
    commands: Vec<Driver<'a>>,
    cwd: Option<&'a Path>,
}

#[derive(Default)]
struct Driver<'a> {
    alias: &'a [u8],
    cmd: Option<&'a [u8]>,
    legacy: Option<&'a [u8]>,
}
impl Driver<'_> {
    fn run(&self, cwd: &Path, value: &[u8]) -> Result<Vec<u8>> {
        let program = self.cmd.or(self.legacy).ok_or_else(|| Error::invalid("missing trailer command"))?;
        let mut script = program.to_vec();
        if self.cmd.is_some() {
            script.extend_from_slice(b" \"$@\"");
        } else if let Some(i) = program.windows(4).position(|s| s == b"$ARG") {
            // Legacy .command substitutes into shell source. Never let message
            // bytes introduce shell syntax; .cmd passes the value as argv.
            if !value.iter().all(|b| b.is_ascii_alphanumeric() || b" _-./:@+".contains(b)) {
                return Err(Error::invalid("unsafe legacy trailer argument; use trailer.<key>.cmd"));
            }
            script.splice(i..i + 4, value.iter().copied());
        }
        let mut child = Command::new("/bin/sh");
        child
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .arg("-c")
            .arg(OsStr::from_bytes(&script))
            .arg(OsStr::from_bytes(program));
        if self.cmd.is_some() {
            child.arg(OsStr::from_bytes(value));
        }
        for name in crate::rev_parse::LOCAL_ENV.split(|&b| b == b'\n').filter(|name| !name.is_empty()) {
            child.env_remove(OsStr::from_bytes(name));
        }
        let result = fori_core::child::output(&mut child).map_err(|e| Error::io("run trailer command", cwd, e))?;
        if !result.status.success() {
            eprintln!("error: running trailer command '{}' failed", String::from_utf8_lossy(program));
            return Ok(Vec::new());
        }
        Ok(result.stdout.trim_ascii().to_vec())
    }
}
fn configured<'a>(config: &'a Config, cwd: Option<&'a Path>) -> Result<(Options<'a>, Policy)> {
    settings(config, cwd, false)
}

fn settings<'a>(config: &'a Config, cwd: Option<&'a Path>, read_only: bool) -> Result<(Options<'a>, Policy)> {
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
        commands: Vec::new(),
        cwd,
    };
    let mut default = Policy::default();
    for (source, key, value) in config.entries() {
        if matches!(key, b"core.commentchar" | b"core.commentstring") {
            let v = value
                .filter(|v| !v.is_empty() && !v.contains(&b'\n'))
                .ok_or_else(|| Error::invalid("invalid comment prefix"))?;
            if !v.eq_ignore_ascii_case(b"auto") {
                o.comment = v;
            }
        }
        let Some(key) = key.strip_prefix(b"trailer.") else { continue };
        // A signoff inspects existing fields only. Never configure a command or edit policy for it.
        if read_only
            && key != b"separators"
            && ![&b".key"[..], b".where", b".ifexists", b".ifmissing"].iter().any(|s| key.ends_with(s))
        {
            continue;
        }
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
                    b".cmd" | b".command" => {
                        if cwd.is_none() || !matches!(source.scope, Scope::System | Scope::Global | Scope::Command) {
                            return Err(Error::unsupported(
                                "trailer command outside protected configuration or supported command",
                            ));
                        }
                        let driver =
                            if let Some(i) = o.commands.iter().position(|c| c.alias.eq_ignore_ascii_case(alias)) {
                                &mut o.commands[i]
                            } else {
                                o.commands.push(Driver { alias, ..Driver::default() });
                                o.commands.last_mut().ok_or_else(|| Error::invalid("missing trailer command"))?
                            };
                        if suffix == b".cmd" {
                            driver.cmd = Some(value);
                        } else {
                            driver.legacy = Some(value);
                        }
                    }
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
    configured(config, None).map(|_| ())
}

/// Tag and replay have no command execution point in their publication plan.
pub(crate) fn commit(config: &Config, args: &[Vec<u8>], message: &mut Vec<u8>) -> Result<()> {
    record(config, None, args, Some(message))
}

/// Validate before hooks, then execute only when the final draft is ready.
pub(crate) fn record(
    config: &Config,
    root: Option<&Path>,
    args: &[Vec<u8>],
    message: Option<&mut Vec<u8>>,
) -> Result<()> {
    let (mut opts, default) = configured(config, root)?;
    opts.automatic(default)?;
    opts.no_divider = true;
    for arg in args {
        opts.add.push((arg, opts.policy(arg, default)?));
    }
    if let Some(message) = message {
        process(&opts, std::mem::take(message), message)?;
    }
    Ok(())
}

pub(super) fn run(
    repo: Option<&fori_repo::Repository>,
    config: &Config,
    cwd: &Path,
    out: &mut dyn Write,
    args: &[OsString],
) -> Result<ExitStatus> {
    let (mut o, default) = configured(config, Some(cwd))?;
    let mut in_place = false;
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
            b"--trim-empty" | b"--no-trim-empty" => o.trim = arg == b"--trim-empty",
            b"--only-trailers" | b"--no-only-trailers" => o.only = arg == b"--only-trailers",
            b"--only-input" | b"--no-only-input" => only_input = arg == b"--only-input",
            b"--parse" => {
                only_input = true;
                o.unfold = true;
                o.only = true;
            }
            b"--unfold" | b"--no-unfold" => o.unfold = arg == b"--unfold",
            b"--no-divider" | b"--divider" => o.no_divider = arg == b"--no-divider",
            b"--no-trailer" => o.add.clear(),
            b"--no-where" => overrides[0] = None,
            b"--no-if-exists" => overrides[1] = None,
            b"--no-if-missing" => overrides[2] = None,
            b"--in-place" | b"--no-in-place" => in_place = arg == b"--in-place",
            _ if arg.starts_with(b"--") => {
                let mut fields = arg.strip_prefix(b"--").unwrap_or_default().splitn(2, |&b| b == b'=');
                let key = fields.next().unwrap_or_default();
                if !matches!(key, b"trailer" | b"where" | b"if-exists" | b"if-missing") {
                    eprintln!("error: unknown option `{}'", String::from_utf8_lossy(&arg[2..]));
                    return crate::help::usage_error(b"interpret-trailers");
                }
                let Some(value) = fields.next().or_else(|| args.next()) else {
                    eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(key));
                    return Ok(ExitStatus::Usage);
                };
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
            [b'-', _, ..] => return Ok(ExitStatus::Usage),
            _ => files.push(arg),
        }
    }
    if only_input && !o.add.is_empty() {
        eprintln!("fatal: --trailer with --only-input does not make sense\n");
        return crate::help::usage_error(b"interpret-trailers");
    }
    if !only_input {
        o.automatic(default)?;
    }
    if in_place {
        if files.is_empty() {
            return Err(Error::invalid("no input file given for in-place editing"));
        }
        return edit(repo, cwd, &o, files);
    } else if files.is_empty() {
        let mut data = Vec::new();
        io::stdin().lock().read_to_end(&mut data).map_err(|e| Error::io("read", "stdin", e))?;
        process(&o, data, out)?;
    } else {
        for name in files {
            let path = cwd.join(OsStr::from_bytes(name));
            process(&o, std::fs::read(&path).map_err(|e| read_error(name, e))?, out)?;
        }
    }
    Ok(ExitStatus::Success)
}

fn read_error(name: &[u8], e: io::Error) -> Error {
    let reason = e.to_string();
    let reason = reason.split_once(" (os error").map_or(reason.as_str(), |(text, _)| text);
    Error::invalid(format!("could not read input file '{}': {reason}", String::from_utf8_lossy(name)))
}

fn edit(repo: Option<&fori_repo::Repository>, cwd: &Path, opts: &Options<'_>, files: Vec<&[u8]>) -> Result<ExitStatus> {
    let mut inputs = Vec::new();
    let mut indices = std::collections::HashMap::new();
    let mut images = Vec::new();
    let mut budget = crate::bounded::Budget::new(128 << 20);
    for name in files {
        let path = cwd.join(OsStr::from_bytes(name));
        let meta = path.symlink_metadata().map_err(|e| read_error(name, e))?;
        if meta.is_dir() {
            return Err(read_error(name, io::Error::from_raw_os_error(rustix::io::Errno::ISDIR.raw_os_error())));
        }
        if meta.mode() & 0o200 == 0 {
            eprintln!("error: file {} is not writable by user", String::from_utf8_lossy(name));
            return Ok(ExitStatus::Fatal);
        }
        budget.charge(usize::try_from(meta.len()).map_err(|_| Error::invalid("trailer input too large"))?)?;
        let mut data = Vec::new();
        let dest = Destination::for_edit(repo, cwd, name, &meta, &mut data)?;
        let index = *indices.entry((meta.dev(), meta.ino())).or_insert_with(|| {
            images.push((inputs.len(), data));
            images.len() - 1
        });
        inputs.push((dest, index));
    }
    // Repeated operands see earlier edits, but no file changes until every driver has returned.
    let mut results = crate::bounded::Budget::new(128 << 20);
    for (_, index) in &inputs {
        let image = &mut images[*index].1;
        process(opts, std::mem::take(image), image)?;
        results.charge(image.len())?;
    }
    for (dest, _) in &inputs {
        dest.verify()?;
    }
    for (first, image) in images {
        inputs[first].0.publish(&image)?;
    }
    Ok(ExitStatus::Success)
}

struct Field<'a> {
    key: &'a [u8],
    value: Cow<'a, [u8]>,
}
impl<'a> Options<'a> {
    fn automatic(&mut self, default: Policy) -> Result<()> {
        let mut automatic = Vec::new();
        for driver in &self.commands {
            if driver.legacy.is_some() {
                automatic.push((driver.alias, self.policy(driver.alias, default)?));
            }
        }
        if !automatic.is_empty() {
            automatic.extend(std::mem::take(&mut self.add));
            self.add = automatic;
        }
        Ok(())
    }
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
                return Some(Field {
                    key: self.canonical(key.trim_ascii_end()),
                    value: Cow::Borrowed(value.trim_ascii()),
                });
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
fn bounds(o: &Options<'_>, data: &[u8], body_only: bool) -> (usize, usize) {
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
    if start == 0 && !body_only {
        return (end, end);
    }
    (start, end)
}

fn parse<'a>(
    o: &Options<'a>,
    data: &'a [u8],
    body_only: bool,
    mut visit: impl FnMut(Field<'a>, &'a [u8]),
) -> Result<(usize, usize)> {
    let (start, end) = bounds(o, data, body_only);
    let mut count = 0usize;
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
        count += 1;
        if let Some(field) = o.field(text, false) {
            // Git knows a trailer that has any setting, not only a key.
            recognized |= text.starts_with(b"Signed-off-by: ")
                || o.aliases.iter().any(|(_, name)| *name == field.key)
                || o.rules.iter().any(|(alias, ..)| alias.eq_ignore_ascii_case(field.key));
            trailers += 1;
            visit(field, text);
        } else {
            if text.starts_with(b"(cherry picked from commit ") || text.starts_with(b"Signed-off-by: ") {
                recognized = true;
                trailers += 1;
            }
            visit(Field { key: b"", value: Cow::Borrowed(text) }, text);
        }
    }
    if trailers == 0 || trailers < count && (!recognized || trailers.saturating_mul(4) < count) {
        return Ok((end, end));
    }
    Ok((start, end))
}

pub(crate) struct Signoff<'a> {
    options: Options<'a>,
    line: Vec<u8>,
}

impl<'a> Signoff<'a> {
    pub(crate) fn new(config: &'a Config, line: Vec<u8>) -> Result<Self> {
        let (mut options, _) = settings(config, None, true)?;
        options.no_divider = true;
        Ok(Self { options, line })
    }

    pub(crate) fn append(&self, content: &mut Vec<u8>, body_start: usize) -> Result<()> {
        // The mail headers already separate the subject from the first body paragraph.
        let body = content.get(body_start..).ok_or_else(|| Error::invalid("invalid mail body"))?;
        let mut found = false;
        let (start, end) = parse(&self.options, body, true, |_, raw| found |= raw.starts_with(&self.line))?;
        if start == end {
            if !body.is_empty() {
                content.push(b'\n');
            }
        } else if found {
            return Ok(());
        }
        content.extend_from_slice(&self.line);
        Ok(())
    }
}

fn process(o: &Options<'_>, mut data: Vec<u8>, out: &mut dyn Write) -> Result<()> {
    if !data.is_empty() && !data.ends_with(b"\n") {
        data.push(b'\n');
    }
    let mut fields = Vec::new();
    let (start, end) = parse(o, &data, false, |field, _| fields.push(field))?;
    if start == end {
        fields.clear();
    }
    for &(arg, policy) in &o.add {
        let field = o
            .field(arg, true)
            .unwrap_or_else(|| Field { key: o.canonical(arg.trim_ascii()), value: Cow::Borrowed(b"") });
        if !field.key.is_empty() {
            let driver = o.commands.iter().find(|driver| o.canonical(driver.alias).eq_ignore_ascii_case(field.key));
            insert(&mut fields, field, policy, driver.zip(o.cwd))?;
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
                output.extend_from_slice(&field.value);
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
            output.extend_from_slice(&field.value);
        }
        output.push(b'\n');
    }
    if !o.only {
        output.extend_from_slice(data.get(end..).ok_or_else(|| Error::invalid("invalid trailer end"))?);
    }
    out.write_all(&output).map_err(output_error)
}

fn insert<'a>(
    fields: &mut Vec<Field<'a>>,
    mut arg: Field<'a>,
    policy: Policy,
    driver: Option<(&Driver<'_>, &Path)>,
) -> Result<()> {
    let forward = matches!(policy.place, Place::Start | Place::Before);
    // Trailer tokens match up to the shorter name, excluding trailing separators.
    let token_len = |key: &[u8]| key.iter().rposition(u8::is_ascii_alphanumeric).map_or(0, |i| i + 1);
    let len = token_len(arg.key);
    let same = |f: &Field<'_>| {
        let n = len.min(token_len(f.key));
        !f.key.is_empty() && f.key[..n].eq_ignore_ascii_case(&arg.key[..n])
    };
    let matched = if forward { fields.iter().position(same) } else { fields.iter().rposition(same) };
    if matched.is_some() && matches!(policy.existing, Existing::Skip) || matched.is_none() && policy.skip_missing {
        return Ok(());
    }
    if let Some((driver, cwd)) = driver {
        let value =
            if arg.value.is_empty() { matched.map_or(&[][..], |i| fields[i].value.as_ref()) } else { &arg.value };
        arg.value = Cow::Owned(driver.run(cwd, value)?);
    }
    let equal = |f: &Field<'_>| same(f) && f.value.eq_ignore_ascii_case(&arg.value);
    let Some(index) = matched else {
        if forward {
            fields.insert(0, arg);
        } else {
            fields.push(arg);
        }
        return Ok(());
    };
    let mut at = match policy.place {
        Place::Start => 0,
        Place::Before => index,
        Place::After => index + 1,
        Place::End => fields.len(),
    };
    match policy.existing {
        Existing::Skip => return Ok(()),
        Existing::Different if fields.iter().any(equal) => return Ok(()),
        Existing::Neighbor => {
            let neighbor = if forward { fields.get(at) } else { at.checked_sub(1).and_then(|i| fields.get(i)) };
            if neighbor.is_some_and(equal) {
                return Ok(());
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
    Ok(())
}

#[test]
fn commands_require_protected_scope() -> Result<()> {
    for scope in [Scope::System, Scope::Global, Scope::Command, Scope::Local, Scope::Worktree] {
        let mut config = Config::default();
        config.parse(fori_repo::Source { scope, file: None }, b"[trailer \"test\"]\ncmd = echo\n")?;
        assert_eq!(configured(&config, Some(Path::new("."))).is_ok(), !matches!(scope, Scope::Local | Scope::Worktree));
        assert!(check_commit(&config).is_err());
    }
    Ok(())
}
