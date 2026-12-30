use super::{ParseError, Quote};
use fori_core::{Error, HashKind, Id, Result};

/// Verify commands must render the object just authenticated; looking the
/// name up again would allow a concurrent ref update to change the output.
pub(crate) struct VerifiedFormat<'a>(Format<'a>);

impl<'a> VerifiedFormat<'a> {
    pub(crate) fn parse(input: &'a [u8]) -> Result<Self> {
        let format = Format::parse(input, None, None).map_err(ParseError::fatal)?;
        format.check_nesting()?;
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
    pub push_remote: bool,
    pub key: &'a [u8],
    pub arg: &'a [u8],
}

pub(super) fn unsigned(value: &[u8]) -> Result<usize> {
    std::str::from_utf8(value.trim_ascii_start())
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .map(|n| n as usize)
        .ok_or_else(|| Error::invalid("invalid unsigned field argument"))
}

pub(super) fn strip_count(arg: &[u8]) -> Result<i32> {
    let (side, value) = if let Some(value) = arg.strip_prefix(b"rstrip=") {
        ("rstrip", value)
    } else if let Some(value) = arg.strip_prefix(b"lstrip=").or_else(|| arg.strip_prefix(b"strip=")) {
        ("lstrip", value)
    } else {
        return Err(Error::unsupported("reference name argument"));
    };
    std::str::from_utf8(value.trim_ascii_start()).ok().and_then(|s| s.parse().ok()).ok_or_else(|| {
        Error::invalid(format!("Integer value expected refname:{side}={}", String::from_utf8_lossy(value)))
    })
}

impl<'a> Atom<'a> {
    pub(super) fn parse(spec: &'a [u8]) -> Result<Self> {
        if matches!(spec, b"" | b"*") {
            return Err(Error::invalid(format!("malformed field name: {}", String::from_utf8_lossy(spec))));
        }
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
            && !matches!(unsigned(n), Ok(1..))
        {
            return Err(Error::invalid(format!(
                "positive value expected '{}' in %({})",
                String::from_utf8_lossy(n),
                String::from_utf8_lossy(spec)
            )));
        }
        let invalid_arg = |rest: &[u8]| {
            Error::invalid(format!(
                "unrecognized %({}) argument: {}",
                String::from_utf8_lossy(key),
                String::from_utf8_lossy(rest)
            ))
        };
        let mut push_remote = false;
        let mut arg = arg;
        let valid = match key {
            b"refname" | b"symref" | b"upstream" | b"push" => {
                let name = matches!(arg, b"" | b"short")
                    || [b"lstrip=".as_slice(), b"rstrip=", b"strip="].iter().any(|s| arg.starts_with(s));
                if name && arg.contains(&b'=') {
                    strip_count(arg)?;
                }
                if !name {
                    if matches!(key, b"refname" | b"symref") {
                        return Err(invalid_arg(arg));
                    }
                    let mut field = b"".as_slice();
                    let mut bare = false;
                    for part in arg.split(|&c| c == b',') {
                        match part {
                            b"nobracket" => bare = true,
                            b"track" | b"trackshort" => field = part,
                            b"remotename" | b"remoteref" => {
                                push_remote = key == b"push";
                                field = part;
                            }
                            _ => return Err(invalid_arg(arg)),
                        }
                    }
                    arg = if bare && field == b"track" { b"track,nobracket" } else { field };
                }
                true
            }
            b"objectname" | b"tree" | b"parent" => matches!(arg, b"" | b"short") || arg.starts_with(b"short="),
            b"signature" => match arg {
                b"" | b"grade" | b"key" | b"signer" | b"fingerprint" | b"primarykeyfingerprint" | b"trustlevel" => true,
                _ => return Err(invalid_arg(arg)),
            },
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
            b"ahead-behind" | b"is-base" => {
                if arg.is_empty() {
                    return Err(Error::invalid(format!(
                        "expected format: %({}:<committish>)",
                        String::from_utf8_lossy(key)
                    )));
                }
                true
            }
            b"describe" => {
                let mut rest = arg;
                while !rest.is_empty() {
                    let mut options = rest.splitn(2, |&b| b == b',');
                    let option = options.next().unwrap_or_default();
                    let mut pair = option.splitn(2, |&b| b == b'=');
                    match (pair.next().unwrap_or_default(), pair.next()) {
                        (b"tags", value) if fori_repo::config_boolean(value).is_ok() => (),
                        (b"abbrev", None | Some(b"")) => {
                            return Err(Error::invalid("argument expected for describe:abbrev"));
                        }
                        (b"abbrev", Some(value)) => {
                            let n =
                                std::str::from_utf8(value.trim_ascii_start()).ok().and_then(|s| s.parse::<i64>().ok());
                            if !matches!(n, Some(0..)) {
                                let reason = if n.is_none() { "cannot fully parse" } else { "positive value expected" };
                                return Err(Error::invalid(format!(
                                    "{reason} describe:{}",
                                    String::from_utf8_lossy(rest)
                                )));
                            }
                        }
                        (b"match" | b"exclude", None | Some(b"")) => {
                            return Err(Error::invalid(format!(
                                "value expected describe:{}=",
                                String::from_utf8_lossy(option.strip_suffix(b"=").unwrap_or(option))
                            )));
                        }
                        (b"match" | b"exclude", Some(_)) => (),
                        _ => return Err(invalid_arg(rest)),
                    }
                    rest = options.next().unwrap_or_default();
                }
                true
            }
            b"objecttype" | b"deltabase" | b"HEAD" | b"tag" | b"type" | b"object" | b"body" | b"worktreepath"
            | b"numparent" => arg.is_empty(),
            b"raw" => matches!(arg, b"" | b"size"),
            b"contents" if arg.starts_with(b"trailers") => return Err(invalid_arg(arg)),
            b"contents" => {
                if let Some(count) = arg.strip_prefix(b"lines=") {
                    unsigned(count).map_err(|_| {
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
                // Git parses the date mode only when a matching identity exists.
                let arg = if spec.contains(&b':') { arg } else { b"default" };
                return Ok(Self { peel, push_remote, key, arg });
            }
            b"flag" => true,
            b"color" | b"align" | b"if" | b"then" | b"else" | b"end" | b"rest" => false,
            _ => return Err(Error::invalid(format!("unknown field name: {}", String::from_utf8_lossy(spec)))),
        };
        if !valid {
            if key == b"rest" {
                return Err(Error::invalid("this command reject atom %(rest)"));
            }
            return Err(Error::unsupported("reference format atom"));
        }
        Ok(Self { peel, push_remote, key, arg })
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
        if options.is_empty() {
            return Err(Error::invalid("expected format: %(align:<width>,<position>)"));
        }
        let mut width = None;
        let mut position = b"left".as_slice();
        for item in options.split(|&b| b == b',') {
            let value = item.strip_prefix(b"position=").unwrap_or(item);
            if matches!(value, b"left" | b"middle" | b"right") {
                position = value;
            } else if item.starts_with(b"position=") {
                return Err(Error::invalid(format!("unrecognized position:{}", String::from_utf8_lossy(value))));
            } else {
                let digits = item.strip_prefix(b"width=").unwrap_or(item);
                width = std::str::from_utf8(digits.trim_ascii_start()).ok().and_then(|s| s.parse::<u32>().ok());
                if width.is_none() {
                    let message = if item.starts_with(b"width=") { "width:" } else { "%(align) argument: " };
                    return Err(Error::invalid(format!("unrecognized {message}{}", String::from_utf8_lossy(digits))));
                }
            }
        }
        let Some(width) = width.filter(|&n| n != u32::MAX) else {
            return Err(Error::invalid("positive width expected with the %(align) atom"));
        };
        if width > 16_384 {
            return Err(Error::unsupported("excessive alignment width"));
        }
        Ok(Self { width: width as usize, position })
    }

    fn pad(self, out: &mut Vec<u8>, start: usize) {
        // Alignment consumes a C string, unlike literal text outside the field.
        if let Some(n) = out.get(start..).and_then(|s| s.iter().position(|&b| b == 0)) {
            out.truncate(start + n);
        }
        // Git counts printable characters even inside a color escape sequence.
        let field = out.get(start..).unwrap_or_default();
        let columns = std::str::from_utf8(field).map_or(field.len(), |text| {
            text.split(char::is_control).map(|s| crate::shortlog::columns(s.as_bytes(), true)).sum()
        });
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

enum Stage {
    Align,
    Condition,
    Then,
    Else,
}

impl Token<'_> {
    fn nest(&self, stack: &mut Vec<Stage>) -> std::result::Result<(), &'static str> {
        match self {
            Self::Align(_) => stack.push(Stage::Align),
            Self::If(_) => stack.push(Stage::Condition),
            Self::Then => match stack.last_mut() {
                Some(stage @ Stage::Condition) => *stage = Stage::Then,
                Some(Stage::Then | Stage::Else) => return Err("format: %(then) atom used more than once"),
                _ => return Err("format: %(then) atom used without a %(if) atom"),
            },
            Self::Else => match stack.last_mut() {
                Some(stage @ Stage::Then) => *stage = Stage::Else,
                Some(Stage::Condition) => return Err("format: %(else) atom used without a %(then) atom"),
                Some(Stage::Else) => return Err("format: %(else) atom used more than once"),
                _ => return Err("format: %(else) atom used without a %(if) atom"),
            },
            Self::End => match stack.pop() {
                Some(Stage::Condition) => return Err("format: %(if) atom used without a %(then) atom"),
                None => return Err("format: %(end) atom used without corresponding atom"),
                _ => (),
            },
            _ => (),
        }
        Ok(())
    }
}

pub(super) struct Format<'a> {
    tokens: Vec<Token<'a>>,
    stack: Vec<Frame<'a>>,
    nesting_error: Option<&'static str>,
    quote: Option<Quote>,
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

    pub(super) fn parse(
        mut s: &'a [u8],
        colour: Option<bool>,
        quote: Option<Quote>,
    ) -> std::result::Result<Self, ParseError> {
        let mut tokens = Vec::new();
        let mut reset = false;
        let mut text = Vec::new();
        let mut nesting = Vec::new();
        let mut nesting_error = None;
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
            let end = rest.iter().position(|&b| b == b')').ok_or_else(|| {
                ParseError::Usage(format!("malformed format string %({}", String::from_utf8_lossy(rest)))
            })?;
            let (name, tail) = rest.split_at(end);
            s = tail.strip_prefix(b")").ok_or_else(invalid)?;
            if !text.is_empty() {
                tokens.push(Token::Text(std::mem::take(&mut text)));
            }
            let control = name.strip_prefix(b"*").unwrap_or(name);
            let mut parts = control.splitn(2, |&c| c == b':');
            let key = parts.next().unwrap_or_default();
            let arg = parts.next().unwrap_or_default();
            let token = match key {
                b"color" if arg.is_empty() => return Err(Error::invalid("expected format: %(color:<color>)").into()),
                b"color" => {
                    let value = arg;
                    let enabled = colour.ok_or_else(|| Error::unsupported("verified tag format atom"))?;
                    let code = crate::colour::parse(value).map_err(|_| {
                        let value = String::from_utf8_lossy(value);
                        eprintln!("error: invalid color value: {value}");
                        Error::invalid(format!("unrecognized color: %(color:{value})"))
                    })?;
                    if name.starts_with(b"color:") {
                        reset = enabled && value != b"reset";
                    }
                    Token::Colour(if enabled { code } else { Vec::new() })
                }
                b"align" => Token::Align(Align::parse(arg)?),
                b"if" => {
                    if !arg.is_empty() && !arg.starts_with(b"equals=") && !arg.starts_with(b"notequals=") {
                        return Err(Error::invalid(format!(
                            "unrecognized %(if) argument: {}",
                            String::from_utf8_lossy(arg)
                        ))
                        .into());
                    }
                    Token::If(arg)
                }
                b"then" => Token::Then,
                b"else" => Token::Else,
                b"end" => Token::End,
                _ => {
                    let atom = Atom::parse(name)?;
                    if atom.key == b"raw"
                        && atom.arg.is_empty()
                        && matches!(quote, Some(Quote::Shell | Quote::Python | Quote::Tcl))
                    {
                        let field = String::from_utf8_lossy(name);
                        return Err(Error::invalid(format!(
                            "--format={field} cannot be used with --python, --shell, --tcl"
                        ))
                        .into());
                    }
                    Token::Field(atom)
                }
            };
            // Git checks the atoms even for an empty selection, but runs the
            // supporting atom handlers only when formatting a selected row.
            if nesting_error.is_none() {
                nesting_error = token.nest(&mut nesting).err();
            }
            tokens.push(token);
        }
        if !nesting.is_empty() {
            nesting_error.get_or_insert("format: %(end) atom missing");
        }
        if !text.is_empty() {
            tokens.push(Token::Text(text));
        }
        if reset {
            tokens.push(Token::Colour(b"\x1b[m".to_vec()));
        }
        Ok(Self { tokens, stack: Vec::new(), nesting_error, quote })
    }

    fn check_nesting(&self) -> Result<()> {
        match self.nesting_error {
            Some(message) => Err(Error::invalid(message)),
            None => Ok(()),
        }
    }

    pub(super) fn render(
        &mut self,
        out: &mut Vec<u8>,
        mut field: impl FnMut(Atom<'a>, &mut Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let invalid = || Error::invalid("invalid conditional format");
        self.check_nesting()?;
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
                        value.iter().any(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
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
