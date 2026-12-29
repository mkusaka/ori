use crate::mail;
use fori_core::{Error, Result};

pub(super) struct Letter {
    pub info: mail::Mail,
    pub message: Vec<u8>,
    pub author: Vec<u8>,
    pub script: Vec<u8>,
    pub committer_date: bool,
}
fn quote(script: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    script.extend_from_slice(name);
    script.push(b'=');
    super::state::quote(script, value);
    script.push(b'\n');
}
pub(super) fn convert(data: &[u8], format: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut lines = data.split_inclusive(|&b| b == b'\n');
    let first = lines.next().unwrap_or_default().trim_ascii();
    let hg = first == b"# HG changeset patch";
    if format == b"hg" || format.is_empty() && hg {
        if !hg {
            return Err(Error::invalid("invalid changeset patch"));
        }
        let mut out = Vec::new();
        let mut lines = lines.peekable();
        while let Some(line) = lines.next_if(|line| line.starts_with(b"#")) {
            if let Some(user) = line.strip_prefix(b"# User ") {
                out.extend_from_slice(b"From: ");
                out.extend_from_slice(user);
            } else if let Some(date) = line.strip_prefix(b"# Date ") {
                let invalid = || Error::invalid("invalid changeset date");
                let (stamp, zone) = std::str::from_utf8(date.trim_ascii())
                    .map_err(|_| invalid())?
                    .split_once(' ')
                    .ok_or_else(invalid)?;
                let stamp = stamp.parse::<u64>().map_err(|_| invalid())?;
                let zone = zone.parse::<i32>().map_err(|_| invalid())?;
                let minutes = zone.unsigned_abs() / 60;
                if minutes >= 1440 {
                    return Err(invalid());
                }
                let sign = if zone > 0 { '-' } else { '+' };
                out.extend_from_slice(
                    format!("Date: @{stamp} {sign}{:02}{:02}\n", minutes / 60, minutes % 60).as_bytes(),
                );
            }
        }
        out.extend_from_slice(b"Subject: ");
        out.extend(lines.flatten());
        return Ok(Some(out));
    }
    if format == b"stgit"
        || format.is_empty()
            && !first.contains(&b':')
            && !first.starts_with(b"From ")
            && lines.clone().next().is_some_and(|line| line.trim_ascii().is_empty())
            && lines.clone().nth(1).is_some_and(|line| line.starts_with(b"From: ") || line.starts_with(b"Author: "))
    {
        let mut out = [b"Subject: ".as_slice(), first, b"\n"].concat();
        for line in lines.skip_while(|s| s.trim_ascii().is_empty()) {
            if let Some(author) = line.strip_prefix(b"Author: ") {
                out.extend_from_slice(b"From: ");
                out.extend_from_slice(author);
            } else {
                out.extend_from_slice(line);
            }
        }
        return Ok(Some(out));
    }
    Ok(None)
}
impl Letter {
    pub(super) fn parse(raw: &[u8], opts: &super::Options<'_>, config: &fori_repo::Config) -> Result<Self> {
        let info = mail::Mail::parse(raw, &opts.mail)?;
        if info.message.contains(&0) {
            return Err(Error::invalid("a NUL byte in commit log message not allowed"));
        }
        if info.flowed {
            eprintln!("warning: Patch sent with format=flowed");
        }
        let field = |prefix: &[u8]| {
            info.metadata
                .split(|&b| b == b'\n')
                .find_map(|line| line.strip_prefix(prefix))
                .ok_or_else(|| Error::unsupported("missing mail header"))
        };
        let name = field(b"Author: ")?;
        let email = field(b"Email: ")?;
        let date = field(b"Date: ")?;
        let title = info
            .metadata
            .split(|&b| b == b'\n')
            .filter_map(|s| s.strip_prefix(b"Subject: "))
            .collect::<Vec<_>>()
            .join(&b'\n');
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
        let date = if opts.ignore_date {
            ""
        } else {
            std::str::from_utf8(date).map_err(|_| Error::invalid("invalid mail date"))?
        };
        let date = fori_repo::parse_date(date)?;
        let author = [name, b" <", email, b"> ", date.as_bytes()].concat();
        let mut message = title;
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
        let mut letter = Self { info, message, author, script, committer_date: opts.committer_date };
        if opts.signoff {
            letter.signoff(config)?;
        }
        Ok(letter)
    }
    pub(super) fn signoff(&mut self, config: &fori_repo::Config) -> Result<()> {
        let identity = config.committer()?;
        let who = crate::pretty::Person::parse(&identity, b"");
        let line = [b"Signed-off-by: ".as_slice(), who.name, b" <", who.email, b">\n"].concat();
        crate::commit::trailer(&mut self.message, &line, config);
        Ok(())
    }
    pub(super) fn subject(&self) -> &[u8] {
        self.message.split(|&b| b == b'\n').next().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(raw: Vec<u8>) -> Result<Letter> {
        Letter::parse(&raw, &super::super::Options::default(), &fori_repo::Config::default())
    }
    #[test]
    fn alternate_envelopes_preserve_author_and_subject() -> Result<()> {
        for data in [
            b"topic\n\nAuthor: A <a@example.com>\nDate: @1234567890 -0700\n\nbody\n".as_slice(),
            b"# HG changeset patch\n# User A <a@example.com>\n# Date 1234567890 25200\ntopic\n\nbody\n",
        ] {
            let letter = parse(convert(data, b"")?.ok_or_else(|| Error::invalid("expected alternate format"))?)?;
            assert_eq!(letter.author, b"A <a@example.com> 1234567890 -0700");
            assert_eq!(letter.message, b"topic\n\nbody\n");
        }
        Ok(())
    }
    #[test]
    fn rejects_decoded_nul_before_staging() {
        for body in [b"abc=00def".as_slice(), b"abc\0def"] {
            let raw = [
                b"From: A <a@example.com>\nSubject: patch\nContent-Transfer-Encoding: quoted-printable\n\n".as_slice(),
                body,
                b"\n---\n",
            ]
            .concat();
            assert!(parse(raw).is_err_and(|e| e.to_string().contains("NUL byte in commit log")));
        }
    }
    #[test]
    fn recovers_mail_author_and_body() -> Result<()> {
        let mail=b"From abc Mon Sep 17 00:00:00 2001\nFrom: O'Neil <o@host>\nDate: Fri, 13 Feb 2009 23:31:30 +0000\nSubject: [PATCH 01/20] title\n\nbody\n\n---\n+one\n";
        let letter = parse(mail.to_vec())?;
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
            for m in mail::messages(&data, false, false, false) {
                let _ = parse(m);
            }
        }
        Ok(())
    }
}
