use fori_core::{Error, HashKind, Id, Result};

/// Verify commands must render the object just authenticated; looking the
/// name up again would allow a concurrent ref update to change the output.
pub(crate) struct VerifiedFormat<'a>(Format<'a>);

impl<'a> VerifiedFormat<'a> {
    pub(crate) fn parse(input: &'a [u8]) -> Result<Self> {
        let format = Format::parse(input, None)?;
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
        let (key, arg) = match (key, arg) {
            (b"contents", b"trailers") => (b"trailers".as_slice(), b"".as_slice()),
            (b"contents", arg) if let Some(options) = arg.strip_prefix(b"trailers:") => {
                (b"trailers".as_slice(), options)
            }
            pair => pair,
        };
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
            b"subject" if matches!(arg, b"" | b"sanitize") => true,
            b"subject" => return Err(invalid_arg(arg)),
            b"HEAD" if !arg.is_empty() => return Err(Error::invalid("%(HEAD) does not take arguments")),
            b"objectsize" => matches!(arg, b"" | b"disk"),
            b"trailers" => {
                if crate::pretty::trailers::Settings::parse(arg).is_none() {
                    if arg == b"key" {
                        return Err(Error::invalid("expected %(trailers:key=<value>)"));
                    }
                    return Err(Error::invalid(format!(
                        "unknown %(trailers) argument: {}",
                        String::from_utf8_lossy(arg)
                    )));
                }
                true
            }
            b"ahead-behind" => {
                if arg.is_empty() {
                    return Err(Error::invalid("expected format: %(ahead-behind:<committish>)"));
                }
                !peel
            }
            b"describe" => {
                let mut rest = arg;
                while !rest.is_empty() {
                    let mut options = rest.splitn(2, |&b| b == b',');
                    let option = options.next().unwrap_or_default();
                    let mut pair = option.splitn(2, |&b| b == b'=');
                    match (pair.next().unwrap_or_default(), pair.next()) {
                        (b"tags", _) | (b"match" | b"exclude" | b"abbrev", Some(_)) => (),
                        (b"abbrev", None) => return Err(Error::invalid("argument expected for describe:abbrev")),
                        (b"match" | b"exclude", None) => {
                            return Err(Error::invalid(format!(
                                "value expected describe:{}=",
                                String::from_utf8_lossy(option)
                            )));
                        }
                        _ => return Err(invalid_arg(rest)),
                    }
                    rest = options.next().unwrap_or_default();
                }
                true
            }
            b"objecttype" | b"deltabase" | b"HEAD" | b"tag" | b"type" | b"object" | b"body" | b"worktreepath"
            | b"numparent" => arg.is_empty(),
            b"is-base" => !peel && !arg.is_empty(),
            b"raw" => matches!(arg, b"" | b"size"),
            b"contents" if arg.starts_with(b"trailers") => return Err(invalid_arg(arg)),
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
                        | b"relative-local"
                        | b"raw-local"
                        | b"rfc-local"
                        | b"rfc2822-local"
                        | b"iso-strict-local"
                        | b"iso8601-strict-local"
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

#[derive(Clone, Copy)]
struct Align<'a> {
    width: usize,
    position: &'a [u8],
}

impl<'a> Align<'a> {
    fn parse(options: &'a [u8]) -> Result<Self> {
        let mut width = None;
        let mut position = b"left".as_slice();
        for item in options.split(|&b| b == b',') {
            let value = item.strip_prefix(b"position=").unwrap_or(item);
            if matches!(value, b"left" | b"middle" | b"right") {
                position = value;
            } else {
                let n = crate::revision::number(item.strip_prefix(b"width=").unwrap_or(item))?;
                if n > 16_384 {
                    return Err(Error::unsupported("excessive alignment width"));
                }
                width = Some(n);
            }
        }
        Ok(Self { width: width.ok_or_else(|| Error::invalid("missing alignment width"))?, position })
    }

    fn pad(self, out: &mut Vec<u8>, start: usize) {
        let columns = crate::shortlog::columns(out.get(start..).unwrap_or_default(), true);
        let spaces = self.width.saturating_sub(columns);
        let left = match self.position {
            b"right" => spaces,
            b"middle" => spaces / 2,
            _ => 0,
        };
        out.extend(std::iter::repeat_n(b' ', spaces));
        if left != 0
            && let Some(field) = out.get_mut(start..)
        {
            field.rotate_right(left);
        }
    }
}

enum Token<'a> {
    Colour(Vec<u8>),
    Align(Align<'a>),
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
    pub(super) quote: Option<super::quote::Quote>,
}

struct Frame<'a> {
    start: usize,
    test: &'a [u8],
    keep: bool,
    align: Option<Align<'a>>,
}

impl<'a> Format<'a> {
    pub(super) fn atoms(&self) -> impl Iterator<Item = Atom<'a>> + '_ {
        self.tokens.iter().filter_map(|t| if let Token::Field(atom) = t { Some(*atom) } else { None })
    }

    pub(super) fn has(&self, key: &[u8]) -> bool {
        self.tokens.iter().any(|t| matches!(t,Token::Field(a) if a.key==key))
    }

    pub(super) fn parse(mut s: &'a [u8], colour: Option<bool>) -> Result<Self> {
        let mut tokens = Vec::new();
        let mut reset = false;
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
                b"color" | b"color:" => return Err(Error::invalid("expected format: %(color:<color>)")),
                _ if let Some(value) = name.strip_prefix(b"color:") => {
                    let enabled = colour.ok_or_else(|| Error::unsupported("verified tag format atom"))?;
                    let code = crate::colour::parse(value).map_err(|_| {
                        let value = String::from_utf8_lossy(value);
                        eprintln!("error: invalid color value: {value}");
                        Error::invalid(format!("unrecognized color: %(color:{value})"))
                    })?;
                    reset = enabled && value != b"reset";
                    Token::Colour(if enabled { code } else { Vec::new() })
                }
                _ if let Some(options) = name.strip_prefix(b"align:") => {
                    nesting.push(3);
                    Token::Align(Align::parse(options)?)
                }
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
                    if !matches!(nesting.pop(), Some(1..=3)) {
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
        if reset {
            tokens.push(Token::Colour(b"\x1b[m".to_vec()));
        }
        Ok(Self { tokens, stack: Vec::new(), quote: None })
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
            let quote = self.quote.filter(|_| !self.stack.is_empty() || !matches!(token, Token::Text(_)));
            let target = if quote.is_some() { &mut unquoted } else { &mut *out };
            match token {
                Token::Text(bytes) | Token::Colour(bytes) => target.extend_from_slice(bytes),
                Token::Field(atom) => field(*atom, target)?,
                Token::If(test) => self.stack.push(Frame { start: target.len(), test, keep: false, align: None }),
                Token::Align(align) => {
                    self.stack.push(Frame { start: target.len(), test: b"", keep: true, align: Some(*align) })
                }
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
                    if let Some(align) = f.align {
                        align.pad(target, f.start);
                    } else if !f.keep {
                        target.truncate(f.start);
                    }
                }
            }
            if let Some(style) = quote
                && self.stack.is_empty()
            {
                style.append(&unquoted, out);
                unquoted.clear();
            }
        }
        Ok(())
    }
}
