use super::mime;
use crate::{ExitStatus, diff_tree::Destination, output_error};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[derive(Clone, Default)]
pub(crate) struct Options {
    pub keep: bool,
    pub brackets: bool,
    pub message_id: bool,
    pub scissors: bool,
    pub no_inbody: bool,
    pub no_convert: bool,
    pub(super) latin1: bool,
    pub quoted_cr: QuotedCr,
}
#[derive(Clone, Default)]
pub(crate) enum QuotedCr {
    #[default]
    Warn,
    Keep,
    Strip,
}
impl QuotedCr {
    pub(crate) fn parse(value: &[u8]) -> Result<Self> {
        match value {
            b"warn" => Ok(Self::Warn),
            b"nowarn" => Ok(Self::Keep),
            b"strip" => Ok(Self::Strip),
            _ => Err(Error::invalid("invalid quoted-cr action")),
        }
    }
}
impl Options {
    pub(crate) fn configured(config: &Config) -> Result<Self> {
        Ok(Self {
            latin1: config.get("i18n.commitencoding").is_some_and(mime::latin1),
            scissors: config.boolean("mailinfo.scissors", false)?,
            quoted_cr: QuotedCr::parse(config.get("mailinfo.quotedcr").unwrap_or(b"warn"))?,
            ..Self::default()
        })
    }
}
#[derive(Default)]
struct Headers {
    from: Option<Vec<u8>>,
    subject: Option<Vec<u8>>,
    date: Option<Vec<u8>>,
    id: Option<Vec<u8>>,
    transfer: Vec<u8>,
    flowed: bool,
    delsp: bool,
    charset: Vec<u8>,
    boundary: Option<Vec<u8>>,
    patch_part: bool,
}
fn line(input: &[u8]) -> (&[u8], &[u8]) {
    let n = input.iter().position(|&b| b == b'\n').map_or(input.len(), |i| i + 1);
    input.split_at(n)
}
pub(crate) fn field(value: &[u8]) -> Option<(&[u8], &[u8])> {
    let n = value.iter().position(|&c| c == b':')?;
    let (key, tail) = value.split_at(n);
    if key.is_empty() || !key.iter().all(u8::is_ascii_graphic) {
        return None;
    }
    Some((key, tail.strip_prefix(b":")?.trim_ascii()))
}
impl Headers {
    fn read<'a>(&mut self, mut rest: &'a [u8], opts: &Options, inbody: bool) -> Result<&'a [u8]> {
        while !rest.is_empty() {
            let (first, mut tail) = line(rest);
            if first.trim_ascii().is_empty() {
                // Only a bare LF separates in-body headers from the message.
                return Ok(if inbody && first != b"\n" { rest } else { tail });
            }
            if !inbody && (first.starts_with(b"From ") || first.starts_with(b">From ")) {
                rest = tail;
                continue;
            }
            if inbody {
                if let Some(hash) =
                    first.strip_prefix(b">From ").and_then(|v| v.strip_suffix(b" Mon Sep 17 00:00:00 2001\n"))
                    && hash.len() == 40
                    && hash.iter().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                {
                    rest = tail;
                    continue;
                }
                if first.strip_prefix(b"[PATCH]").and_then(|v| v.first()).is_some_and(u8::is_ascii_whitespace) {
                    self.subject = Some(first.trim_ascii_end().to_vec());
                    rest = tail;
                    continue;
                }
            }
            let Some((key, value)) = field(first) else {
                break;
            };
            let mut raw = value.to_vec();
            while matches!(tail.first(), Some(b' ' | b'\t')) {
                let (more, next) = line(tail);
                if inbody && opts.scissors && cut(more) {
                    break;
                }
                let folded = more.trim_ascii();
                if inbody || !folded.is_empty() {
                    raw.push(b' ');
                    raw.extend_from_slice(folded);
                }
                tail = next;
            }
            let key = key.to_ascii_lowercase();
            if inbody && !matches!(key.as_slice(), b"from" | b"date" | b"subject") {
                break;
            }
            match key.as_slice() {
                b"from" => self.from = Some(mime::header(&raw, opts, "From")?),
                b"subject" => self.subject = Some(mime::header(&raw, opts, "Subject")?),
                b"date" => {
                    let mut date = mime::header(&raw, opts, "Date")?;
                    if inbody && first.ends_with(b"\n") {
                        date.push(b' ');
                    }
                    self.date = Some(date);
                }
                b"message-id" => self.id = Some(mime::header(&raw, opts, "Message-ID")?),
                b"content-transfer-encoding" => self.transfer = raw,
                b"content-type" => {
                    let lower = raw.to_ascii_lowercase();
                    self.patch_part =
                        matches!(lower.split(|&b| b == b';').next(), Some(b"text/x-patch" | b"text/x-diff"));
                    if lower.starts_with(b"multipart/") {
                        let boundary = raw
                            .split(|&b| b == b';')
                            .skip(1)
                            .find_map(|p| {
                                let (key, value) = p.trim_ascii().split_at_checked(9)?;
                                key.eq_ignore_ascii_case(b"boundary=").then_some(value)
                            })
                            .ok_or_else(|| Error::unsupported("missing mail boundary"))?;
                        let boundary =
                            boundary.strip_prefix(b"\"").and_then(|s| s.strip_suffix(b"\"")).unwrap_or(boundary);
                        if boundary.is_empty() || boundary.len() > 70 {
                            return Err(Error::unsupported("invalid mail boundary"));
                        }
                        self.boundary = Some([b"--".as_slice(), boundary].concat());
                    }
                    for part in lower.split(|&b| b == b';').skip(1) {
                        let part = part.trim_ascii();
                        if let Some(cs) = part.strip_prefix(b"charset=") {
                            self.charset =
                                cs.strip_prefix(b"\"").and_then(|v| v.strip_suffix(b"\"")).unwrap_or(cs).to_vec();
                        }
                        self.flowed |= part == b"format=flowed";
                        self.delsp |= part == b"delsp=yes";
                    }
                }
                _ => (),
            }
            rest = tail;
        }
        Ok(rest)
    }
}
fn space(input: &[u8]) -> Vec<u8> {
    let mut result = Vec::new();
    for word in input.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty()) {
        if !result.is_empty() {
            result.push(b' ');
        }
        result.extend_from_slice(word);
    }
    result
}
fn subject(mut value: &[u8], opts: &Options) -> Vec<u8> {
    if opts.keep {
        return value.to_vec();
    }
    let mut prefix = Vec::new();
    loop {
        value = value.trim_ascii_start();
        if let Some(rest) = value.strip_prefix(b":") {
            value = rest;
            continue;
        }
        if let Some((s, rest)) = value.split_at_checked(3)
            && s.eq_ignore_ascii_case(b"re:")
            && !rest.is_empty()
        {
            value = rest;
            continue;
        }
        if !value.starts_with(b"[") {
            break;
        }
        let Some(end) = value.iter().position(|&c| c == b']') else {
            break;
        };
        let (part, rest) = value.split_at(end + 1);
        if opts.brackets && !part.windows(5).any(|s| s == b"PATCH") {
            prefix.extend_from_slice(part);
            if rest.first().is_some_and(u8::is_ascii_whitespace) {
                prefix.push(b' ');
            }
        }
        value = rest;
    }
    prefix.extend_from_slice(value);
    space(&prefix)
}
fn author(from: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let remainder;
    let (name, address) = if let Some(at) = from.iter().position(|&c| c == b'<') {
        let (left, right) = from.split_at(at);
        let addr = right.strip_prefix(b"<").unwrap_or_default().split(|&c| c == b'>').next().unwrap_or_default();
        let suffix = right.get(addr.len() + 2..).unwrap_or_default();
        remainder = space(&[left, b" ", suffix].concat());
        (remainder.as_slice(), addr)
    } else if let Some(at) = from.iter().position(|&c| c == b'@') {
        let (left, right) = from.split_at(at);
        let start = left.iter().rposition(u8::is_ascii_whitespace).map_or(0, |i| i + 1);
        let end = at + right.iter().position(u8::is_ascii_whitespace).unwrap_or(right.len());
        let addr = from.get(start..end).unwrap_or_default();
        let name = if start == 0 { from.get(end..).unwrap_or_default() } else { from.get(..start).unwrap_or_default() };
        (name.trim_ascii(), addr)
    } else {
        return (Vec::new(), Vec::new());
    };
    let mut cleaned = Vec::new();
    let mut quoted = false;
    let mut depth = 0usize;
    let mut chars = name.iter().copied();
    while let Some(b) = chars.next() {
        match b {
            b'\\' if quoted || depth > 0 => {
                cleaned.extend(chars.next());
                continue;
            }
            b'"' if depth == 0 => {
                quoted = !quoted;
                continue;
            }
            b'(' if !quoted => depth += 1,
            b')' if !quoted => depth = depth.saturating_sub(1),
            _ => (),
        }
        cleaned.push(b);
    }
    if let [b'(', inner @ .., b')'] = cleaned.as_slice() {
        cleaned = inner.to_vec();
    }
    if cleaned.is_empty() || cleaned.len() > 60 || cleaned.iter().any(|b| matches!(b, b'@' | b'<' | b'>')) {
        cleaned = address.to_vec();
    }
    (space(&cleaned), address.to_vec())
}
fn patch_start(s: &[u8]) -> bool {
    s.starts_with(b"diff -")
        || s.starts_with(b"Index: ")
        || s.strip_prefix(b"---").is_some_and(|v| {
            v.ends_with(b"\n") && v.trim_ascii().is_empty() || matches!(v,[b' ',c,..] if !c.is_ascii_whitespace())
        })
}
fn cut(s: &[u8]) -> bool {
    // Git mailinfo.c counts spaces following perforations but rejects sparse marks.
    let s = s.trim_ascii_start();
    let mut rest = s;
    let (mut marked, mut gap, mut visible) = (0, 0, 0);
    let (mut active, mut scissors) = (false, false);
    while let Some((&b, tail)) = rest.split_first() {
        rest = tail;
        if b.is_ascii_whitespace() {
            gap += usize::from(active);
            continue;
        }
        visible = s.len() - tail.len();
        active = b == b'-';
        if matches!((b, tail.first()), (b'>', Some(b'8' | b'%')) | (b'8' | b'%', Some(b'<'))) {
            scissors = true;
            active = true;
            marked += 1;
            rest = tail.get(1..).unwrap_or_default();
        }
        marked += usize::from(active);
    }
    scissors && visible >= 8 && marked + gap > visible / 3 && marked > gap
}
#[derive(Default)]
pub(crate) struct Mail {
    pub(crate) invalid_subject: bool,
    pub(crate) metadata: Vec<u8>,
    pub(crate) message: Vec<u8>,
    pub(crate) patch: Vec<u8>,
    pub(crate) flowed: bool,
}
impl Mail {
    pub(crate) fn for_quilt(input: &[u8], brackets: bool) -> Result<Self> {
        let mail = Self::parse(input, &Options { brackets, ..Default::default() })?;
        if mail.invalid_subject {
            return Err(Error::invalid(Self::SUBJECT_ERROR));
        }
        Ok(mail)
    }
    pub(crate) const SUBJECT_ERROR: &str = "a NUL byte in 'Subject' is not allowed.";
    #[cfg(test)]
    fn for_am(input: &[u8]) -> Result<Self> {
        Self::parse(input, &Options::default())
    }
    fn record(&mut self, key: &[u8], value: &[u8]) {
        self.metadata.extend_from_slice(key);
        self.metadata.extend_from_slice(value);
        self.metadata.push(b'\n');
    }
    pub(crate) fn parse(input: &[u8], opts: &Options) -> Result<Self> {
        let mut primary = Headers::default();
        let input = primary.read(input.trim_ascii_start(), opts, false)?;
        let mut input = input;
        let multipart = primary.boundary.is_some();
        let mut attachment = None;
        if let Some(boundary) = primary.boundary.take() {
            let mut part = None;
            let mut first_part = None;
            let mut closed = false;
            let mut offset = 0;
            for line in input.split_inclusive(|&b| b == b'\n') {
                if let Some(suffix) = line.trim_ascii_end().strip_prefix(&boundary[..]) {
                    match (suffix, part) {
                        (b"", None) => part = Some(offset + line.len()),
                        (b"--", Some(start)) => {
                            input = input.get(start..offset).ok_or_else(|| Error::invalid("invalid mail part"))?;
                            closed = true;
                            break;
                        }
                        (b"", Some(start)) if first_part.is_none() => {
                            first_part = input.get(start..offset);
                            part = Some(offset + line.len());
                        }
                        (b"", Some(_)) => return Err(Error::unsupported("multiple mail parts")),
                        _ => (),
                    }
                }
                offset += line.len();
            }
            if !closed {
                return Err(Error::invalid("missing closing mail boundary"));
            }
            if let Some(first) = first_part {
                let mut headers = Headers::default();
                let body = headers.read(input, opts, false)?;
                if !headers.patch_part || headers.flowed || headers.boundary.is_some() {
                    return Err(Error::unsupported("multiple mail parts"));
                }
                let patch = mime::body(body, &headers.transfer)?;
                if !patch.starts_with(b"diff --git ") {
                    return Err(Error::unsupported("non-patch attachment"));
                }
                attachment = Some(patch);
                input = first;
            }
            let mut inner = Headers::default();
            input = inner.read(input, opts, false)?;
            if inner.boundary.is_some() {
                return Err(Error::unsupported("nested mail parts"));
            }
            primary.transfer = inner.transfer;
            primary.charset = inner.charset;
            primary.flowed = inner.flowed;
            primary.delsp = inner.delsp;
        }
        let mut decoded = mime::body(input, &primary.transfer)?;
        if let Some(patch) = attachment {
            if primary.flowed || !decoded.ends_with(b"\n") {
                return Err(Error::unsupported("flowed or incomplete attachment preamble"));
            }
            decoded.to_mut().extend_from_slice(&patch);
        }
        if primary.flowed {
            let mut unfolded = Vec::with_capacity(decoded.len());
            for line in decoded.split_inclusive(|&b| b == b'\n') {
                let text = line.strip_suffix(b"\r\n").or_else(|| line.strip_suffix(b"\n")).unwrap_or(line);
                if text == b"-- " {
                    unfolded.extend_from_slice(line);
                } else if let Some(prefix) = text.strip_prefix(b" ").unwrap_or(text).strip_suffix(b" ") {
                    unfolded.extend_from_slice(prefix);
                    if !primary.delsp {
                        unfolded.push(b' ');
                    }
                } else {
                    unfolded.extend_from_slice(line.strip_prefix(b" ").unwrap_or(line));
                }
            }
            decoded = std::borrow::Cow::Owned(unfolded);
        } else if decoded.windows(2).any(|w| w == b"\r\n") {
            match opts.quoted_cr {
                QuotedCr::Warn => eprintln!("warning: quoted CRLF detected"),
                QuotedCr::Keep => (),
                QuotedCr::Strip => {
                    let mut stripped = Vec::with_capacity(decoded.len());
                    for line in decoded.split_inclusive(|&b| b == b'\n') {
                        if let Some(body) = line.strip_suffix(b"\r\n") {
                            stripped.extend_from_slice(body);
                            stripped.push(b'\n');
                        } else {
                            stripped.extend_from_slice(line);
                        }
                    }
                    decoded = std::borrow::Cow::Owned(stripped);
                }
            }
        }
        let mut rest = decoded.as_ref();
        let mut secondary = Headers::default();
        let mut mail = Self { flowed: primary.flowed, ..Self::default() };
        let mut first = true;
        while !rest.is_empty() {
            if first {
                while let Some(tail) = rest.strip_prefix(b"\n") {
                    rest = tail;
                }
                if !opts.no_inbody {
                    rest = secondary.read(rest, opts, true)?;
                }
                first = false;
            }
            let (current, tail) = line(rest);
            if patch_start(current) {
                mail.patch.extend_from_slice(rest);
                if multipart {
                    mail.patch.push(b'\n');
                }
                break;
            }
            if opts.scissors && cut(current) {
                mail.message.clear();
                secondary = Headers::default();
                first = true;
            } else {
                mail.message.extend_from_slice(current);
            }
            rest = tail;
        }
        mime::recode(&primary.charset, &mut mail.message, 0, opts)?;
        if mail.patch.is_empty() {
            secondary = Headers::default();
        } else if opts.message_id
            && let Some(id) = primary.id
        {
            mail.message.extend_from_slice(b"Message-ID: ");
            mail.message.extend_from_slice(&id);
            mail.message.push(b'\n');
        }
        if let Some(from) = secondary.from.or(primary.from) {
            let (name, email) = author(&from);
            mail.record(b"Author: ", &name);
            mail.record(b"Email: ", &email);
        }
        if let Some(mut s) = secondary.subject.or(primary.subject) {
            // mailinfo still emits the decoded prefix and patch on a bad subject.
            if let Some(end) = s.iter().position(|&b| b == 0) {
                s.truncate(end);
                mail.invalid_subject = true;
            }
            for line in subject(&s, opts).split(|&b| b == b'\n') {
                mail.record(b"Subject: ", line);
            }
        }
        if let Some(date) = secondary.date.or(primary.date) {
            let mut value = space(&date);
            if date.ends_with(b" ") {
                value.push(b' ');
            }
            mail.record(b"Date: ", &value);
        }
        mail.metadata.push(b'\n');
        Ok(mail)
    }
}
pub(super) fn run(
    repo: Option<&fori_repo::Repository>,
    config: &Config,
    cwd: &Path,
    out: &mut dyn Write,
    args: &[OsString],
) -> Result<ExitStatus> {
    let mut opts = Options::configured(config)?;
    let mut explicit = None;
    let mut paths = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" => {
                paths.extend(args);
                break;
            }
            b"-k" => opts.keep = true,
            b"-b" => opts.brackets = true,
            b"-m" | b"--message-id" => opts.message_id = true,
            b"--no-message-id" => opts.message_id = false,
            b"-u" => {
                opts.no_convert = false;
                explicit = None;
            }
            b"-n" => opts.no_convert = true,
            b"--scissors" => opts.scissors = true,
            b"--no-scissors" => opts.scissors = false,
            b"--no-inbody-headers" => opts.no_inbody = true,
            b"--inbody-headers" => opts.no_inbody = false,
            s if let Some(action) = s.strip_prefix(b"--quoted-cr=") => opts.quoted_cr = QuotedCr::parse(action)?,
            s if let Some(cs) = s.strip_prefix(b"--encoding=") => {
                opts.no_convert = false;
                explicit = Some(cs);
            }
            [b'-', ..] => return Err(Error::unsupported("mailinfo option")),
            _ => paths.push(arg),
        }
    }
    let [message, patch] = paths.as_slice() else {
        return Ok(ExitStatus::Usage);
    };
    opts.latin1 &= explicit.is_none();
    if !opts.no_convert && !opts.latin1 {
        mime::charset(explicit.or_else(|| config.get("i18n.commitencoding")).unwrap_or(b"utf-8"))?;
    }
    let prepare =
        |name: &OsString| (name != "/dev/null").then(|| Destination::for_repo(repo, cwd, name.as_bytes())).transpose();
    let message = prepare(message)?;
    let diff = prepare(patch)?;
    if let (Some(a), Some(b)) = (&message, &diff) {
        a.distinct(b)?;
    }
    let mut input = Vec::new();
    io::stdin().lock().read_to_end(&mut input).map_err(|e| Error::io("read mail", "stdin", e))?;
    let mail = Mail::parse(&input, &opts)?;
    match (message, diff) {
        (Some(a), Some(b)) => a.publish_pair(&mail.message, &b, &mail.patch)?,
        (Some(a), None) => a.publish(&mail.message)?,
        (None, Some(b)) => b.publish(&mail.patch)?,
        (None, None) => (),
    }
    if input.trim_ascii().is_empty() {
        eprintln!("error: empty patch: '{}'", patch.to_string_lossy());
        return Ok(ExitStatus::Failure);
    }
    out.write_all(&mail.metadata).map_err(output_error)?;
    if mail.invalid_subject {
        eprintln!("error: {}", Mail::SUBJECT_ERROR);
        return Ok(ExitStatus::Failure);
    }
    Ok(ExitStatus::Success)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_words_and_body_leave_patch_bytes_alone() -> Result<()> {
        let mail = Mail::for_am(b"Subject: =?ISO8859-1?Q?caf=E9?= =?ISO8859-2?Q?_=A1?=\nContent-Type: text/plain; charset=iso-8859-1\n\ncaf\xe9\n---\n+\xe9\n")?;
        assert_eq!(mail.metadata, "Subject: café Ą\n\n".as_bytes());
        assert_eq!(mail.message, "café\n".as_bytes());
        assert_eq!(mail.patch, b"---\n+\xe9\n");
        Ok(())
    }
    #[test]
    fn latin1_output_preserves_unlabelled_bytes_and_rejects_loss() -> Result<()> {
        let opts = Options { latin1: true, ..Options::default() };
        let mail = Mail::parse(b"Subject: raw \xe9 =?UTF-8?Q?=C2=80?=\n\nraw \xe9\n---\n+\xff\n", &opts)?;
        assert_eq!(mail.metadata, b"Subject: raw \xe9 \x80\n\n");
        assert_eq!(mail.message, b"raw \xe9\n");
        assert_eq!(mail.patch, b"---\n+\xff\n");
        for input in [
            b"Subject: =?UTF-8?Q?=E2=82=AC?=\n\n".as_slice(),
            b"Content-Type: text/plain; charset=UTF-8\n\n\xe2\x82\xac\n",
        ] {
            assert!(
                matches!(Mail::parse(input, &opts), Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(_)))
            );
        }
        Ok(())
    }
    #[test]
    fn author_comments_and_quoted_phrases() {
        assert_eq!(author(br#"(a "note") "Some One" <a@b> (extra)"#).0, br#"a "note") Some One (extra"#);
        assert_eq!(author(b"<a@b> (Some One)").0, b"Some One");
    }
    #[test]
    fn embedded_patch_headers() -> Result<()> {
        let mail = Mail::for_am(b"Subject: outer\n\n>From 1234567890123456789012345678901234567890 Mon Sep 17 00:00:00 2001\n[PATCH] inner\nDate: today\n\n---\n")?;
        assert_eq!(mail.metadata, b"Subject: inner\nDate: today \n\n");
        Ok(())
    }
    #[test]
    fn flowed_text_unstuffs_without_joining_the_signature() -> Result<()> {
        let mail = Mail::for_am(b"Content-Type: text/plain; format=flowed; delsp=yes\n\n soft \nbreak\n-- \nend\n")?;
        assert_eq!(mail.message, b"softbreak\n-- \nend\n");
        assert!(Mail::for_am(b"Subject: =?utf-8?q?a=00b?=\n\nmsg")?.invalid_subject);
        Ok(())
    }
    #[test]
    fn spaced_scissors() {
        assert!(cut(b" - - >8 - - please remove everything above this line - - >8 - -\n"));
        assert!(!cut(b" This line is not a scissors mark -- >8 -- but talks about it.\n"));
    }
    #[test]
    fn damaged_headers() {
        let sample=b"From: User <a@b>\nSubject: =?utf-8?q?=5BPATCH=5D_title?=\nContent-Transfer-Encoding: quoted-printable\n\nhello\n---\ndiff --git a/a b/a\n";
        let mut seed = 567u32;
        for i in 0..4096 {
            let mut data = sample.to_vec();
            for _ in 0..=i % 7 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                if let Some(b) = data.get_mut(seed as usize % sample.len()) {
                    *b = (seed >> 24) as u8;
                }
            }
            let _ = Mail::parse(&data, &Options::default());
        }
    }
}
