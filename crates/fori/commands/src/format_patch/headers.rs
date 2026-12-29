//! Configuration and command-line recipients are accumulated in order.
//! Keep groups separate until resets such as --no-to have been applied.
use fori_core::{Error, Result};

#[derive(Default)]
pub(super) enum Sender {
    #[default]
    Author,
    Committer,
    Explicit(Vec<u8>),
}

impl Sender {
    pub(super) fn configured(value: Option<&[u8]>) -> Result<Self> {
        match fori_repo::config_boolean(value) {
            Ok(true) => Ok(Self::Committer),
            Ok(false) => Ok(Self::Author),
            Err(_) => Self::explicit(value.unwrap_or_default()),
        }
    }

    pub(super) fn explicit(value: &[u8]) -> Result<Self> {
        let person = super::Person::parse(value, b"");
        if person.name.is_empty()
            || person.email.is_empty()
            || !value.ends_with(b">")
            || value.contains(&b'\n')
            || value.contains(&b'\r')
        {
            return Err(Error::invalid("invalid From identity"));
        }
        if !value.is_ascii() || person.name.iter().any(|c| b",<>@;:\\\"()[]".contains(c)) {
            return Err(Error::unsupported("quoted From identity"));
        }
        Ok(Self::Explicit(value.to_vec()))
    }

    pub(super) fn resolve(&self, ctx: &super::Context<'_>) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Author => Ok(None),
            Self::Explicit(value) => Ok(Some(value.clone())),
            Self::Committer => {
                let ident = ctx.repo.config.committer()?;
                let person = super::Person::parse(&ident, b"");
                Ok(Some([person.name, b" <", person.email, b">"].concat()))
            }
        }
    }
}

/// Do this after constructing the shortlog, which groups by original author.
pub(super) fn sender(header: &mut Vec<u8>, body: &mut Vec<u8>, from: &[u8], cover: bool, force: bool) -> Result<()> {
    let marker = b"\nFrom: ";
    let start = header
        .windows(marker.len())
        .position(|s| s == marker)
        .map(|i| i + marker.len())
        .ok_or_else(|| Error::invalid("missing From header"))?;
    let original = header
        .get(start..)
        .and_then(|tail| tail.split(|&b| b == b'\n').next())
        .ok_or_else(|| Error::invalid("missing From identity"))?;
    if !cover && (force || original != from) {
        let line = [b"From: ".as_slice(), original, b"\n\n"].concat();
        body.try_reserve(line.len()).map_err(|_| Error::invalid("patch allocation"))?;
        body.splice(..0, line);
    }
    let end = start + original.len();
    header.splice(start..end, from.iter().copied());
    Ok(())
}

#[derive(Default)]
pub(super) struct Headers {
    other: Vec<u8>,
    to: Vec<u8>,
    cc: Vec<u8>,
}

impl Headers {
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
