use fori_core::{Error, Result};

fn syntax() -> Error {
    Error::invalid("bad config line")
}
fn space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r')
}
fn name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-'
}

struct Input<'a>(&'a [u8]);
impl Input<'_> {
    fn peek(&self) -> Option<u8> {
        self.0.first().copied()
    }
    fn pop(&mut self) -> Option<u8> {
        let (&c, rest) = self.0.split_first()?;
        self.0 = rest;
        if c == b'\r' && self.peek() == Some(b'\n') {
            return self.pop();
        }
        Some(c)
    }
    fn spaces(&mut self) {
        while self.peek().is_some_and(space) && !self.0.starts_with(b"\r\n") {
            self.pop();
        }
    }
    fn comment(&mut self) {
        while let Some(c) = self.pop() {
            if c == b'\n' {
                break;
            }
        }
    }
    fn section(&mut self, key: &mut Vec<u8>) -> Result<()> {
        self.pop();
        key.clear();
        while self.peek().is_some_and(|c| name(c) || c == b'.') {
            key.push(self.pop().ok_or_else(syntax)?.to_ascii_lowercase())
        }
        if self.peek().is_some_and(space) {
            self.spaces();
            if self.pop() != Some(b'"') {
                return Err(syntax());
            }
            key.push(b'.');
            loop {
                match self.pop().ok_or_else(syntax)? {
                    b'"' => break,
                    b'\n' => return Err(syntax()),
                    b'\\' => key.push(self.pop().filter(|c| *c != b'\n').ok_or_else(syntax)?),
                    c => key.push(c),
                }
            }
        }
        if self.pop() != Some(b']') {
            return Err(syntax());
        }
        key.push(b'.');
        Ok(())
    }
    fn value(&mut self, out: &mut Vec<u8>) -> Result<()> {
        out.clear();
        let mut end = 0;
        let mut quoted = false;
        while let Some(c) = self.pop() {
            match c {
                b'\n' => break,
                b'#' | b';' if !quoted => {
                    self.comment();
                    break;
                }
                b'"' => {
                    quoted = !quoted;
                    end = out.len()
                }
                b'\\' => {
                    let escaped = match self.pop() {
                        Some(b'\n') | None => {
                            end = out.len();
                            continue;
                        }
                        Some(b'n') => b'\n',
                        Some(b't') => b'\t',
                        Some(b'b') => 8,
                        Some(c @ (b'\\' | b'"')) => c,
                        _ => return Err(syntax()),
                    };
                    out.push(escaped);
                    end = out.len()
                }
                c if !quoted && space(c) => {
                    if !out.is_empty() {
                        out.push(c)
                    }
                }
                c => {
                    out.push(c);
                    end = out.len()
                }
            }
        }
        if quoted {
            return Err(syntax());
        }
        out.truncate(end);
        Ok(())
    }
}

/// The callback borrows two reusable buffers, even when escapes require decoding.
pub fn parse(bytes: &[u8], mut entry: impl FnMut(&[u8], Option<&[u8]>) -> Result<()>) -> Result<()> {
    let mut input = Input(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes));
    let mut key = Vec::new();
    let mut section = 0;
    let mut value = Vec::new();
    loop {
        input.spaces();
        match input.peek() {
            None => return Ok(()),
            Some(b'#' | b';' | b'\n' | b'\r') => input.comment(),
            Some(b'[') => {
                input.section(&mut key)?;
                section = key.len()
            }
            Some(c) if c.is_ascii_alphabetic() => {
                key.truncate(section);
                while input.peek().is_some_and(name) {
                    key.push(input.pop().ok_or_else(syntax)?.to_ascii_lowercase())
                }
                while matches!(input.peek(), Some(b' ' | b'\t')) {
                    input.pop();
                }
                match input.pop() {
                    None | Some(b'\n') => entry(&key, None)?,
                    Some(b'=') => {
                        input.value(&mut value)?;
                        entry(&key, Some(&value))?
                    }
                    _ => return Err(syntax()),
                }
            }
            _ => return Err(syntax()),
        }
    }
}
