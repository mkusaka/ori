use super::{Import, Input, Tip, Tree, input::decimal, optional_mark, options::DateFormat};
use crate::{Context, hash_object::unquote, output_error};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::Item;
use std::io::{BufRead, Read, Write};

use super::options::CommitSignatures;

impl CommitSignatures {
    fn conditional(&self) -> bool {
        matches!(self, Self::StripInvalid | Self::AbortInvalid | Self::SignInvalid(_))
    }

    fn replace<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        mut payload: Vec<u8>,
        armor: &[u8],
        time: u64,
        tag: bool,
    ) -> Result<Option<Vec<u8>>> {
        if self.conditional() {
            if !armor.is_empty()
                && ![
                    b"-----BEGIN PGP SIGNATURE-----".as_slice(),
                    b"-----BEGIN SSH SIGNATURE-----",
                    b"-----BEGIN SIGNED MESSAGE-----",
                    b"-----BEGIN PGP MESSAGE-----",
                ]
                .iter()
                .any(|header| armor.starts_with(header))
            {
                return Err(Error::invalid("bad/incompatible signature"));
            }
            if !armor.is_empty() && crate::signature::verify_to(ctx, &payload, armor, time, &mut std::io::sink())? {
                return Ok(None);
            }
            match self {
                Self::AbortInvalid => return Err(Error::invalid("aborting due to invalid signature")),
                Self::SignInvalid(key) => {
                    if !tag {
                        eprintln!("warning: replacing invalid signature");
                    }
                    let signed = crate::signature::sign(ctx, &payload, Some(key))?;
                    if tag {
                        payload.extend_from_slice(&signed);
                    } else {
                        crate::commit::insert_signature(&mut payload, &signed, H::FORMAT)?;
                    }
                }
                Self::StripInvalid if !tag => eprintln!("warning: stripping invalid signature"),
                _ => (),
            }
        }
        Ok(Some(payload))
    }
}

fn invalid() -> Error {
    Error::invalid("invalid fast-import commit")
}

fn token(line: &[u8]) -> Result<(&[u8], &[u8])> {
    let mut parts = line.splitn(2, |&b| b == b' ');
    Ok((parts.next().ok_or_else(invalid)?, parts.next().ok_or_else(invalid)?))
}

fn message(_: Option<u64>, input: &mut dyn Read) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    read_message(input, &mut data)?;
    Ok(data)
}

fn read_message(input: &mut dyn Read, data: &mut Vec<u8>) -> Result<()> {
    data.clear();
    input.take((64 << 20) + 1).read_to_end(data).map_err(|e| Error::io("read message", "stdin", e))?;
    if data.len() > 64 << 20 {
        return Err(Error::invalid("fast-import message too large"));
    }
    Ok(())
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
pub(super) fn path<'a>(input: &'a [u8], decoded: &'a mut Vec<u8>) -> Result<&'a [u8]> {
    field(input, decoded, "path")
}
fn field<'a>(input: &'a [u8], decoded: &'a mut Vec<u8>, label: &str) -> Result<&'a [u8]> {
    let invalid = |_| Error::invalid(format!("invalid {label}"));
    if input.starts_with(b"\"") && path_end(input).map_err(invalid)? != input.len() {
        return Err(Error::invalid(format!("garbage after {label}")));
    }
    let value = unquote(input, decoded).map_err(invalid)?;
    if value.contains(&0) {
        return Err(Error::invalid(format!("NUL in {label}")));
    }
    Ok(value)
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
        if self.opts.date == DateFormat::Rfc2822 {
            // The shared identity parser treats an empty date as the current
            // time. A stream must request that explicitly with date-format=now.
            if date.is_empty() {
                return Err(bad());
            }
            let text = std::str::from_utf8(date).map_err(|_| bad())?;
            identity.extend_from_slice(fori_repo::parse_date(text).map_err(|_| bad())?.as_bytes());
        } else if self.opts.date == DateFormat::Now {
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
            if decimal(digits)? > 1400 && self.opts.date == DateFormat::Raw {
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
        let policy = &self.opts.tag_signatures;
        if !matches!(policy, CommitSignatures::Verbatim) {
            let tag = fori_history::Tag::<H>::parse(&bytes)?;
            let mut unsigned = Vec::new();
            let (payload, armor) = crate::verify_signature::split_tag(&tag, &bytes, &mut unsigned)?;
            if !armor.is_empty() {
                let name = String::from_utf8_lossy(name);
                match policy {
                    CommitSignatures::Abort => return Err(Error::invalid("encountered signed tag")),
                    CommitSignatures::WarnVerbatim => {
                        eprintln!("warning: importing a tag signature verbatim for tag '{name}'")
                    }
                    _ => {
                        if matches!(policy, CommitSignatures::WarnStrip) {
                            eprintln!("warning: stripping a tag signature for tag '{name}'");
                        }
                        if let Some(new) = policy.replace::<H>(ctx, payload.to_vec(), armor, tag.time, true)? {
                            bytes = new;
                        }
                    }
                }
            }
        }
        let id = self.objects.pack.append(ObjectKind::Tag, &bytes)?;
        self.objects.stats.record(id);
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
        // The stream puts signatures before encoding. The stored header
        // follows encoding, with continuation spaces even on empty lines.
        let (mut sha1, mut sha256) = (None, None);
        while let Some(sig) = input.required()?.strip_prefix(b"gpgsig ") {
            match self.opts.signatures {
                CommitSignatures::Abort => return Err(Error::invalid("encountered signed commit")),
                CommitSignatures::Strip | CommitSignatures::WarnStrip => {
                    if matches!(self.opts.signatures, CommitSignatures::WarnStrip) {
                        eprintln!("warning: stripping a commit signature");
                    }
                    input.data(message)?;
                    continue;
                }
                CommitSignatures::WarnVerbatim => eprintln!("warning: importing a commit signature verbatim"),
                _ => (),
            }
            let (hash, format) = token(sig)?;
            if !matches!(format, b"openpgp" | b"x509" | b"ssh" | b"unknown") {
                return Err(Error::invalid("invalid signature format in gpgsig"));
            }
            let slot = match hash {
                b"sha1" => &mut sha1,
                b"sha256" => &mut sha256,
                _ => return Err(Error::invalid("unknown git hash algorithm in gpgsig")),
            };
            slot.get_or_insert(input.data(message)?);
        }
        input.unread();
        let encoding = if let Some(value) = input.required()?.strip_prefix(b"encoding ") {
            Some(value.to_vec())
        } else {
            input.unread();
            None
        };
        input.data(|_, body| read_message(body, &mut self.message))?;
        let mut base = self.branches.get(&name).and_then(|branch| branch.tip);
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
        self.notes = self.notes.filter(|(root, _)| base.is_some_and(|tip| tip.tree == *root));
        let mut tree = match (base, self.hot.take()) {
            (Some(tip), Some((previous, tree))) if tip.tree == previous.tree => tree,
            (Some(tip), _) => Tree::Stored(tip.tree),
            (None, _) => Tree::empty(),
        };
        while let Some(line) = input.next()? {
            if line.is_empty() {
                break;
            }
            if line == b"deleteall" {
                tree = Tree::empty();
                self.notes = None;
                continue;
            }
            if !line.starts_with(b"get-mark ") && self.query(ctx, line, Some(&mut tree))? {
                continue;
            }
            if !matches!(line, [b'M' | b'D' | b'R' | b'C' | b'N', b' ', ..]) {
                input.unread();
                break;
            }
            input.with_line(|input, line| self.change(ctx, input, &mut tree, line))?;
        }
        if let Some((_, notes)) = &mut self.notes {
            notes.finish(&mut tree, &mut self.objects)?;
        }
        let root = tree.write(&mut self.objects)?;
        if let Some((id, _)) = &mut self.notes {
            *id = root;
        }
        let bytes = &mut self.objects.encoded;
        bytes.clear();
        writeln!(bytes, "tree {root}").map_err(output_error)?;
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
        let verify = self.opts.signatures.conditional() && (sha1.is_some() || sha256.is_some());
        for (header, signature) in [(b"\ngpgsig".as_slice(), sha1), (b"\ngpgsig-sha256", sha256)] {
            if let Some(signature) = signature {
                bytes.extend_from_slice(header);
                for (i, line) in signature.split(|&b| b == b'\n').enumerate() {
                    if i != 0 {
                        bytes.push(b'\n');
                    }
                    bytes.push(b' ');
                    bytes.extend_from_slice(line);
                }
            }
        }
        bytes.extend_from_slice(b"\n\n");
        bytes.extend_from_slice(&self.message);
        if verify {
            let commit = fori_history::Commit::<H>::parse(bytes)?;
            let (mut payload, mut armor) = (Vec::new(), Vec::new());
            crate::verify_signature::split_commit(&commit, bytes, &mut payload, &mut armor)?;
            if let Some(new) = self.opts.signatures.replace::<H>(ctx, payload, &armor, commit.time, false)? {
                *bytes = new;
            }
        }
        let id = self.objects.pack.append(ObjectKind::Commit, bytes)?;
        self.objects.stats.record(id);
        if let Some(mark) = mark {
            self.marks.define(&mark, id)?;
        }
        let tip = Tip { id, tree: root };
        // The cache retains at most one root, even for larger positive limits.
        if !self.opts.no_active_branches {
            self.hot = Some((tip, tree));
        }
        self.update(name, Some(tip));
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
                let missing = || Error::invalid("missing space after source");
                let (source, target) = if args.starts_with(b"\"") {
                    let end = path_end(args).map_err(|_| Error::invalid("invalid source"))?;
                    let (source, rest) = args.split_at_checked(end).ok_or_else(invalid)?;
                    (source, rest.strip_prefix(b" ").ok_or_else(missing)?)
                } else {
                    token(args).map_err(|_| missing())?
                };
                let source = field(source, &mut decoded, "source")?;
                let value =
                    tree.lookup(&mut self.objects, source)?.ok_or_else(|| Error::invalid("source path missing"))?;
                if op == b"R" {
                    tree.set(&mut self.objects, source, None)?;
                }
                tree.set(&mut self.objects, field(target, &mut decoded, "dest")?, Some(value))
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
                let rewritten = if mode == 0o160000 && !self.submodules.is_empty() {
                    self.submodules.get(&data.to_ascii_lowercase()).copied()
                } else {
                    None
                };
                if rewritten.is_none()
                    && data != b"inline"
                    && !data.starts_with(b":")
                    && Id::<H>::from_hex(data).is_none()
                {
                    if data.get(..2 * H::LEN).and_then(Id::<H>::from_hex).is_some() {
                        return Err(Error::invalid("missing space after SHA1"));
                    }
                    return Err(Error::invalid("invalid dataref"));
                }
                let target = if op == b"N" { Some(self.tip(ctx, name)?.id) } else { None };
                let name = if target.is_none() { path(name, &mut decoded)? } else { name };
                let id = if data == b"inline" {
                    if matches!(mode, 0o040000 | 0o160000) {
                        return Err(Error::invalid("expected object id"));
                    }
                    self.blob(input)?
                } else {
                    let id = match rewritten {
                        Some(id) => id,
                        None => self.resolve(ctx, data)?,
                    };
                    if id.is_null() && target.is_none() {
                        return tree.set(&mut self.objects, name, None);
                    }
                    if !id.is_null() && (mode != 0o160000 || data.starts_with(b":")) {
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
                if let Some(target) = target {
                    let notes = match &mut self.notes {
                        Some((_, notes)) => notes,
                        missing => {
                            &mut missing.insert((Id::null(), super::tree::Notes::load(tree, &mut self.objects)?)).1
                        }
                    };
                    notes.set(tree, &mut self.objects, target, id)
                } else {
                    tree.set(&mut self.objects, name, Some(Item { mode, id }))
                }
            }
            _ => Err(invalid()),
        }
    }
}
