use crate::mail;
use fori_core::{Error, Result};

pub(super) struct Letter {
    pub info: mail::Mail,
    pub empty_input: bool,
    pub message: Vec<u8>,
    pub author: Option<Vec<u8>>,
    pub script: Vec<u8>,
    pub committer_date: bool,
}
fn quote(script: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    script.extend_from_slice(name);
    script.push(b'=');
    super::state::quote(script, value);
    script.push(b'\n');
}
pub(super) fn detect(data: &[u8]) -> Option<&'static [u8]> {
    let lines = data.split(|&b| b == b'\n').map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    let mut probe = lines.clone();
    let first = probe.find(|line| !line.is_empty())?;
    if first.starts_with(b"From ") || first.starts_with(b"From: ") {
        return Some(b"mbox");
    }
    if first.starts_with(b"# This series applies on GIT commit") {
        return Some(b"stgit-series");
    }
    if first == b"# HG changeset patch" {
        return Some(b"hg");
    }
    if probe.next() == Some(b"")
        && probe.next().is_some_and(|line| {
            line.starts_with(b"From:") || line.starts_with(b"Author:") || line.starts_with(b"Date:")
        })
    {
        return Some(b"stgit");
    }
    // The mail fallback checks the original header block, including folded lines.
    for line in lines.take_while(|line| !line.is_empty()) {
        if matches!(line.first(), Some(b' ' | b'\t')) {
            continue;
        }
        mail::header_field(line)?;
    }
    Some(b"mbox")
}

fn hg_date(date: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let invalid = || Error::invalid("invalid Date line");
    let date = std::str::from_utf8(date.trim_ascii_start()).map_err(|_| invalid())?;
    let date = date.strip_prefix('+').unwrap_or(date);
    let end = date.bytes().take_while(u8::is_ascii_digit).count();
    let (stamp, zone) = date.split_at(end);
    // With no digits glibc leaves errno clear, so Git diagnoses the unconsumed line.
    if cfg!(all(target_os = "linux", target_env = "gnu")) && stamp.is_empty() {
        return Err(invalid());
    }
    let stamp = stamp.parse::<u64>().map_err(|_| Error::invalid("invalid timestamp"))?;
    let zone = zone.strip_prefix(' ').ok_or_else(invalid)?;
    let zone = zone.trim_ascii_start();
    let digits = zone.strip_prefix(['+', '-']).unwrap_or(zone);
    if cfg!(all(target_os = "linux", target_env = "gnu")) && !digits.as_bytes().first().is_some_and(u8::is_ascii_digit)
    {
        return Err(invalid());
    }
    if digits.bytes().next().is_some_and(|b| b.is_ascii_digit()) && !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let zone = zone.parse::<i32>().map_err(|_| Error::invalid("invalid timezone offset"))?;
    let minutes = zone.unsigned_abs() / 60;
    if minutes >= 1440 {
        return Err(invalid());
    }
    let sign = if zone >= 60 { '-' } else { '+' };
    let raw = format!("{stamp} {sign}{:02}{:02}", minutes / 60, minutes % 60);
    out.extend_from_slice(b"Date: ");
    crate::for_each_ref::object::date_value(raw.as_bytes(), b"rfc", out)
}

pub(super) fn convert(data: &[u8], format: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let stgit = format == b"stgit";
    let mut subject = false;
    let mut rest = data;
    for raw in data.split_inclusive(|&b| b == b'\n') {
        rest = &rest[raw.len()..];
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
        if !stgit && line.starts_with(b"# ") {
            if let Some(user) = line.strip_prefix(b"# User ") {
                out.extend_from_slice(b"From: ");
                out.extend_from_slice(user);
            } else if let Some(date) = line.strip_prefix(b"# Date ") {
                hg_date(date, &mut out)?;
            } else {
                continue;
            }
        } else if stgit && line.trim_ascii().is_empty() {
            continue;
        } else if stgit && let Some(author) = line.strip_prefix(b"Author:") {
            out.extend_from_slice(b"From:");
            out.extend_from_slice(author);
        } else if stgit && (line.starts_with(b"From") || line.starts_with(b"Date")) {
            out.extend_from_slice(line);
        } else if stgit && !subject {
            out.extend_from_slice(b"Subject: ");
            out.extend_from_slice(line);
            subject = true;
        } else {
            out.push(b'\n');
            out.extend_from_slice(line);
            out.push(b'\n');
            out.extend_from_slice(rest);
            break;
        }
        out.push(b'\n');
        if out.len() > super::MAIL_BYTES {
            return Err(Error::invalid("converted mail too large"));
        }
    }
    Ok(out)
}
impl Letter {
    pub(super) fn parse(raw: &[u8], opts: &super::Options<'_>, config: &fori_repo::Config) -> Result<Self> {
        let info = mail::Mail::parse(raw, &opts.mail)?;
        if info.flowed {
            eprintln!("warning: Patch sent with format=flowed; space at the end of lines might be lost.");
        }
        let field = |prefix: &[u8]| info.metadata.split(|&b| b == b'\n').find_map(|line| line.strip_prefix(prefix));
        let name = field(b"Author: ").unwrap_or_default();
        let email = field(b"Email: ").unwrap_or_default();
        // Preserve the empty script for recovery, but never synthesize a committable author.
        let missing = name.is_empty() && email.is_empty();
        // A missing Date is passed to the identity parser as an empty date.
        let date = field(b"Date: ").unwrap_or_default();
        let title = info
            .metadata
            .split(|&b| b == b'\n')
            .filter_map(|s| s.strip_prefix(b"Subject: "))
            .collect::<Vec<_>>()
            .join(&b'\n');
        if name.is_empty() != email.is_empty()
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
        let author = (!missing).then(|| [name, b" <", email, b"> ", date.as_bytes()].concat());
        let mut message = title;
        if !message.is_empty() {
            message.push(b'\n');
        }
        let mut blank = true;
        for line in info.message.split(|&b| b == b'\n') {
            let text = line.trim_ascii_end();
            if text.is_empty() {
                blank = true;
                continue;
            }
            if blank && !message.is_empty() {
                message.push(b'\n');
            }
            blank = false;
            message.extend_from_slice(text);
            message.push(b'\n');
        }
        let mut letter =
            Self { info, empty_input: raw.is_empty(), message, author, script, committer_date: opts.committer_date };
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
    fn hg_date_distinguishes_no_digits_from_overflow() {
        let gnu = cfg!(all(target_os = "linux", target_env = "gnu"));
        for (date, message) in [
            ("bad", if gnu { "invalid Date line" } else { "invalid timestamp" }),
            ("123 bad", if gnu { "invalid Date line" } else { "invalid timezone offset" }),
            ("123 60s", "invalid Date line"),
            ("18446744073709551616 0", "invalid timestamp"),
            ("123 9223372036854775808", "invalid timezone offset"),
        ] {
            let mut out = Vec::new();
            let result = hg_date(date.as_bytes(), &mut out);
            assert!(
                matches!(result.as_ref().map_err(Error::reason), Err(fori_core::Reason::Invalid(s)) if s == message)
            );
            assert!(out.is_empty());
        }
    }
    #[test]
    fn alternate_envelopes_preserve_author_and_subject() -> Result<()> {
        for data in [
            b"topic\n\nAuthor: A <a@example.com>\nDate: @1234567890 -0700\n\nbody\n".as_slice(),
            b"# HG changeset patch\n# User A <a@example.com>\n# Date 1234567890 25200\ntopic\n\nbody\n",
        ] {
            let format = detect(data).ok_or_else(|| Error::invalid("expected alternate format"))?;
            let letter = parse(convert(data, format)?)?;
            assert_eq!(letter.author.as_deref(), Some(b"A <a@example.com> 1234567890 -0700".as_slice()));
            assert_eq!(letter.message, b"topic\n\nbody\n");
        }
        Ok(())
    }
    #[test]
    fn recovers_mail_author_and_body() -> Result<()> {
        let mail=b"From abc Mon Sep 17 00:00:00 2001\nFrom: O'Neil <o@host>\nDate: Fri, 13 Feb 2009 23:31:30 +0000\nSubject: [PATCH 01/20] title\n\nbody\n\n---\n+one\n";
        let letter = parse(mail.to_vec())?;
        assert_eq!(letter.author.as_deref(), Some(b"O'Neil <o@host> 1234567890 +0000".as_slice()));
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
