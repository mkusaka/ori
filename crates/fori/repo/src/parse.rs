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

struct Input<'a>(&'a [u8], usize);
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
        if c == b'\n' {
            self.1 += 1;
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
    fn section(&mut self, key: &mut Vec<u8>, line: &mut usize) -> Result<()> {
        self.pop();
        key.clear();
        // One reusable buffer for the section and its variable names.
        key.reserve(32);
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
            // After a closed subsection Git counts the newline consumed in place of ']'.
            if self.0.is_empty() || self.0.starts_with(b"\n") || self.0.starts_with(b"\r\n") {
                *line += 1;
            }
        }
        if key.is_empty() || self.pop() != Some(b']') {
            return Err(syntax());
        }
        key.push(b'.');
        Ok(())
    }
    // Most values can be handed straight to the callback. Only quoted or
    // escaped input needs to pass through the decoding buffer.
    fn value<'a>(&'a mut self, out: &'a mut Vec<u8>) -> Result<&'a [u8]> {
        self.spaces();
        let stop = memchr::memchr3(b'\n', b'"', b'\\', self.0).unwrap_or(self.0.len());
        let (line, rest) = self.0.split_at(stop);
        if rest.is_empty() || rest.starts_with(b"\n") {
            if !rest.is_empty() {
                self.1 += 1;
            }
            self.0 = rest.strip_prefix(b"\n").unwrap_or(rest);
            let value = line.split_at(memchr::memchr2(b'#', b';', line).unwrap_or(line.len())).0;
            let end = value.iter().rposition(|b| !space(*b)).map_or(0, |i| i + 1);
            return Ok(value.split_at(end).0);
        }
        self.decoded(out)?;
        Ok(out)
    }
    fn decoded(&mut self, out: &mut Vec<u8>) -> Result<()> {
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

fn visible(bytes: &[u8]) -> &[u8] {
    bytes.split_at(memchr::memchr(0, bytes).unwrap_or(bytes.len())).0
}

/// Plain values borrow the input. Reusable buffers hold keys and decoded values.
pub fn parse(bytes: &[u8], mut entry: impl FnMut(&[u8], Option<&[u8]>) -> Result<()>) -> Result<()> {
    located(bytes, |_, key, value| entry(key, value))
}

pub(crate) fn located(bytes: &[u8], mut entry: impl FnMut(usize, &[u8], Option<&[u8]>) -> Result<()>) -> Result<()> {
    let mut input = Input(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes), 1);
    let mut key = Vec::new();
    let mut section = 0;
    let mut value = Vec::new();
    loop {
        input.spaces();
        let line = input.1;
        let bad = || Error::invalid(format!("bad config line {line}"));
        match input.peek() {
            None => return Ok(()),
            Some(b'#' | b';' | b'\n' | b'\r') => input.comment(),
            Some(b'[') => {
                let mut at = line;
                input.section(&mut key, &mut at).map_err(|_| Error::invalid(format!("bad config line {at}")))?;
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
                    None | Some(b'\n') => entry(line, visible(&key), None)?,
                    Some(b'=') => {
                        entry(line, visible(&key), Some(visible(input.value(&mut value).map_err(|_| bad())?)))?
                    }
                    _ => return Err(bad()),
                }
            }
            _ => return Err(bad()),
        }
    }
}
