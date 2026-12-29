//! Configuration and command-line recipients are accumulated in order.
//! Keep groups separate until resets such as --no-to have been applied.
use fori_core::{Error, Result};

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
