use crate::{Context, ExitStatus, output_error, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_odb::{ObjectStore, Prefix};
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::OsStrExt;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Contents,
    Check,
    Command,
}
struct Batch<'a> {
    mode: Mode,
    format: Vec<Field<'a>>,
    all: bool,
    buffer: bool,
    input: u8,
    output: u8,
}
#[derive(PartialEq, Eq)]
enum Field<'a> {
    Text(&'a [u8]),
    Name,
    Type,
    Size,
    Disk,
    Base,
    ObjectMode,
    Rest,
}
fn parse_format(mut fmt: &[u8]) -> Result<Vec<Field<'_>>> {
    let mut fields = Vec::new();
    while !fmt.is_empty() {
        let n = fmt.iter().position(|b| *b == b'%').unwrap_or(fmt.len());
        let (text, tail) = fmt.split_at(n);
        if !text.is_empty() {
            fields.push(Field::Text(text));
        }
        let Some(tail) = tail.strip_prefix(b"%") else { break };
        if let Some(atom) = tail.strip_prefix(b"(") {
            let n = atom.iter().position(|b| *b == b')').ok_or_else(|| Error::invalid("invalid batch format"))?;
            let (key, tail) = atom.split_at(n);
            fmt = tail.strip_prefix(b")").ok_or_else(|| Error::invalid("invalid batch format"))?;
            fields.push(match key {
                b"objectname" => Field::Name,
                b"objecttype" => Field::Type,
                b"objectsize" => Field::Size,
                b"objectsize:disk" => Field::Disk,
                b"deltabase" => Field::Base,
                b"objectmode" => Field::ObjectMode,
                b"rest" => Field::Rest,
                _ => return Err(Error::unsupported("batch format atom")),
            });
        } else {
            fields.push(Field::Text(b"%"));
            fmt = tail.strip_prefix(b"%").unwrap_or(tail);
        }
    }
    Ok(fields)
}
const DEFAULT: &[u8] = b"%(objectname) %(objecttype) %(objectsize)";
fn usage(reason: impl std::fmt::Display) -> ExitStatus {
    let _ = writeln!(
        io::stderr().lock(),
        "{reason}\n\nusage: git cat-file <type> <object>\n   or: git cat-file (-e | -p | -t | -s) <object>\n   or: git cat-file (--batch | --batch-check | --batch-command) [--batch-all-objects]"
    );
    ExitStatus::Usage
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut mode = None;
    let mut batch = false;
    let mut batch_only = None;
    let mut path = false;
    let mut operands = 0usize;
    for arg in args.iter().take_while(|arg| arg.as_bytes() != b"--") {
        let option = arg.as_bytes();
        match option.split(|&b| b == b'=').next().unwrap_or_default() {
            b"--batch" | b"--batch-check" | b"--batch-command" => {
                if batch {
                    return Ok(usage("error: only one batch option may be specified"));
                }
                batch = true;
            }
            b"--buffer" | b"--follow-symlinks" | b"--batch-all-objects" | b"-Z" | b"-z" => batch_only = Some(arg),
            b"--path" => path = true,
            _ if !option.starts_with(b"-") => operands += 1,
            _ => (),
        }
        if matches!(option, b"-e" | b"-p" | b"-s" | b"-t" | b"--textconv" | b"--filters" | b"--batch-all-objects")
            && let Some(first) = mode.replace(option)
            && first != option
        {
            let _ = writeln!(
                io::stderr().lock(),
                "error: {} and {} cannot be used together",
                String::from_utf8_lossy(first),
                arg.to_string_lossy()
            );
            return Ok(ExitStatus::Usage);
        }
    }
    let conversion = matches!(mode, Some(b"--textconv" | b"--filters"));
    if path && !conversion {
        return Ok(usage("fatal: '--path=<path|tree-ish>' needs '--filters' or '--textconv'"));
    }
    if !batch && let Some(arg) = batch_only {
        return Ok(usage(format_args!("fatal: '{}' requires a batch mode", arg.to_string_lossy())));
    }
    if let Some(key) = mode
        && key != b"--batch-all-objects"
    {
        let key = String::from_utf8_lossy(key);
        if batch && !conversion {
            return Ok(usage(format_args!("fatal: '{key}' is incompatible with batch mode")));
        }
        if !batch && !path && !args.iter().any(|arg| arg == "--") {
            if operands == 0 {
                let kind = if conversion { "rev" } else { "object" };
                return Ok(usage(format_args!("fatal: <{kind}> required with '{key}'")));
            }
            if operands > 1 {
                return Ok(usage("fatal: too many arguments"));
            }
        }
    }
    for arg in args.iter().take_while(|arg| arg.as_bytes() != b"--") {
        if matches!(
            arg.as_bytes().split(|&b| b == b'=').next(),
            Some(
                b"--use-mailmap"
                    | b"--mailmap"
                    | b"--allow-unknown-type"
                    | b"--textconv"
                    | b"--filters"
                    | b"--filter"
                    | b"--follow-symlinks"
                    | b"--unordered"
                    | b"--path"
            )
        ) {
            return Err(Error::unsupported(format!("cat-file {}", arg.to_string_lossy())));
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args),
        Format::Sha256 => execute::<Sha256>(ctx, args),
    }
}
fn execute<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    if let [op, name] = args
        && !op.as_bytes().starts_with(b"--")
        && !name.as_bytes().starts_with(b"-")
    {
        return single(ctx, &store, op.as_bytes(), name.as_bytes());
    }
    let mut opts =
        Batch { mode: Mode::Check, format: Vec::new(), all: false, buffer: false, input: b'\n', output: b'\n' };
    let mut selected = false;
    for arg in args {
        let mut pieces = arg.as_bytes().splitn(2, |b| *b == b'=');
        let key = pieces.next().unwrap_or_default();
        let value = pieces.next();
        match key {
            b"--batch" | b"--batch-check" | b"--batch-command" => {
                if selected {
                    return Ok(ExitStatus::Usage);
                }
                selected = true;
                opts.mode = match key {
                    b"--batch" => Mode::Contents,
                    b"--batch-command" => Mode::Command,
                    _ => Mode::Check,
                };
                opts.format = parse_format(value.unwrap_or(DEFAULT))?;
            }
            _ if value.is_some() => return Ok(ExitStatus::Usage),
            b"--batch-all-objects" => opts.all = true,
            b"--buffer" => opts.buffer = true,
            b"--no-buffer" => opts.buffer = false,
            b"-z" => opts.input = 0,
            b"-Z" => {
                opts.input = 0;
                opts.output = 0;
            }
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if !selected {
        return Ok(ExitStatus::Usage);
    }
    opts.process(ctx, &store)?;
    Ok(ExitStatus::Success)
}
fn single<H: HashKind>(ctx: &mut Context<'_>, store: &ObjectStore<H>, op: &[u8], name: &[u8]) -> Result<ExitStatus> {
    let logical = revision::resolve::<H>(ctx, name)?.id;
    if op == b"-e" {
        return Ok(if store.contains(&logical)? { ExitStatus::Success } else { ExitStatus::Failure });
    }
    let replacements = crate::ranges::replacements(ctx)?;
    let mut id = replacements.resolve(logical)?;
    match op {
        b"-t" => ctx.line(store.header(&id)?.0.name().as_bytes())?,
        b"-s" => ctx.line(store.header(&id)?.1.to_string().as_bytes())?,
        b"-p" if store.header(&id)?.0 == ObjectKind::Tree => {
            let mut data = Vec::new();
            store.read(&id, &mut data)?;
            let high = ctx.repo.config.boolean("core.quotepath", true)?;
            let mut line = Vec::new();
            for entry in fori_diff::TreeIter::<H>::new(&data) {
                let entry = entry?;
                let item = entry.item;
                let ty = match item.mode {
                    0o040000 => "tree",
                    0o160000 => "commit",
                    _ => "blob",
                };
                line.clear();
                write!(line, "{:06o} {ty} {}\t", item.mode, item.id).map_err(output_error)?;
                fori_diff::quote_path(&mut line, entry.name, high);
                ctx.line(&line)?;
            }
        }
        b"-p" => {
            store.stream(&id, &mut ctx.out)?;
        }
        _ => {
            let Some(want) = ObjectKind::from_name(op) else { return Ok(ExitStatus::Usage) };
            let mut data = Vec::new();
            let mut visited = std::collections::HashSet::new();
            loop {
                if !visited.insert(id) {
                    return Err(Error::corrupt("cyclic object replacement"));
                }
                let kind = store.header(&id)?.0;
                if kind == want {
                    break;
                }
                if kind == ObjectKind::Tag {
                    store.read(&id, &mut data)?;
                    id = Id::parse(
                        data.split(|b| *b == b'\n')
                            .next()
                            .and_then(|l| l.strip_prefix(b"object "))
                            .ok_or_else(|| Error::corrupt("bad tag"))?,
                    )?;
                } else if want == ObjectKind::Tree && kind == ObjectKind::Commit {
                    id = revision::tree(store, id, &mut data)?;
                } else {
                    return Err(Error::invalid("unexpected object type"));
                }
                id = replacements.resolve(id)?;
            }
            store.stream(&id, &mut ctx.out)?;
        }
    }
    Ok(ExitStatus::Success)
}
struct Answers<'a, H: HashKind> {
    reader: fori_odb::Reader<'a, H>,
    replacements: fori_history::Overrides<H>,
    bytes: Vec<u8>,
}

// Keep a normal answer together, but stream large blobs.
struct Answer<'a> {
    bytes: &'a mut Vec<u8>,
    out: &'a mut dyn Write,
}
impl Write for Answer<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(buf.len()) > 128 * 1024 {
            self.flush()?;
            return self.out.write(buf);
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.write_all(self.bytes)?;
        self.bytes.clear();
        Ok(())
    }
}
impl Batch<'_> {
    fn process<H: HashKind>(&self, ctx: &mut Context<'_>, store: &ObjectStore<H>) -> Result<()> {
        let replacements = if self.all { Default::default() } else { crate::ranges::replacements(ctx)? };
        let mut answers = Answers { reader: store.reader(), replacements, bytes: Vec::new() };
        if self.all {
            for id in store.all_ids()? {
                self.emit(ctx, store, (id, None), b"", self.mode == Mode::Contents, &mut answers)?;
            }
            return Ok(());
        }
        let mut stdin = io::stdin().lock();
        let mut input = Vec::new();
        let mut queued = Vec::new();
        let mut specs = Vec::new();
        loop {
            input.clear();
            let eof = stdin.read_until(self.input, &mut input).map_err(|e| Error::io("read", "stdin", e))? == 0;
            if input.last() == Some(&self.input) {
                input.pop();
                if self.input == b'\n' && input.last() == Some(&b'\r') {
                    input.pop();
                }
            }
            // Buffered commands are resolved at flush, not when the request arrives.
            if eof || (self.mode == Mode::Command && self.buffer && input == b"flush") {
                for (contents, range) in queued.drain(..) {
                    let spec = specs.get(range).ok_or_else(|| Error::invalid("invalid batch request"))?;
                    self.request(ctx, store, spec, contents, &mut answers)?;
                }
                specs.clear();
                if eof {
                    break;
                }
                ctx.out.flush().map_err(output_error)?;
                continue;
            }
            let (contents, spec) = match self.mode {
                Mode::Contents => (true, input.as_slice()),
                Mode::Check => (false, input.as_slice()),
                Mode::Command => {
                    if let Some(s) = input.strip_prefix(b"contents ") {
                        (true, s)
                    } else if let Some(s) = input.strip_prefix(b"info ") {
                        (false, s)
                    } else {
                        let text = String::from_utf8_lossy(&input);
                        let reason = match input.as_slice() {
                            [] => "empty command in input".into(),
                            [c, ..] if c.is_ascii_whitespace() => format!("whitespace before command: '{text}'"),
                            b"flush" => "flush is only for --buffer mode".into(),
                            s if s.starts_with(b"flush") => "flush takes no arguments".into(),
                            s if s.starts_with(b"info") => "info requires arguments".into(),
                            s if s.starts_with(b"contents") => "contents requires arguments".into(),
                            _ => format!("unknown command: '{text}'"),
                        };
                        return Err(Error::invalid(reason));
                    }
                }
            };
            if self.mode == Mode::Command && self.buffer {
                let start = specs.len();
                specs.extend_from_slice(spec);
                queued.push((contents, start..specs.len()));
            } else {
                self.request(ctx, store, spec, contents, &mut answers)?;
                if !self.buffer {
                    ctx.out.flush().map_err(output_error)?;
                }
            }
        }
        Ok(())
    }
    fn request<H: HashKind>(
        &self,
        ctx: &mut Context<'_>,
        store: &ObjectStore<H>,
        spec: &[u8],
        contents: bool,
        answers: &mut Answers<'_, H>,
    ) -> Result<()> {
        let (spec, rest) = if self.mode != Mode::Command && self.format.contains(&Field::Rest) {
            let n = spec.iter().position(|b| matches!(b, b' ' | b'\t')).unwrap_or(spec.len());
            let (name, rest) = spec.split_at(n);
            (name, rest.trim_ascii_start())
        } else {
            (spec, b"".as_slice())
        };
        let mut ambiguous = false;
        let mut mode = None;
        let id = if spec.is_empty() {
            None
        } else if let Some(id) = Id::from_hex(spec) {
            Some(id)
        } else {
            match revision::resolve::<H>(ctx, spec) {
                Ok(r) => {
                    mode = r.mode;
                    Some(r.id)
                }
                Err(e) if matches!(e.reason(), Reason::Invalid(_)) => {
                    ambiguous = store.find_prefix(spec)? == Prefix::Ambiguous;
                    None
                }
                Err(e) => return Err(e),
            }
        };
        let missing = match id {
            None => true,
            Some(id) => match self.emit(ctx, store, (id, mode), rest, contents, answers) {
                Ok(()) => false,
                Err(e) if matches!(e.reason(), Reason::Missing(_)) => true,
                Err(e) => return Err(e),
            },
        };
        if missing {
            ctx.out.write_all(spec).map_err(output_error)?;
            ctx.out.write_all(if ambiguous { b" ambiguous" } else { b" missing" }).map_err(output_error)?;
            ctx.out.write_all(&[self.output]).map_err(output_error)?;
        }
        Ok(())
    }
    fn emit<H: HashKind>(
        &self,
        ctx: &mut Context<'_>,
        store: &ObjectStore<H>,
        (id, mode): (Id<H>, Option<u32>),
        rest: &[u8],
        contents: bool,
        answers: &mut Answers<'_, H>,
    ) -> Result<()> {
        let Answers { reader, replacements, bytes } = answers;
        let actual = replacements.resolve(id)?;
        bytes.clear();
        let mut answer = Answer { bytes, out: ctx.out };
        let prefix = |out: &mut Answer<'_>, kind: ObjectKind, size: u64| -> Result<()> {
            let line = &mut *out.bytes;
            let storage = if self.format.contains(&Field::Disk) || self.format.contains(&Field::Base) {
                store.storage(&actual)?
            } else {
                (0, Id::null())
            };
            for field in &self.format {
                match field {
                    Field::Text(text) => line.extend_from_slice(text),
                    Field::Name => line.extend_from_slice(id.hex().as_str().as_bytes()),
                    Field::Type => line.extend_from_slice(kind.name().as_bytes()),
                    Field::Size => write!(line, "{size}").map_err(output_error)?,
                    Field::Disk => write!(line, "{}", storage.0).map_err(output_error)?,
                    Field::Base => write!(line, "{}", storage.1).map_err(output_error)?,
                    Field::ObjectMode => {
                        if let Some(bits) = mode {
                            write!(line, "{bits:06o}").map_err(output_error)?;
                        }
                    }
                    Field::Rest => line.extend_from_slice(rest),
                }
            }
            line.push(self.output);
            Ok(())
        };
        if contents {
            reader.display(&actual, &mut answer, prefix)?;
            answer.bytes.push(self.output);
        } else {
            let (kind, size) = reader.header(&actual)?;
            prefix(&mut answer, kind, size)?;
        }
        answer.flush().map_err(output_error)
    }
}
