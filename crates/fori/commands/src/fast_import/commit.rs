use super::{Import, Input, Tip, Tree, input::decimal, optional_mark};
use crate::{Context, hash_object::unquote, output_error};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::Item;
use std::io::{BufRead, Read, Write};

fn invalid() -> Error {
    Error::invalid("invalid fast-import commit")
}

fn token(line: &[u8]) -> Result<(&[u8], &[u8])> {
    let mut parts = line.splitn(2, |&b| b == b' ');
    Ok((parts.next().ok_or_else(invalid)?, parts.next().ok_or_else(invalid)?))
}

fn message(_: Option<u64>, input: &mut dyn Read) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    input.take((64 << 20) + 1).read_to_end(&mut data).map_err(|e| Error::io("read message", "stdin", e))?;
    if data.len() > 64 << 20 {
        return Err(Error::invalid("fast-import message too large"));
    }
    Ok(data)
}

fn path_end(input: &[u8]) -> Result<usize> {
    let mut escaped = false;
    for (i, &b) in input.iter().enumerate().skip(1) {
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            return Ok(i + 1);
        }
    }
    Err(Error::invalid("unterminated quoted path"))
}
fn path<'a>(input: &'a [u8], decoded: &'a mut Vec<u8>) -> Result<&'a [u8]> {
    if input.starts_with(b"\"") && path_end(input)? != input.len() {
        return Err(Error::invalid("garbage after path"));
    }
    unquote(input, decoded)
}

impl<H: HashKind> Import<'_, H> {
    fn identity(&self, raw: &[u8]) -> Result<Vec<u8>> {
        let bad = || Error::invalid("invalid fast-import identity or date");
        let mut fields = raw.splitn(2, |&b| b == b'>');
        let name = fields.next().ok_or_else(bad)?;
        let date = fields.next().and_then(|v| v.strip_prefix(b" ")).ok_or_else(bad)?;
        let mut identity = Vec::new();
        if name.starts_with(b"<") {
            identity.push(b' ');
        }
        let mut parts = name.split(|&b| b == b'<');
        if parts.next().is_none_or(|v| !v.is_empty() && !v.ends_with(b" "))
            || parts.next().is_none()
            || parts.next().is_some()
        {
            return Err(bad());
        }
        identity.extend_from_slice(name);
        identity.extend_from_slice(b"> ");
        if self.opts.now {
            if date != b"now" {
                return Err(bad());
            }
            let now = jiff::Timestamp::now();
            let minutes = jiff::tz::TimeZone::try_system().map_err(|_| bad())?.to_offset(now).seconds() / 60;
            let sign = if minutes < 0 { '-' } else { '+' };
            let offset = minutes.unsigned_abs();
            write!(identity, "{} {sign}{:02}{:02}", now.as_second(), offset / 60, offset % 60).map_err(output_error)?;
        } else {
            let (time, zone) = token(date)?;
            decimal(time)?;
            let Some((b'+' | b'-', digits)) = zone.split_first() else {
                return Err(bad());
            };
            if decimal(digits)? > 1400 && !self.opts.raw_permissive {
                return Err(bad());
            }
            identity.extend_from_slice(date);
        }
        Ok(identity)
    }
    pub(super) fn tag(&mut self, ctx: &Context<'_>, input: &mut Input<impl BufRead>, name: &[u8]) -> Result<()> {
        let reference = [b"refs/tags/".as_slice(), name].concat();
        fori_refs::RefName::new(&reference)?;
        let mark = optional_mark(input)?;
        let from = input.required()?.strip_prefix(b"from ").ok_or_else(invalid)?;
        let target = self.resolve(ctx, from)?;
        let kind = self.objects.header(&target)?.0;
        if !input.required()?.starts_with(b"original-oid ") {
            input.unread();
        }
        let mut bytes = Vec::new();
        write!(bytes, "object {target}\ntype {}\ntag ", kind.name()).map_err(output_error)?;
        bytes.extend_from_slice(name);
        if let Some(raw) = input.required()?.strip_prefix(b"tagger ") {
            bytes.extend_from_slice(b"\ntagger ");
            bytes.extend_from_slice(&self.identity(raw)?);
        } else {
            input.unread();
        }
        bytes.extend_from_slice(b"\n\n");
        bytes.extend_from_slice(&input.data(message)?);
        let id = self.objects.pack.append(ObjectKind::Tag, &bytes)?;
        if let Some(mark) = mark {
            self.marks.define(&mark, id)?;
        }
        self.tags.push((reference, id));
        Ok(())
    }
    pub(super) fn commit(&mut self, ctx: &Context<'_>, input: &mut Input<impl BufRead>, name: Vec<u8>) -> Result<()> {
        let mark = optional_mark(input)?;
        let author = if let Some(raw) = input.required()?.strip_prefix(b"author ") {
            Some(self.identity(raw)?)
        } else {
            input.unread();
            None
        };
        let committer = self.identity(input.required()?.strip_prefix(b"committer ").ok_or_else(invalid)?)?;
        let encoding = if let Some(value) = input.required()?.strip_prefix(b"encoding ") {
            Some(value.to_vec())
        } else {
            input.unread();
            None
        };
        let msg = input.data(message)?;
        let mut base = self.branches.get(&name).copied().flatten();
        let mut merges = Vec::new();
        let mut from = false;
        while let Some(line) = input.next()? {
            if let Some(parent) = line.strip_prefix(b"from ")
                && !from
                && merges.is_empty()
            {
                if parent == name {
                    return Err(Error::invalid("cannot create branch from itself"));
                }
                base = if Id::<H>::from_hex(parent).is_some_and(|id| id.is_null()) {
                    None
                } else {
                    Some(self.tip(ctx, parent)?)
                };
                from = true;
            } else if let Some(other) = line.strip_prefix(b"merge ") {
                merges.push(self.tip(ctx, other)?.id);
            } else {
                input.unread();
                break;
            }
        }
        let mut tree = base.map_or_else(Tree::empty, |tip| Tree::Stored(tip.tree));
        while let Some(line) = input.next()? {
            if line.is_empty() {
                break;
            }
            if line == b"deleteall" {
                tree = Tree::empty();
                continue;
            }
            if self.query(ctx, line, Some(&mut tree))? {
                continue;
            }
            if !matches!(line, [b'M' | b'D' | b'R' | b'C' | b'N', b' ', ..]) {
                input.unread();
                break;
            }
            let line = line.to_vec();
            self.change(ctx, input, &mut tree, &line)?;
        }
        let tree = tree.write(&mut self.objects)?;
        let mut bytes = Vec::new();
        writeln!(bytes, "tree {tree}").map_err(output_error)?;
        for parent in base.map(|tip| tip.id).into_iter().chain(merges) {
            writeln!(bytes, "parent {parent}").map_err(output_error)?;
        }
        bytes.extend_from_slice(b"author ");
        bytes.extend_from_slice(author.as_ref().unwrap_or(&committer));
        bytes.extend_from_slice(b"\ncommitter ");
        bytes.extend_from_slice(&committer);
        if let Some(value) = encoding {
            bytes.extend_from_slice(b"\nencoding ");
            bytes.extend_from_slice(&value);
        }
        bytes.extend_from_slice(b"\n\n");
        bytes.extend_from_slice(&msg);
        let id = self.objects.pack.append(ObjectKind::Commit, &bytes)?;
        if let Some(mark) = mark {
            self.marks.define(&mark, id)?;
        }
        self.branches.insert(name, Some(Tip { id, tree }));
        Ok(())
    }
    fn change(
        &mut self,
        ctx: &Context<'_>,
        input: &mut Input<impl BufRead>,
        tree: &mut Tree<H>,
        line: &[u8],
    ) -> Result<()> {
        let (op, args) = token(line)?;
        let mut decoded = Vec::new();
        match op {
            b"D" => tree.set(&mut self.objects, path(args, &mut decoded)?, None),
            b"C" | b"R" => {
                let (source, target) = if args.starts_with(b"\"") {
                    let (source, rest) = args.split_at_checked(path_end(args)?).ok_or_else(invalid)?;
                    (source, rest.strip_prefix(b" ").ok_or_else(invalid)?)
                } else {
                    token(args)?
                };
                let source = path(source, &mut decoded)?;
                let value =
                    tree.lookup(&mut self.objects, source)?.ok_or_else(|| Error::invalid("source path missing"))?;
                if op == b"R" {
                    tree.set(&mut self.objects, source, None)?;
                }
                tree.set(&mut self.objects, path(target, &mut decoded)?, Some(value))
            }
            b"M" | b"N" => {
                let (mode, args) = if op == b"M" { token(args)? } else { (b"100644".as_slice(), args) };
                let mode = match mode {
                    b"644" | b"100644" => 0o100644,
                    b"755" | b"100755" => 0o100755,
                    b"120000" => 0o120000,
                    b"160000" => 0o160000,
                    b"040000" | b"40000" => 0o040000,
                    _ => return Err(Error::invalid("invalid file mode")),
                };
                let (data, name) = token(args)?;
                let note;
                let name = if op == b"N" {
                    note = self.tip(ctx, name)?.id.hex();
                    note.as_bytes()
                } else {
                    path(name, &mut decoded)?
                };
                let id = if data == b"inline" {
                    if matches!(mode, 0o040000 | 0o160000) {
                        return Err(Error::invalid("expected object id"));
                    }
                    self.blob(input)?
                } else {
                    let id = self.resolve(ctx, data)?;
                    if id.is_null() {
                        return tree.set(&mut self.objects, name, None);
                    }
                    if mode != 0o160000 || data.starts_with(b":") {
                        let kind = match mode {
                            0o040000 => ObjectKind::Tree,
                            0o160000 => ObjectKind::Commit,
                            _ => ObjectKind::Blob,
                        };
                        if self.objects.header(&id)?.0 != kind {
                            return Err(Error::invalid("incorrect object type for mode"));
                        }
                    }
                    id
                };
                tree.set(&mut self.objects, name, Some(Item { mode, id }))
            }
            _ => Err(invalid()),
        }
    }
}
