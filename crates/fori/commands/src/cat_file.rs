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
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args),
        Format::Sha256 => execute::<Sha256>(ctx, args),
    }
}
fn execute<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    if let [op, name] = args
        && !op.as_bytes().starts_with(b"--")
        && !name.as_bytes().starts_with(b"--")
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
    let mut id = revision::resolve::<H>(ctx, name)?.id;
    match op {
        b"-e" => return Ok(if store.contains(&id)? { ExitStatus::Success } else { ExitStatus::Failure }),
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
            loop {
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
            }
            store.stream(&id, &mut ctx.out)?;
        }
    }
    Ok(ExitStatus::Success)
}
fn path_mode<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, spec: &[u8]) -> Result<Option<u32>> {
    let Some(colon) = spec.iter().position(|b| *b == b':') else { return Ok(None) };
    let path = spec.get(colon + 1..).ok_or_else(|| Error::invalid("invalid tree path"))?;
    if path.is_empty() {
        return Ok(None);
    }
    let path = path.strip_suffix(b"/").unwrap_or(path);
    let start = path.iter().rposition(|b| *b == b'/').map_or(0, |n| n + 1);
    let name = path.get(start..).ok_or_else(|| Error::invalid("invalid tree path"))?;
    let parent = spec.get(..colon + 1 + start).ok_or_else(|| Error::invalid("invalid tree path"))?;
    let tree = revision::resolve::<H>(ctx, parent)?.id;
    let mut buf = Vec::new();
    store.read(&tree, &mut buf)?;
    for entry in fori_diff::TreeIter::<H>::new(&buf) {
        let entry = entry?;
        if entry.name == name {
            return Ok(Some(entry.item.mode));
        }
    }
    Err(Error::invalid("missing tree entry"))
}
impl Batch<'_> {
    fn process<H: HashKind>(&self, ctx: &mut Context<'_>, store: &ObjectStore<H>) -> Result<()> {
        let mut line = Vec::new();
        if self.all {
            for id in store.all_ids()? {
                self.emit(ctx, store, (id, None), b"", self.mode == Mode::Contents, &mut line)?;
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
                    self.request(ctx, store, spec, contents, &mut line)?;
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
                        return Err(Error::invalid("invalid batch command"));
                    }
                }
            };
            if self.mode == Mode::Command && self.buffer {
                let start = specs.len();
                specs.extend_from_slice(spec);
                queued.push((contents, start..specs.len()));
            } else {
                self.request(ctx, store, spec, contents, &mut line)?;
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
        line: &mut Vec<u8>,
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
                    if self.format.contains(&Field::ObjectMode) {
                        mode = path_mode(ctx, store, spec)?;
                    }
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
            Some(id) => match self.emit(ctx, store, (id, mode), rest, contents, line) {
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
        line: &mut Vec<u8>,
    ) -> Result<()> {
        let (kind, size) = store.header(&id)?;
        line.clear();
        let storage = if self.format.contains(&Field::Disk) || self.format.contains(&Field::Base) {
            store.storage(&id)?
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
        ctx.out.write_all(line).map_err(output_error)?;
        if contents {
            store.stream(&id, &mut ctx.out)?;
            ctx.out.write_all(&[self.output]).map_err(output_error)?;
        }
        Ok(())
    }
}
