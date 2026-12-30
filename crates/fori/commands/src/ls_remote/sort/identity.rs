//! Ref-filter identity atoms. Date formats are interpreted only when the
//! corresponding person exists, not while parsing the command line.
use crate::{
    Context,
    for_each_ref::object::date_value,
    pretty::{Person, mailmap::Map},
};
use fori_core::{Error, ObjectKind, Result};

#[derive(PartialEq)]
pub(super) struct Identity {
    who: &'static [u8],
    part: Part,
    mailmap: bool,
    pub(super) slot: usize,
}

#[derive(Default)]
pub(super) struct Value {
    pub(super) text: Vec<u8>,
    pub(super) time: Option<u64>,
}

#[derive(PartialEq)]
enum Part {
    Empty,
    Line,
    Name,
    Email { trim: bool, local: bool },
    Time,
    Date(Vec<u8>),
}

impl Identity {
    pub(super) fn parse(field: &[u8], version: bool) -> Result<Self> {
        let mut parts = field.splitn(2, |&b| b == b':');
        let name = parts.next().unwrap_or_default();
        let atom = name.strip_prefix(b"*").unwrap_or(name);
        let argument = parts.next();
        let arg = argument.unwrap_or_default();
        let invalid = |bad: &[u8]| {
            Error::invalid(format!(
                "unrecognized %({}) argument: {}",
                String::from_utf8_lossy(name),
                String::from_utf8_lossy(bad)
            ))
        };
        let (who, suffix) = [b"author".as_slice(), b"committer", b"tagger", b"creator"]
            .into_iter()
            .find_map(|who| Some((who, atom.strip_prefix(who)?)))
            .ok_or_else(|| Error::invalid("unknown identity field"))?;
        let mut mailmap = false;
        let part = match suffix {
            b"" if argument.is_none() || who == b"creator" => Part::Line,
            b"" => Part::Empty,
            b"name" => {
                if !arg.is_empty() && arg != b"mailmap" {
                    return Err(invalid(arg));
                }
                mailmap = !arg.is_empty();
                Part::Name
            }
            b"email" => {
                let (mut trim, mut local) = (false, false);
                let mut rest = Some(arg).filter(|s| !s.is_empty());
                while let Some(opts) = rest {
                    let tail = if let Some(tail) = opts.strip_prefix(b"trim") {
                        trim = true;
                        tail
                    } else if let Some(tail) = opts.strip_prefix(b"localpart") {
                        local = true;
                        tail
                    } else if let Some(tail) = opts.strip_prefix(b"mailmap") {
                        mailmap = true;
                        tail
                    } else {
                        return Err(invalid(opts));
                    };
                    rest = if tail.is_empty() {
                        None
                    } else {
                        Some(tail.strip_prefix(b",").ok_or_else(|| invalid(tail))?)
                    };
                }
                Part::Email { trim, local }
            }
            b"date" if argument.is_none() && !version => Part::Time,
            b"date" => Part::Date(argument.unwrap_or(b"default").to_vec()),
            _ => return Err(Error::invalid("unknown identity field")),
        };
        Ok(Self { who, part, mailmap, slot: 0 })
    }

    fn header(&self, kind: ObjectKind) -> Option<&'static [u8]> {
        match (kind, self.who) {
            (ObjectKind::Commit, b"author") => Some(b"author "),
            (ObjectKind::Commit, b"committer" | b"creator") => Some(b"committer "),
            (ObjectKind::Tag, b"tagger" | b"creator") => Some(b"tagger "),
            _ => None,
        }
    }

    pub(super) fn numeric(&self) -> bool {
        matches!(self.part, Part::Time)
    }

    pub(super) fn render(
        &self,
        kind: ObjectKind,
        raw: &[u8],
        ctx: &Context<'_>,
        map: &mut Option<Map>,
    ) -> Result<Value> {
        let Some(prefix) = self.header(kind) else { return Ok(Value::default()) };
        let Some(line) = raw.split(|&b| b == b'\n').take_while(|s| !s.is_empty()).find_map(|s| s.strip_prefix(prefix))
        else {
            return Ok(Value::default());
        };
        let mut person = Person::parse(line, b"");
        if self.mailmap {
            if map.is_none() {
                let mut loaded = Map::default();
                loaded.load(ctx)?;
                *map = Some(loaded);
            }
            if let Some(map) = map {
                person = map.apply(person);
            }
        }
        let mut out = Vec::new();
        let time = if matches!(self.part, Part::Time | Part::Date(_)) {
            let seconds = person.date.split(|&b| b == b' ').next().unwrap_or_default();
            Some(
                std::str::from_utf8(seconds)
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|&s| s != u64::MAX)
                    .unwrap_or(0),
            )
        } else {
            None
        };
        match &self.part {
            Part::Empty | Part::Time => (),
            Part::Line => out.extend_from_slice(line),
            Part::Name => out.extend_from_slice(person.name),
            Part::Email { local: true, .. } => {
                out.extend_from_slice(person.email.split(|&b| b == b'@').next().unwrap_or_default())
            }
            Part::Email { trim: true, .. } => out.extend_from_slice(person.email),
            Part::Email { .. } => {
                out.push(b'<');
                out.extend_from_slice(person.email);
                out.push(b'>');
            }
            Part::Date(format) => {
                let mode = format.strip_suffix(b"-local").unwrap_or(format);
                if !matches!(
                    mode,
                    b"unix"
                        | b"raw"
                        | b"default"
                        | b"short"
                        | b"iso"
                        | b"iso8601"
                        | b"iso-strict"
                        | b"iso8601-strict"
                        | b"rfc"
                        | b"rfc2822"
                        | b"human"
                        | b"relative"
                ) && format != b"local"
                    && !format.starts_with(b"format:")
                    && !format.starts_with(b"format-local:")
                    && !format.starts_with(b"auto:")
                {
                    let message = if format.starts_with(b"format") {
                        "date format missing colon separator:"
                    } else {
                        "unknown date format"
                    };
                    return Err(Error::invalid(format!("{message} {}", String::from_utf8_lossy(format))));
                }
                if !person.date.is_empty() {
                    date_value(person.date, format, &mut out)?;
                }
            }
        }
        Ok(Value { text: out, time })
    }
}
