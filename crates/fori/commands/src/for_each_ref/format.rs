use fori_core::{Error, HashKind, Id, Result};

/// Verify commands must render the object just authenticated; looking the
/// name up again would allow a concurrent ref update to change the output.
pub(crate) struct VerifiedFormat<'a>(Format<'a>);

impl<'a> VerifiedFormat<'a> {
    pub(crate) fn parse(input: &'a [u8]) -> Result<Self> {
        let format = Format::parse(input)?;
        for atom in format.atoms() {
            if atom.peel
                || !atom.arg.is_empty()
                || !matches!(atom.key, b"tag" | b"refname" | b"objectname" | b"object" | b"type" | b"objecttype")
            {
                return Err(Error::unsupported("verified tag format atom"));
            }
        }
        Ok(Self(format))
    }

    pub(crate) fn render<H: HashKind>(
        &mut self,
        name: &[u8],
        id: Id<H>,
        tag: &fori_history::Tag<'_, H>,
    ) -> Result<Vec<u8>> {
        let mut line = Vec::new();
        self.0.render(&mut line, |atom, out| {
            match atom.key {
                b"tag" => out.extend_from_slice(tag.name),
                b"refname" => out.extend_from_slice(name),
                b"objectname" => out.extend_from_slice(id.hex().as_bytes()),
                b"object" => out.extend_from_slice(tag.target.hex().as_bytes()),
                b"type" => out.extend_from_slice(tag.kind.name().as_bytes()),
                b"objecttype" => out.extend_from_slice(b"tag"),
                _ => return Err(Error::invalid("invalid verified tag field")),
            }
            Ok(())
        })?;
        Ok(line)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Atom<'a> {
    pub peel: bool,
    pub key: &'a [u8],
    pub arg: &'a [u8],
}

impl<'a> Atom<'a> {
    pub(super) fn parse(spec: &'a [u8]) -> Result<Self> {
        let peel = spec.starts_with(b"*");
        let mut pair = spec.strip_prefix(b"*").unwrap_or(spec).splitn(2, |&c| c == b':');
        let key = pair.next().unwrap_or_default();
        let arg = pair.next().unwrap_or_default();
        if matches!(key, b"objectname" | b"tree" | b"parent")
            && let Some(n) = arg.strip_prefix(b"short=")
            && crate::revision::number(n)? == 0
        {
            return Err(Error::invalid("object abbreviation must be positive"));
        }
        let invalid_arg = |rest: &[u8]| {
            Error::invalid(format!(
                "unrecognized %({}) argument: {}",
                String::from_utf8_lossy(key),
                String::from_utf8_lossy(rest)
            ))
        };
        let valid = match key {
            b"refname" | b"symref" | b"upstream" | b"push" => {
                let name = matches!(arg, b"" | b"short")
                    || [b"lstrip=".as_slice(), b"rstrip=", b"strip="].iter().any(|s| arg.starts_with(s));
                if !name && matches!(key, b"refname" | b"symref") {
                    return Err(invalid_arg(arg));
                }
                name || matches!(
                    arg,
                    b"track" | b"trackshort" | b"track,nobracket" | b"nobracket,track" | b"remotename" | b"remoteref"
                )
            }
            b"objectname" | b"tree" | b"parent" => matches!(arg, b"" | b"short") || arg.starts_with(b"short="),
            b"subject" => matches!(arg, b"" | b"sanitize"),
            b"objecttype" | b"objectsize" | b"HEAD" | b"tag" | b"type" | b"object" | b"body" | b"worktreepath"
            | b"numparent" => arg.is_empty(),
            b"is-base" => !peel && !arg.is_empty(),
            b"raw" => matches!(arg, b"" | b"size"),
            b"contents" => {
                if let Some(count) = arg.strip_prefix(b"lines=") {
                    crate::revision::number(count).map_err(|_| {
                        Error::invalid(format!("positive value expected contents:{}", String::from_utf8_lossy(arg)))
                    })?;
                    true
                } else {
                    matches!(arg, b"" | b"subject" | b"body" | b"size" | b"signature")
                }
            }
            b"author" | b"committer" | b"tagger" | b"creator" => arg.is_empty(),
            b"authorname" | b"committername" | b"taggername" => matches!(arg, b"" | b"mailmap"),
            b"authoremail" | b"committeremail" | b"taggeremail" => {
                let mut rest = arg;
                if !rest.is_empty() {
                    loop {
                        let tail = [b"trim".as_slice(), b"localpart", b"mailmap"]
                            .iter()
                            .find_map(|v| rest.strip_prefix(*v))
                            .ok_or_else(|| invalid_arg(rest))?;
                        if tail.is_empty() {
                            break;
                        }
                        rest = tail.strip_prefix(b",").ok_or_else(|| invalid_arg(tail))?;
                    }
                }
                true
            }
            b"authordate" | b"committerdate" | b"taggerdate" | b"creatordate" => {
                matches!(
                    arg,
                    b"unix"
                        | b"default"
                        | b"default-local"
                        | b"short-local"
                        | b"iso8601-local"
                        | b"iso-local"
                        | b"raw"
                        | b""
                        | b"iso"
                        | b"iso8601"
                        | b"iso-strict"
                        | b"iso8601-strict"
                        | b"short"
                        | b"relative"
                        | b"rfc"
                        | b"rfc2822"
                        | b"local"
                ) || arg.starts_with(b"format:")
                    || arg.starts_with(b"format-local:")
            }
            _ => false,
        };
        if !valid {
            if key == b"rest" {
                return Err(Error::invalid("this command reject atom %(rest)"));
            }
            return Err(Error::unsupported("reference format atom"));
        }
        Ok(Self { peel, key, arg })
    }
}

impl Atom<'_> {
    pub(super) fn mailmap(self) -> bool {
        (self.key.ends_with(b"email") || self.key.ends_with(b"name"))
            && self.arg.split(|&b| b == b',').any(|v| v == b"mailmap")
    }
}

enum Token<'a> {
    Text(Vec<u8>),
    Field(Atom<'a>),
    If(&'a [u8]),
    Then,
    Else,
    End,
}

pub(super) struct Format<'a> {
    tokens: Vec<Token<'a>>,
    stack: Vec<Frame<'a>>,
    pub(super) shell: bool,
}

struct Frame<'a> {
    start: usize,
    test: &'a [u8],
    keep: bool,
}

impl<'a> Format<'a> {
    pub(super) fn atoms(&self) -> impl Iterator<Item = Atom<'a>> + '_ {
        self.tokens.iter().filter_map(|t| if let Token::Field(atom) = t { Some(*atom) } else { None })
    }

    pub(super) fn has(&self, key: &[u8]) -> bool {
        self.tokens.iter().any(|t| matches!(t,Token::Field(a) if a.key==key))
    }

    pub(super) fn parse(mut s: &'a [u8]) -> Result<Self> {
        let mut tokens = Vec::new();
        let mut text = Vec::new();
        let mut nesting = Vec::new();
        let invalid = || Error::invalid("invalid conditional format");
        while let Some((&byte, rest)) = s.split_first() {
            s = rest;
            if byte != b'%' {
                text.push(byte);
                continue;
            }
            if let Some(rest) = s.strip_prefix(b"%") {
                text.push(b'%');
                s = rest;
                continue;
            }
            if let Some((digits, rest)) = s.split_at_checked(2)
                && digits.iter().all(u8::is_ascii_hexdigit)
            {
                let hex = std::str::from_utf8(digits).map_err(|_| invalid())?;
                text.push(u8::from_str_radix(hex, 16).map_err(|_| invalid())?);
                s = rest;
                continue;
            }
            let Some(rest) = s.strip_prefix(b"(") else {
                text.push(b'%');
                continue;
            };
            let end = rest.iter().position(|&b| b == b')').ok_or_else(invalid)?;
            let (name, tail) = rest.split_at(end);
            s = tail.strip_prefix(b")").ok_or_else(invalid)?;
            if !text.is_empty() {
                tokens.push(Token::Text(std::mem::take(&mut text)));
            }
            let token = match name {
                b"if" => {
                    nesting.push(0);
                    Token::If(b"")
                }
                _ if name.starts_with(b"if:equals=") || name.starts_with(b"if:notequals=") => {
                    nesting.push(0);
                    Token::If(name.strip_prefix(b"if:").ok_or_else(invalid)?)
                }
                b"then" => {
                    let Some(stage @ 0) = nesting.last_mut() else { return Err(invalid()) };
                    *stage = 1;
                    Token::Then
                }
                b"else" => {
                    let Some(stage @ 1) = nesting.last_mut() else { return Err(invalid()) };
                    *stage = 2;
                    Token::Else
                }
                b"end" => {
                    if !matches!(nesting.pop(), Some(1 | 2)) {
                        return Err(invalid());
                    }
                    Token::End
                }
                _ => Token::Field(Atom::parse(name)?),
            };
            tokens.push(token);
        }
        if !nesting.is_empty() {
            return Err(invalid());
        }
        if !text.is_empty() {
            tokens.push(Token::Text(text));
        }
        Ok(Self { tokens, stack: Vec::new(), shell: false })
    }

    pub(super) fn render(
        &mut self,
        out: &mut Vec<u8>,
        mut field: impl FnMut(Atom<'a>, &mut Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let invalid = || Error::invalid("invalid conditional format");
        let mut unquoted = Vec::new();
        for token in &self.tokens {
            // Only the outermost expansion is quoted, never its condition or individual arms.
            let quote = self.shell && (!self.stack.is_empty() || !matches!(token, Token::Text(_)));
            let target = if quote { &mut unquoted } else { &mut *out };
            match token {
                Token::Text(bytes) => target.extend_from_slice(bytes),
                Token::Field(atom) => field(*atom, target)?,
                Token::If(test) => self.stack.push(Frame { start: target.len(), test, keep: false }),
                Token::Then => {
                    let f = self.stack.last_mut().ok_or_else(invalid)?;
                    let value = target.get(f.start..).ok_or_else(invalid)?;
                    f.keep = if let Some(v) = f.test.strip_prefix(b"equals=") {
                        v == value
                    } else if let Some(v) = f.test.strip_prefix(b"notequals=") {
                        v != value
                    } else {
                        !value.trim_ascii().is_empty()
                    };
                    target.truncate(f.start);
                }
                Token::Else => {
                    let f = self.stack.last_mut().ok_or_else(invalid)?;
                    if !f.keep {
                        target.truncate(f.start);
                    }
                    f.start = target.len();
                    f.keep = !f.keep;
                }
                Token::End => {
                    let f = self.stack.pop().ok_or_else(invalid)?;
                    if !f.keep {
                        target.truncate(f.start);
                    }
                }
            }
            if quote && self.stack.is_empty() {
                out.push(b'\'');
                for byte in unquoted.drain(..) {
                    if matches!(byte, b'\'' | b'!') {
                        out.extend_from_slice(&[b'\'', b'\\', byte, b'\'']);
                    } else {
                        out.push(byte);
                    }
                }
                out.push(b'\'');
            }
        }
        Ok(())
    }
}
