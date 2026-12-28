#[derive(Debug)]
enum Token {
    Byte(u8),
    Any,
    Class(Box<[u64; 4]>),
    Star,
    Directories { required: bool },
    Rest,
    Never,
}
#[derive(Debug)]
pub struct Pattern {
    tokens: Vec<Token>,
    fold: bool,
    pathname: bool,
}
fn class(name: &[u8], c: u8, fold: bool) -> Option<bool> {
    Some(match name {
        b"alnum" => c.is_ascii_alphanumeric(),
        b"alpha" => c.is_ascii_alphabetic(),
        b"blank" => matches!(c, b' ' | b'\t'),
        b"cntrl" => c.is_ascii_control(),
        b"digit" => c.is_ascii_digit(),
        b"graph" => c.is_ascii_graphic(),
        b"lower" => c.is_ascii_lowercase(),
        b"print" => c == b' ' || c.is_ascii_graphic(),
        b"punct" => c.is_ascii_punctuation(),
        b"space" => c.is_ascii_whitespace(),
        b"upper" => c.is_ascii_uppercase() || fold && c.is_ascii_lowercase(),
        b"xdigit" => c.is_ascii_hexdigit(),
        _ => return None,
    })
}
fn byte(input: &mut &[u8]) -> Option<u8> {
    let (&b, r) = input.split_first()?;
    *input = r;
    Some(b)
}
fn literal(input: &mut &[u8]) -> Option<u8> {
    match byte(input)? {
        b'\\' => byte(input),
        c => Some(c),
    }
}
fn bracket(input: &mut &[u8], fold: bool) -> Option<Token> {
    let neg = matches!(input.first(), Some(b'!' | b'^'));
    if neg {
        byte(input)?;
    }
    let mut bits = Box::new([0u64; 4]);
    let mut first = true;
    while first || input.first() != Some(&b']') {
        first = false;
        let named = input
            .strip_prefix(b"[:")
            .and_then(|r| memchr::memmem::find(r, b":]").and_then(|i| Some((r.get(..i)?, r.get(i + 2..)?))));
        let range = if let Some((_, r)) = named {
            *input = r;
            None
        } else {
            let a = literal(input)?;
            let end = if matches!(input,[b'-',c,..] if *c!=b']') {
                byte(input)?;
                Some(literal(input)?)
            } else {
                None
            };
            Some((a, end))
        };
        for c in 0..=255u8 {
            let t = if fold { c.to_ascii_lowercase() } else { c };
            let yes = if let Some((name, _)) = named {
                class(name, t, fold)?
            } else {
                // A literal in a set compares against folded text directly.
                // Only a range also tests the upper-case candidate.
                let (a, end) = range?;
                a == t
                    || end.is_some_and(|b| {
                        let r = a..=b;
                        r.contains(&t) || fold && r.contains(&t.to_ascii_uppercase())
                    })
            };
            if yes {
                bits[usize::from(c / 64)] |= 1u64 << (c % 64)
            }
        }
    }
    byte(input)?;
    if neg {
        for word in bits.iter_mut() {
            *word = !*word
        }
    }
    Some(Token::Class(bits))
}
impl Pattern {
    pub fn new(pattern: &[u8], pathname: bool, fold: bool) -> Self {
        let mut tokens = Vec::new();
        let mut p = pattern;
        while let Some(c) = byte(&mut p) {
            let token = match c {
                b'\\' => match byte(&mut p) {
                    Some(b) if !fold || !b.is_ascii_uppercase() => Token::Byte(b),
                    _ => Token::Never,
                },
                b'?' => Token::Any,
                b'[' => bracket(&mut p, fold).unwrap_or(Token::Never),
                b'*' => {
                    let double = p.starts_with(b"*");
                    while let Some(r) = p.strip_prefix(b"*") {
                        p = r
                    }
                    if pathname
                        && double
                        && matches!(tokens.last(), None | Some(Token::Byte(b'/') | Token::Directories { .. }))
                    {
                        if let Some(rest) = p.strip_prefix(b"/") {
                            p = rest;
                            Token::Directories { required: false }
                        } else if let Some(rest) = p.strip_prefix(b"\\/") {
                            p = rest;
                            Token::Directories { required: true }
                        } else if p.is_empty() {
                            Token::Rest
                        } else {
                            Token::Star
                        }
                    } else {
                        Token::Star
                    }
                }
                b => Token::Byte(b),
            };
            tokens.push(token)
        }
        Self { tokens, fold, pathname }
    }
    /// A component wildcard cannot consume a separator. Keep the last recursive
    /// wildcard independently so a failed component can restart at the next one.
    pub fn matches(&self, text: &[u8]) -> bool {
        let mut tokens = self.tokens.as_slice();
        let mut input = text;
        let mut star = None;
        let mut dirs = None;
        loop {
            match tokens.split_first() {
                None if input.is_empty() => return true,
                Some((Token::Rest, _)) => return true,
                Some((Token::Directories { required }, r)) => {
                    if *required {
                        let Some(i) = memchr::memchr(b'/', input) else { return false };
                        input = input.split_at(i + 1).1;
                    }
                    dirs = Some((r, input));
                    star = None;
                    tokens = r;
                    continue;
                }
                Some((Token::Star, r)) => {
                    star = Some((r, input));
                    tokens = r;
                    continue;
                }
                Some((token, r)) => {
                    if let Some((&c, next)) = input.split_first() {
                        let ok = match token {
                            Token::Byte(b) => *b == c || self.fold && b.eq_ignore_ascii_case(&c),
                            _ if self.pathname && c == b'/' => false,
                            Token::Any => true,
                            Token::Class(bits) => bits[usize::from(c / 64)] & (1u64 << (c % 64)) != 0,
                            _ => false,
                        };
                        if ok {
                            tokens = r;
                            input = next;
                            continue;
                        }
                    }
                }
                None => (),
            }
            if let Some((r, t)) = star.take()
                && let Some((&c, next)) = t.split_first()
                && (!self.pathname || c != b'/')
            {
                star = Some((r, next));
                tokens = r;
                input = next;
                continue;
            }
            if let Some((r, t)) = dirs
                && let Some(i) = memchr::memchr(b'/', t)
            {
                let (_, next) = t.split_at(i + 1);
                dirs = Some((r, next));
                tokens = r;
                input = next;
                continue;
            }
            return false;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn components() {
        let p = Pattern::new(b"**/a*/**/[!0-4][[:digit:]]", true, true);
        for t in ["a/z5", "q/aB/q/w/55", "a/a/x9"] {
            assert!(p.matches(t.as_bytes()))
        }
        for t in ["b/z5", "a/00", "a/5/"] {
            assert!(!p.matches(t.as_bytes()))
        }
    }
}
