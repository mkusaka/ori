use crate::{for_each_ref::object::date_value, revision};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;

#[derive(Default)]
pub(crate) struct Format {
    pub(crate) style: Vec<u8>,
    pub(crate) date: Vec<u8>,
    pub(crate) abbrev: bool,
    pub(crate) decorate: bool,
    pub(crate) full: bool,
    pub(crate) separator: bool,
}
impl Format {
    pub(crate) fn custom(&self) -> Option<&[u8]> {
        self.style.strip_prefix(b"format:").or_else(|| self.style.strip_prefix(b"tformat:"))
    }
    pub(crate) fn decorations(&self) -> bool {
        self.decorate || self.custom().is_some_and(|s| s.windows(2).any(|p| matches!(p, b"%d" | b"%D")))
    }
    pub(crate) fn multiline(&self) -> bool {
        self.custom().is_none() && !matches!(self.style.as_slice(), b"oneline" | b"reference")
    }
}

struct Person<'a> {
    name: &'a [u8],
    email: &'a [u8],
    date: &'a [u8],
}
impl<'a> Person<'a> {
    fn parse(raw: &'a [u8], key: &[u8]) -> Self {
        let value = raw
            .split(|&b| b == b'\n')
            .take_while(|s| !s.is_empty())
            .find_map(|s| s.strip_prefix(key))
            .unwrap_or_default();
        let mut parts = value.splitn(2, |&b| b == b'<');
        let name = parts.next().unwrap_or_default().trim_ascii_end();
        let mut rest = parts.next().unwrap_or_default().splitn(2, |&b| b == b'>');
        Self { name, email: rest.next().unwrap_or_default(), date: rest.next().unwrap_or_default().trim_ascii() }
    }
    fn print(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.name);
        out.extend_from_slice(b" <");
        out.extend_from_slice(self.email);
        out.extend_from_slice(b">\n");
    }
    fn field(&self, c: u8, date: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let fmt = match c {
            b'n' | b'N' => {
                out.extend_from_slice(self.name);
                return Ok(());
            }
            b'e' | b'E' => {
                out.extend_from_slice(self.email);
                return Ok(());
            }
            b'l' | b'L' => {
                out.extend_from_slice(self.email.split(|&b| b == b'@').next().unwrap_or_default());
                return Ok(());
            }
            b't' => b"unix",
            b'd' => date,
            b'D' => b"rfc",
            b'i' => b"iso",
            b'I' => b"iso-strict",
            b's' => b"short",
            _ => return Err(Error::unsupported("pretty identity field")),
        };
        date_value(self.date, fmt, out)
    }
}
fn message(raw: &[u8]) -> (&[u8], &[u8]) {
    let mut msg = raw;
    while let Some(i) = msg.iter().position(|&b| b == b'\n') {
        let (line, tail) = msg.split_at(i);
        if !line.trim_ascii().is_empty() {
            break;
        }
        msg = tail.strip_prefix(b"\n").unwrap_or_default();
    }
    if let Some(i) = msg.windows(2).position(|p| p == b"\n\n") {
        let (subject, body) = msg.split_at(i);
        (subject, body.trim_ascii_start())
    } else {
        (msg.trim_ascii_end(), b"")
    }
}
fn subject(s: &[u8], out: &mut Vec<u8>) {
    for (i, line) in s.split(|&b| b == b'\n').enumerate() {
        if i != 0 {
            out.push(b' ');
        }
        out.extend_from_slice(line.trim_ascii_end());
    }
}
fn indent(msg: &[u8], out: &mut Vec<u8>) {
    for line in msg.trim_ascii_end().split(|&b| b == b'\n') {
        let line = line.trim_ascii_end();
        if !line.is_empty() {
            out.extend_from_slice(b"    ");
            out.extend_from_slice(line);
        }
        out.push(b'\n');
    }
}

pub(crate) struct Entry<'a, H: HashKind> {
    pub(crate) id: Id<H>,
    pub(crate) commit: Commit<'a, H>,
    pub(crate) raw: &'a [u8],
    pub(crate) store: &'a ObjectStore<H>,
    pub(crate) minimum: usize,
    pub(crate) refs: &'a [u8],
    pub(crate) notes: &'a [u8],
}
impl<H: HashKind> Entry<'_, H> {
    fn oid(&self, id: Id<H>, short: bool, out: &mut Vec<u8>) -> Result<()> {
        let hex = id.hex();
        out.extend_from_slice(if short {
            revision::abbreviated(self.store, id, &hex, self.minimum)?
        } else {
            hex.as_bytes()
        });
        Ok(())
    }
    fn parents(&self, short: bool, out: &mut Vec<u8>) -> Result<()> {
        for (i, p) in self.commit.parents().enumerate() {
            if i != 0 {
                out.push(b' ');
            }
            self.oid(p, short, out)?;
        }
        Ok(())
    }
    fn decorate(&self, out: &mut Vec<u8>) {
        if !self.refs.is_empty() {
            out.extend_from_slice(b" (");
            out.extend_from_slice(self.refs);
            out.push(b')');
        }
    }
    pub(crate) fn render(&self, fmt: &Format, out: &mut Vec<u8>) -> Result<()> {
        let author = Person::parse(self.raw, b"author ");
        let committer = Person::parse(self.raw, b"committer ");
        let msg = self.commit.message();
        let (title, body) = message(msg);
        if let Some(mut pattern) = fmt.custom() {
            while let Some(i) = pattern.iter().position(|&b| b == b'%') {
                let (literal, rest) = pattern.split_at(i);
                out.extend_from_slice(literal);
                let mut rest = rest.strip_prefix(b"%").unwrap_or_default();
                let modifier = match rest.split_first() {
                    Some((&m @ (b'+' | b'-' | b' '), tail)) => {
                        rest = tail;
                        m
                    }
                    _ => 0,
                };
                let start = out.len();
                let Some((&c, tail)) = rest.split_first() else {
                    out.push(b'%');
                    return Ok(());
                };
                pattern = tail;
                match c {
                    b'%' => out.push(b'%'),
                    b'n' => out.push(b'\n'),
                    b'H' | b'h' => self.oid(self.id, c == b'h', out)?,
                    b'T' | b't' => self.oid(self.commit.tree, c == b't', out)?,
                    b'P' | b'p' => self.parents(c == b'p', out)?,
                    b'a' | b'c' => {
                        let (&code, next) = tail.split_first().ok_or_else(|| Error::unsupported("pretty field"))?;
                        pattern = next;
                        let person = if c == b'a' { &author } else { &committer };
                        person.field(code, &fmt.date, out)?;
                    }
                    b'd' => self.decorate(out),
                    b'D' => out.extend_from_slice(self.refs),
                    b's' => subject(title, out),
                    b'b' => out.extend_from_slice(body),
                    b'B' => out.extend_from_slice(msg),
                    b'e' => out.extend_from_slice(self.commit.encoding().unwrap_or_default()),
                    b'N' => out.extend_from_slice(self.notes),
                    b'x' => {
                        let (hex, next) = tail.split_at_checked(2).ok_or_else(|| Error::invalid("hex escape"))?;
                        out.push(
                            std::str::from_utf8(hex)
                                .ok()
                                .and_then(|s| u8::from_str_radix(s, 16).ok())
                                .ok_or_else(|| Error::invalid("hex escape"))?,
                        );
                        pattern = next;
                    }
                    _ => return Err(Error::unsupported("pretty placeholder")),
                }
                match modifier {
                    b'+' | b' ' if out.len() != start => out.insert(start, if modifier == b'+' { b'\n' } else { b' ' }),
                    b'-' if out.len() == start => {
                        while out.last() == Some(&b'\n') {
                            out.pop();
                        }
                    }
                    _ => {}
                }
            }
            out.extend_from_slice(pattern);
            return Ok(());
        }
        let style = fmt.style.as_slice();
        if style == b"reference" {
            self.oid(self.id, true, out)?;
            out.extend_from_slice(b" (");
            subject(title, out);
            out.extend_from_slice(b", ");
            date_value(author.date, if fmt.date.is_empty() { b"short" } else { &fmt.date }, out)?;
            out.push(b')');
            return Ok(());
        }
        if style == b"email" {
            out.extend_from_slice(b"From ");
            self.oid(self.id, false, out)?;
            out.extend_from_slice(b" Mon Sep 17 00:00:00 2001\nFrom: ");
            author.print(out);
            out.extend_from_slice(b"Date: ");
            date_value(author.date, b"rfc", out)?;
            out.extend_from_slice(b"\nSubject: [PATCH] ");
            subject(title, out);
            out.extend_from_slice(b"\n\n");
            out.extend_from_slice(body);
            return Ok(());
        }
        if style != b"oneline" {
            out.extend_from_slice(b"commit ");
        }
        self.oid(self.id, fmt.abbrev, out)?;
        if fmt.decorate {
            self.decorate(out);
        }
        if style == b"oneline" {
            out.push(b' ');
            subject(title, out);
            return Ok(());
        }
        out.push(b'\n');
        if style == b"raw" {
            let len = self.raw.len().saturating_sub(msg.len());
            out.extend_from_slice(self.raw.get(..len).unwrap_or_default());
            indent(msg, out);
            return Ok(());
        }
        if self.commit.parents().nth(1).is_some() {
            out.extend_from_slice(b"Merge: ");
            self.parents(true, out)?;
            out.push(b'\n');
        }
        out.extend_from_slice(if style == b"fuller" { b"Author:     " } else { b"Author: " });
        author.print(out);
        if matches!(style, b"" | b"medium" | b"fuller") {
            out.extend_from_slice(if style == b"fuller" { b"AuthorDate: " } else { b"Date:   " });
            date_value(author.date, &fmt.date, out)?;
            out.push(b'\n');
        }
        if matches!(style, b"full" | b"fuller") {
            out.extend_from_slice(if style == b"fuller" { b"Commit:     " } else { b"Commit: " });
            committer.print(out);
        }
        if style == b"fuller" {
            out.extend_from_slice(b"CommitDate: ");
            date_value(committer.date, &fmt.date, out)?;
            out.push(b'\n');
        }
        out.push(b'\n');
        indent(if style == b"short" { title } else { msg }, out);
        if !self.notes.is_empty() {
            out.extend_from_slice(b"\nNotes:\n");
            indent(self.notes, out);
        }
        Ok(())
    }
}
