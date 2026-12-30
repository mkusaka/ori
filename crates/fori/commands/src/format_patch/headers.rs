//! Configuration and command-line recipients are accumulated in order.
//! Keep groups separate until resets such as --no-to have been applied.
use fori_core::{Error, Result};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Thread {
    #[default]
    Off,
    Shallow,
    Deep,
}

impl Thread {
    pub(super) fn parse(value: Option<&[u8]>) -> Result<Self> {
        match value {
            Some(b"deep") => Ok(Self::Deep),
            Some(b"shallow") => Ok(Self::Shallow),
            _ if fori_repo::config_boolean(value)? => Ok(Self::Shallow),
            _ => Ok(Self::Off),
        }
    }
}

pub(super) fn reply_id(value: &[u8]) -> Result<&[u8]> {
    let value = value.trim_ascii();
    let id = value.strip_prefix(b"<").and_then(|v| v.strip_suffix(b">")).unwrap_or(value);
    if id.is_empty() || id.iter().any(|c| !c.is_ascii_graphic() || matches!(c, b'<' | b'>')) {
        return Err(Error::invalid("invalid in-reply-to message id"));
    }
    Ok(id)
}

pub(super) fn thread(header: &mut Vec<u8>, id: Option<Vec<u8>>, refs: &mut Vec<Vec<u8>>, remember: bool) -> Result<()> {
    let mut fields = Vec::new();
    if let Some(id) = &id {
        fields.extend_from_slice(b"Message-ID: <");
        fields.extend_from_slice(id);
        fields.extend_from_slice(b">\n");
    }
    if let Some(parent) = refs.last() {
        fields.extend_from_slice(b"In-Reply-To: <");
        fields.extend_from_slice(parent);
        fields.extend_from_slice(b">\nReferences: ");
        for (i, entry) in refs.iter().enumerate() {
            if i != 0 {
                fields.push(b'\t');
            }
            fields.push(b'<');
            fields.extend_from_slice(entry);
            fields.extend_from_slice(b">\n");
        }
    }
    if remember {
        refs.extend(id);
    }
    let pos = header.iter().position(|&b| b == b'\n').ok_or_else(|| Error::invalid("missing envelope"))?;
    header.splice(pos + 1..pos + 1, fields);
    Ok(())
}

#[test]
fn threaded_replies_keep_ancestry() -> Result<()> {
    let mut refs = vec![reply_id(b"<base>")?.to_vec()];
    let mut first = b"From envelope\nFrom: sender".to_vec();
    thread(&mut first, Some(b"one".to_vec()), &mut refs, true)?;
    let mut next = b"From envelope\nFrom: sender".to_vec();
    thread(&mut next, Some(b"two".to_vec()), &mut refs, false)?;
    assert_eq!(
        next,
        b"From envelope\nMessage-ID: <two>\nIn-Reply-To: <one>\nReferences: <base>\n\t<one>\nFrom: sender"
    );
    assert_eq!(refs.len(), 2);
    assert!(reply_id(b"bad\nheader").is_err());
    Ok(())
}

pub(super) enum Sender {
    Author,
    Committer,
    Explicit(Vec<u8>),
}

impl Sender {
    pub(super) fn configured(value: Option<&[u8]>) -> Self {
        match fori_repo::config_boolean(value) {
            Ok(true) => Self::Committer,
            Ok(false) => Self::Author,
            Err(_) => Self::Explicit(value.unwrap_or_default().to_vec()),
        }
    }

    // Only the last --from or format.from survives option parsing.
    pub(super) fn resolve(self, ctx: &super::Context<'_>) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Author => Ok(None),
            Self::Explicit(value) => {
                if value.iter().any(|c| c.is_ascii_control() && *c != b'\t') {
                    return Err(Error::invalid("invalid From identity"));
                }
                let mut delimiters = value.iter().copied().filter(|c| matches!(c, b'<' | b'>'));
                if delimiters.next() != Some(b'<') || delimiters.next() != Some(b'>') {
                    return Err(Error::invalid(format!("invalid ident line: {}", String::from_utf8_lossy(&value))));
                }
                if delimiters.next().is_some() || !super::Person::parse(&value, b"").email.is_ascii() {
                    return Err(Error::unsupported("complex From identity"));
                }
                Ok(Some(value))
            }
            Self::Committer => ctx.repo.config.committer_without_date().map(Some),
        }
    }
}

pub(super) fn sender(header: &mut Vec<u8>, person: &super::Person<'_>, encode: bool, charset: &[u8]) -> Result<()> {
    super::text::field(header, person.name, true, encode, charset)?;
    header.extend_from_slice(b" <");
    header.extend_from_slice(person.email);
    header.push(b'>');
    Ok(())
}

// A cover uses the optional timestamp in the sender ident, never the patch author's date.
pub(super) fn cover_date(raw: &[u8], header: &mut Vec<u8>) -> Result<()> {
    let digits = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
    let (seconds, tail) = raw.split_at(digits(raw));
    let [sign @ (b'+' | b'-'), rest @ ..] = tail.trim_ascii_start() else {
        return super::date_value(b"0 +0000", b"rfc", header);
    };
    let zone = &rest[..digits(rest)];
    if seconds.is_empty() || zone.is_empty() {
        return super::date_value(b"0 +0000", b"rfc", header);
    }
    let offset = crate::revision::number(zone)?;
    if offset > 9999 {
        return Err(Error::unsupported("oversized patch sender timezone"));
    }
    let sign = if *sign == b'-' && offset != 0 { '-' } else { '+' };
    let date = [seconds, format!(" {sign}{offset:04}").as_bytes()].concat();
    super::date_value(&date, b"rfc", header)
}

#[derive(Default)]
pub(super) struct Headers {
    other: Vec<u8>,
    to: Vec<u8>,
    cc: Vec<u8>,
}

impl Headers {
    pub(super) fn is_empty(&self) -> bool {
        self.other.is_empty() && self.to.is_empty() && self.cc.is_empty()
    }

    pub(super) fn add(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut value = value;
        let mut name = key;
        if key == b"--add-header" {
            while let Some(line) = value.strip_suffix(b"\n") {
                value = line;
            }
            if let Some((head, rest)) = value.split_at_checked(4) {
                if head.eq_ignore_ascii_case(b"To: ") {
                    name = b"--to";
                    value = rest;
                } else if head.eq_ignore_ascii_case(b"Cc: ") {
                    name = b"--cc";
                    value = rest;
                }
            }
        }
        if value.is_empty() || value.iter().any(|&c| matches!(c, b'\r' | b'\n' | 0)) {
            return Err(Error::unsupported("empty or multiline format-patch header"));
        }
        let (list, prefix) = match name {
            b"--to" => (&mut self.to, b"To: "),
            b"--cc" => (&mut self.cc, b"Cc: "),
            _ => {
                self.other.extend_from_slice(value);
                self.other.push(b'\n');
                return Ok(());
            }
        };
        if list.is_empty() {
            list.extend_from_slice(prefix);
        } else {
            list.extend_from_slice(b",\n    ");
        }
        list.extend_from_slice(value);
        Ok(())
    }

    pub(super) fn reset(&mut self, key: &[u8]) {
        match key {
            b"--no-to" => self.to.clear(),
            b"--no-cc" => self.cc.clear(),
            _ => *self = Self::default(),
        }
    }

    pub(super) fn append(&self, header: &mut Vec<u8>) {
        header.extend_from_slice(&self.other);
        for recipients in [&self.to, &self.cc] {
            if !recipients.is_empty() {
                header.extend_from_slice(recipients);
                header.push(b'\n');
            }
        }
    }
}
