use crate::mail;
use fori_core::{Error, Result};

pub(super) struct Letter {
    pub raw: Vec<u8>,
    pub info: mail::Mail,
    pub message: Vec<u8>,
    pub author: Vec<u8>,
    pub script: Vec<u8>,
}
fn quote(script: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    script.extend_from_slice(name);
    script.extend_from_slice(b"='");
    for &byte in value {
        if byte == b'\'' {
            script.extend_from_slice(b"'\\''");
        } else {
            script.push(byte);
        }
    }
    script.extend_from_slice(b"'\n");
}
impl Letter {
    pub(super) fn parse(raw: Vec<u8>) -> Result<Self> {
        let info = mail::Mail::for_am(&raw)?;
        let field = |prefix: &[u8]| {
            info.metadata
                .split(|&b| b == b'\n')
                .find_map(|line| line.strip_prefix(prefix))
                .ok_or_else(|| Error::unsupported("missing mail header"))
        };
        let name = field(b"Author: ")?;
        let email = field(b"Email: ")?;
        let date = field(b"Date: ")?;
        let title = field(b"Subject: ")?;
        if name.is_empty()
            || email.is_empty()
            || name.iter().chain(email).any(|c| matches!(c, b'<' | b'>' | b'\0' | b'\n'))
        {
            return Err(Error::invalid("invalid mail author"));
        }
        let mut script = Vec::new();
        quote(&mut script, b"GIT_AUTHOR_NAME", name);
        quote(&mut script, b"GIT_AUTHOR_EMAIL", email);
        quote(&mut script, b"GIT_AUTHOR_DATE", date);
        let date = fori_repo::parse_date(std::str::from_utf8(date).map_err(|_| Error::invalid("invalid mail date"))?)?;
        let author = [name, b" <", email, b"> ", date.as_bytes()].concat();
        let mut message = title.to_vec();
        message.push(b'\n');
        let mut blank = true;
        for line in info.message.split(|&b| b == b'\n') {
            let text = line.trim_ascii_end();
            if text.is_empty() {
                blank = true;
                continue;
            }
            if blank {
                message.push(b'\n');
                blank = false;
            }
            message.extend_from_slice(text);
            message.push(b'\n');
        }
        Ok(Self { raw, info, message, author, script })
    }
    pub(super) fn subject(&self) -> &[u8] {
        self.message.split(|&b| b == b'\n').next().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovers_mail_author_and_body() -> Result<()> {
        let mail=b"From abc Mon Sep 17 00:00:00 2001\nFrom: O'Neil <o@host>\nDate: Fri, 13 Feb 2009 23:31:30 +0000\nSubject: [PATCH 01/20] title\n\nbody\n\n---\n+one\n";
        let letter = Letter::parse(mail.to_vec())?;
        assert_eq!(letter.author, b"O'Neil <o@host> 1234567890 +0000");
        assert_eq!(letter.message, b"title\n\nbody\n");
        assert!(letter.script.starts_with(b"GIT_AUTHOR_NAME='O'\\''Neil'\n"));
        let mut seed = 4317u32;
        for i in 0..4096 {
            let mut data = mail.to_vec();
            for _ in 0..=i % 5 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                if let Some(b) = data.get_mut(seed as usize % mail.len()) {
                    *b = (seed >> 24) as u8;
                }
            }
            for m in mail::messages(&data) {
                let _ = Letter::parse(m);
            }
        }
        Ok(())
    }
}
