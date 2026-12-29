//! Format one revision per record, or interpolate full lowercase commit IDs
//! in text. Text mode deliberately leaves annotated tags untouched.
use crate::{Context, ExitStatus, log::notes, output_error, pretty, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_history::{Commit, Overrides, Peel, peel};
use fori_odb::ObjectStore;
use std::{
    ffi::OsString,
    io::{self, BufRead},
    os::unix::ffi::OsStrExt,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut args = args.iter().map(|a| a.as_bytes());
    let (mut input, mut output) = (b'\n', b'\n');
    let (mut style, mut mode) = (None, None);
    let mut selection = notes::Selection::default();
    while let Some(arg) = args.next() {
        match arg {
            b"-z" | b"--null" => {
                input = 0;
                output = 0;
            }
            b"--null-input" => input = 0,
            b"--no-null-input" => input = b'\n',
            b"--null-output" => output = 0,
            b"--no-null-output" => output = b'\n',
            b"--no-notes" => selection = notes::Selection::default(),
            b"--notes" => {
                let Some(name) = args.next() else { return Ok(ExitStatus::Usage) };
                selection.add(name);
            }
            a if a.starts_with(b"--notes=") => selection.add(a.strip_prefix(b"--notes=").unwrap_or_default()),
            b"--format" => style = args.next(),
            b"--stdin-mode" => mode = args.next(),
            a if a.starts_with(b"--format=") => style = a.strip_prefix(b"--format="),
            a if a.starts_with(b"--stdin-mode=") => mode = a.strip_prefix(b"--stdin-mode="),
            _ => return Err(Error::unsupported("format-rev option")),
        }
    }
    let style = style.ok_or_else(|| Error::invalid("'--format' is required"))?;
    let text = match mode {
        None => return Err(Error::invalid("'--stdin-mode' is required")),
        Some(b"text") => true,
        Some(b"revs") => false,
        _ => return Err(Error::invalid("invalid stdin mode")),
    };
    let fmt = checked_format(style)?;
    selection.enabled = Some(fmt.custom().is_some_and(|p| p.windows(2).any(|s| s == b"%N")));
    match ctx.repo.layout.format {
        Format::Sha1 => stream::<Sha1>(ctx, fmt, selection, text, input, output),
        Format::Sha256 => stream::<Sha256>(ctx, fmt, selection, text, input, output),
    }
}

fn checked_format(style: &[u8]) -> Result<pretty::Format> {
    let style = match style {
        b"reference" => style.to_vec(),
        // Unlike log, format-rev has no revision header before the subject.
        b"oneline" => b"format:%s".to_vec(),
        _ => {
            let mut rest = style
                .strip_prefix(b"format:")
                .or_else(|| style.strip_prefix(b"tformat:"))
                .or_else(|| style.contains(&b'%').then_some(style))
                .ok_or_else(|| Error::unsupported("format-rev named format"))?;
            let mut output = b"format:".to_vec();
            output.extend_from_slice(rest);
            while let Some(pos) = rest.iter().position(|&b| b == b'%') {
                let (_, token) = rest.split_at(pos);
                rest = match token {
                    [
                        b'%',
                        b'%' | b'H' | b'h' | b'T' | b't' | b'P' | b'p' | b's' | b'f' | b'b' | b'B' | b'n' | b'N',
                        tail @ ..,
                    ] => tail,
                    [b'%', b'a' | b'c', b'n' | b'e' | b't' | b'i' | b'I' | b's', tail @ ..] => tail,
                    [b'%', b'x', a, b, tail @ ..] if a.is_ascii_hexdigit() && b.is_ascii_hexdigit() => tail,
                    _ => return Err(Error::unsupported("format-rev placeholder")),
                };
            }
            output
        }
    };
    Ok(pretty::Format { style, ..Default::default() })
}

struct Renderer<H: HashKind> {
    store: ObjectStore<H>,
    replacements: Overrides<H>,
    fmt: pretty::Format,
    minimum: usize,
    raw: Vec<u8>,
    scratch: Vec<u8>,
    sources: Vec<notes::Source<H>>,
    note: Vec<u8>,
}

impl<H: HashKind> Renderer<H> {
    fn render(&mut self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        let actual = self.replacements.resolve(id)?;
        self.store.read(&actual, &mut self.raw)?;
        let commit = Commit::<H>::parse(&self.raw)?;
        self.note.clear();
        for source in &mut self.sources {
            source.append(&self.store, id, true, &mut self.scratch, &mut self.note)?;
        }
        self.scratch.clear();
        let entry = pretty::Entry {
            id,
            commit,
            raw: &self.raw,
            encoding: None,
            store: &self.store,
            minimum: self.minimum,
            width: None,
            refs: &[],
            notes: &self.note,
        };
        entry.render(&self.fmt, &mut self.scratch)?;
        out.extend_from_slice(self.scratch.split(|&b| b == 0).next().unwrap_or_default());
        Ok(())
    }
    fn text(&mut self, line: &[u8], out: &mut Vec<u8>) -> Result<()> {
        for run in line.chunk_by(|a, b| lower_hex(*a) == lower_hex(*b)) {
            if run.first().is_some_and(|b| lower_hex(*b))
                && let Some(id) = Id::<H>::from_hex(run)
            {
                match self.store.header(&self.replacements.resolve(id)?) {
                    Ok((ObjectKind::Commit, _)) => {
                        self.render(id, out)?;
                        continue;
                    }
                    Err(e) if !matches!(e.reason(), Reason::Missing(_)) => return Err(e),
                    _ => (),
                }
            }
            out.extend_from_slice(run);
        }
        Ok(())
    }
    fn revision(&mut self, ctx: &Context<'_>, name: &[u8]) -> Result<Option<Id<H>>> {
        let skip = |what: &str| {
            eprintln!("Could not get {what} for {}. Skipping.", String::from_utf8_lossy(name));
            Ok(None)
        };
        let id = if let Some(id) = Id::<H>::from_hex(name) {
            id
        } else {
            match revision::resolve::<H>(ctx, name) {
                Ok(r) => r.id,
                Err(e) if matches!(e.reason(), Reason::Invalid(_) | Reason::Missing(_)) => return skip("object name"),
                Err(e) if matches!(e.reason(), Reason::Unsupported(detail) if detail == "revision suffix") => {
                    return skip("object name");
                }
                Err(e) => return Err(e),
            }
        };
        match peel(&self.store, id, Peel::Tags, &mut self.raw) {
            Ok((commit, ObjectKind::Commit)) => Ok(Some(commit)),
            Ok(_) => skip("commit"),
            Err(e) if matches!(e.reason(), Reason::Missing(_)) => skip("object"),
            Err(e) => Err(e),
        }
    }
}
fn lower_hex(b: u8) -> bool {
    matches!(b,b'0'..=b'9'|b'a'..=b'f')
}

fn stream<H: HashKind>(
    ctx: &mut Context<'_>,
    fmt: pretty::Format,
    selection: notes::Selection,
    text: bool,
    input: u8,
    output: u8,
) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &store)?;
    let replacements = ranges::replacements(ctx)?;
    let sources = selection.resolve(ctx, &store)?;
    let mut renderer =
        Renderer { store, replacements, fmt, minimum, raw: Vec::new(), scratch: Vec::new(), sources, note: Vec::new() };
    let mut line = Vec::new();
    let mut out = Vec::new();
    let mut stdin = io::stdin().lock();
    loop {
        line.clear();
        out.clear();
        if stdin.read_until(input, &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0 {
            break;
        }
        let record = line.split(|&b| b == input || b == 0).next().unwrap_or_default();
        if text {
            renderer.text(record, &mut out)?;
        } else if let Some(id) = renderer.revision(ctx, record)? {
            renderer.render(id, &mut out)?;
        } else {
            continue;
        }
        out.push(output);
        ctx.out.write_all(&out).and_then(|_| ctx.out.flush()).map_err(output_error)?;
    }
    for source in renderer.sources {
        source.publish(&renderer.store)?;
    }
    Ok(ExitStatus::Success)
}
