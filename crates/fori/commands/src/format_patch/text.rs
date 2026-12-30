pub(super) use crate::pretty::mail::{field, utf8};
use fori_core::{Error, Result};

/// Skip blank lines, not indentation on the first nonblank line.
pub(super) fn skip_blank(mut raw: &[u8]) -> &[u8] {
    for line in raw.split_inclusive(|&c| c == b'\n') {
        if !line.trim_ascii_end().is_empty() {
            break;
        }
        raw = raw.split_at(line.len()).1;
    }
    raw
}

/// The series filename uses only the first line, even for a folded subject.
pub(super) fn subject(mut raw: &[u8], keep: bool, limit: usize) -> Result<(Vec<u8>, usize, &[u8])> {
    let mut title = Vec::new();
    let mut first = 0;
    for line in raw.split_inclusive(|&c| c == b'\n') {
        raw = raw.split_at(line.len()).1;
        let line = line.trim_ascii_end();
        if line.is_empty() {
            break;
        }
        if title.is_empty() {
            first = line.len();
        } else {
            title.push(if keep { b'\n' } else { b' ' });
        }
        if title.len().saturating_add(line.len()) > limit {
            return Err(Error::unsupported("oversized mail subject"));
        }
        title.extend_from_slice(line);
    }
    Ok((title, first, skip_blank(raw)))
}

// diff-tree has no series prefix, so the whole subject width is available for folding.
pub(crate) fn stream_mail<H: fori_core::HashKind>(
    fmt: &crate::pretty::Format,
    entry: &crate::pretty::Entry<'_, H>,
    charset: &[u8],
) -> Result<Vec<u8>> {
    use crate::pretty::mail;
    let author = super::Person::parse(entry.raw, b"author ");
    if author.email.iter().any(u8::is_ascii_control) {
        return Err(Error::unsupported("control character in mail address"));
    }
    let encode = !fmt.raw_mail_headers;
    let msg = skip_blank(entry.commit.message());
    let (title, _, body) = subject(msg, false, 65_536)?;
    let mut out = Vec::new();
    out.extend_from_slice(b"From ");
    out.extend_from_slice(entry.id.hex().as_bytes());
    out.extend_from_slice(b" Mon Sep 17 00:00:00 2001\nFrom: ");
    super::headers::sender(&mut out, &author, encode, charset)?;
    mail::fold_from(&mut out, 0, encode)?;
    out.extend_from_slice(b"\nDate: ");
    super::date_value(author.date, b"rfc", &mut out)?;
    out.extend_from_slice(b"\nSubject:");
    if !title.is_empty() {
        out.push(b' ');
        mail::subject(&mut out, &title, encode, charset)?;
    }
    if !msg.is_ascii() || msg.contains(&0x1b) {
        out.extend_from_slice(b"\nMIME-Version: 1.0\nContent-Type: text/plain; charset=");
        out.extend_from_slice(charset);
        out.extend_from_slice(b"\nContent-Transfer-Encoding: 8bit");
    }
    out.extend_from_slice(b"\n\n");
    let body = body.trim_ascii_end();
    if !body.is_empty() {
        // Git expands tabs instead of applying mboxrd quoting when a width is set.
        let tabs = fmt.tabs.unwrap_or(0);
        mail::body(body, tabs == 0 && fmt.style == b"mboxrd", tabs, &mut out);
        out.push(b'\n');
    }
    if !entry.notes.is_empty() {
        out.extend_from_slice(b"---\n");
        out.extend_from_slice(entry.notes);
    }
    Ok(out)
}

// RFC 2047 folding treats non-UTF-8 text as individual bytes. Never emit an unchecked label.
pub(super) fn single_byte(charset: &[u8]) -> bool {
    [
        b"ascii".as_slice(),
        b"iso_8859-1",
        b"us-ascii",
        b"iso-8859-2",
        b"iso8859-2",
        b"windows-1252",
        b"cp1252",
        b"windows-1251",
        b"cp1251",
        b"koi8-r",
    ]
    .iter()
    .any(|label| charset.eq_ignore_ascii_case(label))
}

#[test]
fn malformed_bytes_do_not_hide_header_controls() -> Result<()> {
    let mut header = b"Subject: ".to_vec();
    for raw in [b"\xff\rBcc:", b"\xff\0Bcc:"] {
        assert!(field(&mut header, raw, false, true, b"UTF-8").is_err());
    }
    assert!(field(&mut header, b"\xff\nBcc:", true, true, b"UTF-8").is_err());
    field(&mut header, b"\xff\nBcc:", false, true, b"UTF-8")?;
    assert_eq!(header, b"Subject: =?UTF-8?q?=FF=0ABcc:?=");
    Ok(())
}
