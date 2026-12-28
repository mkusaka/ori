use super::format::Atom;
use crate::{output_error, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, Tag};
use fori_odb::ObjectStore;
use std::io::Write;

pub(super) struct Objects<'a, H: HashKind> {
    pub store: &'a ObjectStore<H>,
    pub minimum: usize,
    pub raw: Vec<u8>,
    pub loaded: Option<(Id<H>, ObjectKind)>,
}

impl<H: HashKind> Objects<'_, H> {
    fn read(&mut self, id: Id<H>) -> Result<ObjectKind> {
        if let Some((last, kind)) = self.loaded
            && last == id
        {
            return Ok(kind);
        }
        let kind = self.store.read(&id, &mut self.raw)?;
        self.loaded = Some((id, kind));
        Ok(kind)
    }

    pub(super) fn peel(&mut self, mut id: Id<H>, points: &[Id<H>]) -> Result<(Id<H>, ObjectKind, bool)> {
        let mut hit = points.contains(&id);
        for _ in 0..64 {
            let kind = self.store.header(&id)?.0;
            if kind != ObjectKind::Tag {
                return Ok((id, kind, hit));
            }
            self.read(id)?;
            id = Tag::parse(&self.raw)?.target;
            hit |= points.contains(&id);
        }
        Err(Error::corrupt("too many nested tags"))
    }

    fn oid(&self, id: Id<H>, arg: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let hex = id.hex();
        let bytes = match arg {
            b"" => hex.as_bytes(),
            b"short" => revision::abbreviated(self.store, id, &hex, self.minimum)?,
            _ => {
                let digits = arg.strip_prefix(b"short=").ok_or_else(|| Error::invalid("object name format"))?;
                revision::abbreviated(self.store, id, &hex, revision::number(digits)?)?
            }
        };
        out.extend_from_slice(bytes);
        Ok(())
    }

    pub(super) fn field(&mut self, id: Id<H>, atom: Atom<'_>, out: &mut Vec<u8>) -> Result<()> {
        let Atom { key, arg, .. } = atom;
        if key == b"objectname" {
            return self.oid(id, arg, out);
        }
        if key == b"objecttype" || key == b"objectsize" {
            let (kind, size) = self.store.header(&id)?;
            if key == b"objecttype" {
                out.extend_from_slice(kind.name().as_bytes());
            } else {
                write!(out, "{size}").map_err(output_error)?;
            }
            return Ok(());
        }
        let kind = self.read(id)?;
        let message = match kind {
            ObjectKind::Commit => {
                let c = Commit::<H>::parse(&self.raw)?;
                match key {
                    b"tree" => return self.oid(c.tree, arg, out),
                    b"parent" => {
                        for (i, parent) in c.parents().enumerate() {
                            if i != 0 {
                                out.push(b' ');
                            }
                            self.oid(parent, arg, out)?;
                        }
                        return Ok(());
                    }
                    _ => c.message(),
                }
            }
            ObjectKind::Tag => {
                let t = Tag::<H>::parse(&self.raw)?;
                match key {
                    b"object" => return self.oid(t.target, b"", out),
                    b"type" => out.extend_from_slice(t.kind.name().as_bytes()),
                    b"tag" => out.extend_from_slice(t.name),
                    _ => {}
                }
                t.message()
            }
            _ => return Ok(()),
        };
        match (key, arg) {
            (b"contents", b"") => out.extend_from_slice(message),
            (b"contents", b"size") => write!(out, "{}", message.len()).map_err(output_error)?,
            (b"subject" | b"body" | b"contents", _) => {
                let msg = message.trim_ascii_start();
                let end = msg.windows(2).position(|w| w == b"\n\n").unwrap_or(msg.len());
                let (subject, body) = msg.split_at(end);
                if key == b"body" || arg == b"body" {
                    out.extend_from_slice(body.trim_ascii_start());
                } else {
                    out.extend(subject.trim_ascii_end().iter().map(|&b| if b == b'\n' { b' ' } else { b }));
                }
            }
            _ => identity(&self.raw, kind, key, arg, out)?,
        }
        Ok(())
    }
}

fn identity(raw: &[u8], kind: ObjectKind, key: &[u8], arg: &[u8], out: &mut Vec<u8>) -> Result<()> {
    for field in [b"author".as_slice(), b"committer", b"tagger", b"creator"] {
        let Some(part) = key.strip_prefix(field) else { continue };
        let field: &[u8] = match (field, kind) {
            (b"creator", ObjectKind::Tag) => b"tagger",
            (b"creator", _) => b"committer",
            _ => field,
        };
        let Some(person) = raw
            .split(|&b| b == b'\n')
            .take_while(|s| !s.is_empty())
            .find_map(|line| line.strip_prefix(field)?.strip_prefix(b" "))
        else {
            return Ok(());
        };
        let Some(at) = person.iter().position(|&b| b == b'<') else { return Ok(()) };
        let (name, rest) = person.split_at(at);
        let Some(end) = rest.iter().position(|&b| b == b'>') else { return Ok(()) };
        let (email, date) = rest.split_at(end.saturating_add(1));
        let inner = email.strip_prefix(b"<").and_then(|v| v.strip_suffix(b">")).unwrap_or_default();
        let value = match part {
            b"" => person,
            b"name" => name.trim_ascii_end(),
            b"email" => match arg {
                b"trim" => inner,
                b"localpart" => inner.split(|&b| b == b'@').next().unwrap_or_default(),
                _ => email,
            },
            b"date" => return date_value(date.trim_ascii(), arg, out),
            _ => return Err(Error::unsupported("identity field")),
        };
        out.extend_from_slice(value);
        break;
    }
    Ok(())
}

fn date_value(raw: &[u8], arg: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let mut parts = raw.split(|&b| b == b' ');
    let seconds = parts.next().unwrap_or_default();
    match arg {
        b"raw" => out.extend_from_slice(raw),
        b"unix" => out.extend_from_slice(seconds),
        _ => {
            let invalid = || Error::invalid("invalid reference date");
            let stamp = std::str::from_utf8(seconds).ok().and_then(|s| s.parse::<i64>().ok()).ok_or_else(invalid)?;
            let zone = parts.next().ok_or_else(invalid)?;
            let [sign @ (b'+' | b'-'), a, b, c, d] = zone else { return Err(invalid()) };
            let hours = revision::number(&[*a, *b])? as i64;
            let minutes = revision::number(&[*c, *d])? as i64;
            let offset = (hours * 60 + minutes) * if *sign == b'-' { -60 } else { 60 };
            let local =
                jiff::Timestamp::new(stamp.checked_add(offset).ok_or_else(invalid)?, 0).map_err(|_| invalid())?;
            let pattern = match arg {
                b"short" => "%Y-%m-%d",
                b"iso" | b"iso8601" => "%Y-%m-%d %H:%M:%S",
                b"iso-strict" | b"iso8601-strict" => "%Y-%m-%dT%H:%M:%S",
                _ => "%a %b %-d %H:%M:%S %Y",
            };
            write!(out, "{}", local.strftime(pattern)).map_err(output_error)?;
            match arg {
                b"short" => {}
                b"iso-strict" | b"iso8601-strict" => {
                    if offset == 0 {
                        out.push(b'Z');
                    } else {
                        out.extend_from_slice(&[*sign, *a, *b, b':', *c, *d]);
                    }
                }
                _ => {
                    out.push(b' ');
                    out.extend_from_slice(zone);
                }
            }
        }
    }
    Ok(())
}
