use super::format::Atom;
use crate::{output_error, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, Tag};
use fori_odb::ObjectStore;
use std::io::{IsTerminal, Write};

pub(crate) fn message_lines(msg: &[u8], count: usize, out: &mut Vec<u8>) {
    for (i, part) in msg.split_inclusive(|&b| b == b'\n').take(count).enumerate() {
        if i != 0 {
            out.extend_from_slice(b"\n    ");
        }
        out.extend_from_slice(part.strip_suffix(b"\n").unwrap_or(part));
    }
}

pub(super) struct Objects<'a, H: HashKind> {
    pub store: &'a ObjectStore<H>,
    pub minimum: usize,
    pub mailmap: crate::pretty::mailmap::Map,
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

    pub(super) fn peel(&mut self, id: Id<H>, points: &[Id<H>]) -> Result<(Id<H>, ObjectKind, bool)> {
        self.loaded = None;
        let mut hit = false;
        let (id, kind) =
            fori_history::peel_with(self.store, id, fori_history::Peel::Tags, &mut self.raw, |candidate| {
                hit |= points.contains(&candidate)
            })?;
        Ok((id, kind, hit))
    }

    fn oid(&self, id: Id<H>, arg: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let hex = id.hex();
        let bytes = match arg {
            b"" => hex.as_bytes(),
            b"short" => revision::abbreviated(self.store, id, &hex, self.minimum)?,
            _ => revision::abbreviated(self.store, id, &hex, super::short_width(arg, self.minimum)?)?,
        };
        out.extend_from_slice(bytes);
        Ok(())
    }

    pub(super) fn field(&mut self, id: Id<H>, atom: Atom<'_>, out: &mut Vec<u8>) -> Result<()> {
        let Atom { key, arg, .. } = atom;
        if key == b"objectname" {
            return self.oid(id, arg, out);
        }
        if key == b"deltabase" || (key == b"objectsize" && arg == b"disk") {
            let (size, base) = self.store.storage(&id)?;
            return if key == b"deltabase" { write!(out, "{base}") } else { write!(out, "{size}") }
                .map_err(output_error);
        }
        if key == b"objecttype" || key == b"objectsize" || (key == b"raw" && arg == b"size") {
            let (kind, size) = self.store.header(&id)?;
            if key == b"objecttype" {
                out.extend_from_slice(kind.name().as_bytes());
            } else {
                write!(out, "{size}").map_err(output_error)?;
            }
            return Ok(());
        }
        let kind = self.read(id)?;
        if key == b"raw" {
            out.extend_from_slice(&self.raw);
            return Ok(());
        }
        let mut signature = b"".as_slice();
        let message = match kind {
            ObjectKind::Commit => {
                let c = Commit::<H>::parse(&self.raw)?;
                match key {
                    b"tree" => return self.oid(c.tree, arg, out),
                    b"numparent" => return write!(out, "{}", c.parents().count()).map_err(output_error),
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
                let message = t.message();
                let start = self.raw.len().saturating_sub(message.len());
                if let Some((_, range)) = t.signatures().find(|(_, range)| range.start >= start) {
                    signature = self.raw.get(range).unwrap_or_default();
                }
                message
            }
            _ => return Ok(()),
        };
        match (key, arg) {
            (b"trailers", options) => {
                crate::pretty::trailers::render(message.strip_suffix(signature).unwrap_or(message), options, out)
            }
            (b"contents", b"") => out.extend_from_slice(message),
            (b"contents", b"size") => write!(out, "{}", message.len()).map_err(output_error)?,
            (b"contents", b"signature") => out.extend_from_slice(signature),
            (b"subject" | b"body" | b"contents", _) => {
                let msg = message.strip_suffix(signature).unwrap_or(message);
                if let Some(count) = arg.strip_prefix(b"lines=") {
                    message_lines(msg, super::format::unsigned(count)?, out);
                    return Ok(());
                }
                let start = out.len();
                let mut rest = msg;
                let mut found = false;
                for line in msg.split_inclusive(|&b| b == b'\n') {
                    let line_text = line.strip_suffix(b"\n").unwrap_or(line);
                    let line_text = line_text.strip_suffix(b"\r").unwrap_or(line_text);
                    if line_text.is_empty() {
                        if found {
                            break;
                        }
                    } else if key != b"body" && arg != b"body" {
                        if found {
                            out.push(b' ');
                        }
                        out.extend_from_slice(line_text);
                    }
                    found |= !line_text.is_empty();
                    rest = rest.get(line.len()..).unwrap_or_default();
                }
                if arg == b"sanitize" {
                    let subject = out.split_off(start);
                    crate::pretty::filename(&subject, out);
                }
                if key == b"body" || arg == b"body" {
                    while let Some(next) = rest.strip_prefix(b"\n").or_else(|| rest.strip_prefix(b"\r\n")) {
                        rest = next;
                    }
                    out.extend_from_slice(rest);
                    if key == b"body" {
                        out.extend_from_slice(signature);
                    }
                }
            }
            _ => identity(&self.raw, kind, atom, &self.mailmap, out)?,
        }
        Ok(())
    }
}

fn identity(
    raw: &[u8],
    kind: ObjectKind,
    atom: Atom<'_>,
    map: &crate::pretty::mailmap::Map,
    out: &mut Vec<u8>,
) -> Result<()> {
    let Atom { key, arg, .. } = atom;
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
        let mut identity = crate::pretty::Person { name: name.trim_ascii_end(), email: inner, date };
        if atom.mailmap() {
            identity = map.apply(identity);
        }
        let value = match part {
            b"" => person,
            b"name" => identity.name,
            b"email" => {
                let mut options = arg.split(|&b| b == b',');
                if options.clone().any(|v| v == b"localpart") {
                    identity.email.split(|&b| b == b'@').next().unwrap_or_default()
                } else if options.any(|v| v == b"trim") {
                    identity.email
                } else {
                    out.push(b'<');
                    out.extend_from_slice(identity.email);
                    out.push(b'>');
                    return Ok(());
                }
            }
            b"date" => {
                let arg = date_mode(arg);
                let mode = arg.strip_suffix(b"-local").unwrap_or(arg);
                match mode {
                    b"unix" => return date_value(date.trim_ascii(), b"unix", out),
                    b"default" | b"relative" | b"raw" | b"rfc" | b"rfc2822" | b"iso-strict" | b"iso8601-strict"
                    | b"short" | b"iso8601" | b"iso" | b"human" => (),
                    _ if arg == b"local" || arg.starts_with(b"format:") || arg.starts_with(b"format-local:") => (),
                    _ => {
                        let message = if arg.starts_with(b"format") {
                            "date format missing colon separator:"
                        } else {
                            "unknown date format"
                        };
                        return Err(Error::invalid(format!("{message} {}", String::from_utf8_lossy(arg))));
                    }
                }
                return date_value(date.trim_ascii(), arg, out);
            }
            _ => return Err(Error::unsupported("identity field")),
        };
        out.extend_from_slice(value);
        break;
    }
    Ok(())
}

#[test]
fn ref_field_diagnostics() {
    let render = |field: &[u8]| {
        identity(
            b"author Test <test@example.org> 1700000000 +0000\n\n",
            ObjectKind::Commit,
            Atom::parse(field)?,
            &Default::default(),
            &mut Vec::new(),
        )
    };
    for (field, message) in [
        ("*unknown:arg", "unknown field name: *unknown:arg"),
        ("*", "malformed field name: *"),
        ("signature:bad", "unrecognized %(signature) argument: bad"),
        ("authordate:bad", "unknown date format bad"),
        ("authordate:format", "date format missing colon separator: format"),
    ] {
        assert_eq!(render(field.as_bytes()).err().map(|e| e.to_string()).as_deref(), Some(message));
    }
    assert!(render(b"taggerdate:bad").is_ok());
}

fn date_mode(arg: &[u8]) -> &[u8] {
    let Some(mode) = arg.strip_prefix(b"auto:") else { return arg };
    if std::io::stdout().is_terminal()
        || std::env::var_os("GIT_PAGER_IN_USE")
            .is_some_and(|v| fori_repo::config_boolean(Some(v.as_encoded_bytes())).unwrap_or(false))
    {
        mode
    } else {
        b"default"
    }
}

pub(crate) fn date_now() -> i64 {
    std::env::var_os("GIT_TEST_DATE_NOW").map_or_else(
        || jiff::Timestamp::now().as_second(),
        |value| {
            let value = value.as_encoded_bytes().trim_ascii_start();
            let (sign, digits) = match value {
                [b'-', rest @ ..] => (-1i64, rest),
                [b'+', rest @ ..] => (1, rest),
                _ => (1, value),
            };
            digits
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .fold(0i64, |n, b| n.saturating_mul(10).saturating_add(i64::from(b - b'0')))
                .saturating_mul(sign)
        },
    )
}

fn relative(stamp: i64, out: &mut Vec<u8>) -> Result<()> {
    let age = date_now().saturating_sub(stamp);
    if age < 0 {
        out.extend_from_slice(b"in the future");
        return Ok(());
    }
    let plural = |n| if n == 1 { "" } else { "s" };
    let mut n = age;
    for (unit, cut, divisor) in [("second", 90, 60), ("minute", 90, 60), ("hour", 36, 24)] {
        if n < cut {
            return write!(out, "{n} {unit}{} ago", plural(n)).map_err(output_error);
        }
        n = n.saturating_add(divisor / 2) / divisor;
    }
    let (n, unit) = match n {
        0..14 => (n, "day"),
        14..70 => ((n + 3) / 7, "week"),
        70..365 => ((n + 15) / 30, "month"),
        365..1825 => {
            let months = (n * 12 + 182) / 365;
            let years = months / 12;
            let rest = months % 12;
            if rest != 0 {
                return write!(out, "{years} year{}, {rest} month{} ago", plural(years), plural(rest))
                    .map_err(output_error);
            }
            (years, "year")
        }
        _ => ((n.saturating_add(183)) / 365, "year"),
    };
    write!(out, "{n} {unit}{} ago", plural(n)).map_err(output_error)
}

/// The directives that mean something else to jiff than to strftime in the C
/// locale, spelt out. A zone without a name prints nothing.
fn c_locale(pattern: &[u8], named_zone: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some((&byte, mut next)) = rest.split_first() {
        match (byte, next.split_first()) {
            (b'%', Some((&directive, after))) => {
                next = after;
                let kept = [b'%', directive];
                out.extend_from_slice(match directive {
                    b'c' => b"%a %b %e %H:%M:%S %Y",
                    b'x' => b"%m/%d/%y",
                    b'X' => b"%H:%M:%S",
                    b'r' => b"%I:%M:%S %p",
                    b'Z' if !named_zone => b"",
                    _ => &kept,
                });
            }
            _ => out.push(byte),
        }
        rest = next;
    }
    out
}

pub(crate) fn date_value(raw: &[u8], arg: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let arg = date_mode(arg);
    let mut parts = raw.split(|&b| b == b' ');
    let seconds = parts.next().unwrap_or_default();
    match arg {
        b"raw" => out.extend_from_slice(raw),
        b"unix" | b"unix-local" => out.extend_from_slice(seconds),
        _ => {
            let invalid = || Error::invalid("invalid reference date");
            let stamp = std::str::from_utf8(seconds).ok().and_then(|s| s.parse::<i64>().ok()).ok_or_else(invalid)?;
            if matches!(arg, b"relative" | b"relative-local") {
                return relative(stamp, out);
            }
            let zone = parts.next().ok_or_else(invalid)?;
            let [sign @ (b'+' | b'-'), a, b, c, d] = zone else { return Err(invalid()) };
            let hours = revision::number(&[*a, *b])? as i64;
            let minutes = revision::number(&[*c, *d])? as i64;
            let offset = (hours * 60 + minutes) * if *sign == b'-' { -60 } else { 60 };
            let seconds = stamp.checked_add(offset).ok_or_else(invalid)?;
            // Commit timestamps can exceed jiff's four-digit year range.
            // Gregorian weekdays and leap days repeat every 400 years;
            // use a representable cycle for the fixed-offset calendar.
            let (local, year_shift) = match jiff::Timestamp::new(seconds, 0) {
                Ok(time) => (time, 0),
                Err(_) if seconds > 0 => {
                    const CYCLE: i64 = 146_097 * 86_400;
                    let time = jiff::Timestamp::new(seconds % CYCLE, 0).map_err(|_| invalid())?;
                    (time, seconds / CYCLE * 400)
                }
                Err(_) => return Err(invalid()),
            };
            if matches!(arg, b"human" | b"human-local") && year_shift == 0 {
                let system = fori_repo::local_zone();
                let now = jiff::Timestamp::new(date_now(), 0).map_err(|_| invalid())?.to_zoned_datetime(system.clone());
                let date = if arg == b"human-local" {
                    jiff::Timestamp::new(stamp, 0).map_err(|_| invalid())?.to_zoned_datetime(system)
                } else {
                    local.to_zoned_datetime(jiff::tz::TimeZone::UTC)
                };
                if date.year() != now.year() {
                    return write!(out, "{}", date.strftime("%b %-d %Y")).map_err(output_error);
                }
                if date.date() == now.date() {
                    return relative(stamp, out);
                }
                let days = now.day().saturating_sub(date.day());
                if now.month() == date.month() && (1..=4).contains(&days) {
                    write!(out, "{}", date.strftime("%a %H:%M")).map_err(output_error)?;
                    if arg == b"human" && i64::from(now.offset().seconds()) != offset {
                        out.push(b' ');
                        out.extend_from_slice(zone);
                    }
                    return Ok(());
                }
                return write!(out, "{}", date.strftime("%a %b %-d %H:%M")).map_err(output_error);
            }
            if let Some(pattern) = arg.strip_prefix(b"format:") {
                let tz = jiff::tz::Offset::from_seconds(i32::try_from(offset).map_err(|_| invalid())?)
                    .map_err(|_| invalid())?;
                let time = jiff::Timestamp::new(stamp, 0)
                    .map_err(|_| invalid())?
                    .to_zoned_datetime(jiff::tz::TimeZone::fixed(tz));
                // Git has no name for a zone known only by its offset.
                let value = jiff::fmt::strtime::format(c_locale(pattern, false), &time)
                    .map_err(|_| Error::unsupported("date format"))?;
                out.extend_from_slice(value.as_bytes());
                return Ok(());
            }
            if arg == b"local" || arg.ends_with(b"-local") || arg.starts_with(b"format-local:") {
                let mut time =
                    jiff::Timestamp::new(stamp, 0).map_err(|_| invalid())?.to_zoned_datetime(fori_repo::local_zone());
                // As in Git date.c:tm_to_time_t, local years outside this range have no offset.
                if !(1970..2100).contains(&time.year()) {
                    if arg == b"raw-local" {
                        return write!(out, "{stamp} +0000").map_err(output_error);
                    }
                    time = time.datetime().to_zoned_datetime(jiff::tz::TimeZone::UTC).map_err(|_| invalid())?;
                }
                if let Some(pattern) = arg.strip_prefix(b"format-local:") {
                    let value = jiff::fmt::strtime::format(c_locale(pattern, true), &time)
                        .map_err(|_| Error::unsupported("date format"))?;
                    out.extend_from_slice(value.as_bytes());
                    return Ok(());
                }
                let pattern = match arg {
                    b"short-local" => "%Y-%m-%d",
                    b"raw-local" => "%s %z",
                    b"rfc-local" | b"rfc2822-local" => "%a, %-d %b %Y %H:%M:%S %z",
                    b"iso-strict-local" | b"iso8601-strict-local" if time.offset().seconds() == 0 => {
                        "%Y-%m-%dT%H:%M:%SZ"
                    }
                    b"iso-strict-local" | b"iso8601-strict-local" => "%Y-%m-%dT%H:%M:%S%:z",
                    b"iso-local" | b"iso8601-local" => "%Y-%m-%d %H:%M:%S %z",
                    b"local" | b"default-local" => "%a %b %-d %H:%M:%S %Y",
                    _ => return Err(Error::unsupported("local date format")),
                };
                return write!(out, "{}", time.strftime(pattern)).map_err(output_error);
            }
            let pattern = match arg {
                b"short" => "%Y-%m-%d",
                b"rfc" | b"rfc2822" => "%a, %-d %b %Y %H:%M:%S",
                b"iso" | b"iso8601" => "%Y-%m-%d %H:%M:%S",
                b"iso-strict" | b"iso8601-strict" => "%Y-%m-%dT%H:%M:%S",
                b"" | b"default" | b"normal" => "%a %b %-d %H:%M:%S %Y",
                _ => return Err(Error::unsupported("date format")),
            };
            let expanded;
            let pattern = if year_shift != 0 {
                let year = i64::from(local.to_zoned_datetime(jiff::tz::TimeZone::UTC).year()) + year_shift;
                expanded = pattern.replace("%Y", &year.to_string());
                expanded.as_str()
            } else {
                pattern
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
