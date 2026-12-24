//! Taking e-mails apart. Ported from mailinfo.c.

use crate::config::{config_error_nonbool, git_config_bool, repo_config};
use crate::ctype::isspace;
use crate::environment::git_default_config;
use crate::hex::hex2chr;
use crate::repository::Repository;
use crate::stdio::Stream;
use crate::strbuf;
use crate::usage::{b, errno, strerror};
use crate::utf8::{reencode_string, same_encoding};
use crate::wrapper::open_once;

/// One more than the number of nested boundaries, as in C.
const MAX_BOUNDARIES: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotedCrAction {
    Unset,
    Nowarn,
    Warn,
    Strip,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransferEncoding {
    DontCare,
    QuotedPrintable,
    Base64,
}

const HEADER: [&str; 3] = ["From", "Subject", "Date"];
const SUBJECT: usize = 1;

type HeaderData = [Option<Vec<u8>>; HEADER.len()];

/// Which of the headers to look for data in.
#[derive(Clone, Copy)]
enum Headers {
    Primary { overwrite: bool },
    Secondary,
}

pub struct Mailinfo {
    pub keep_subject: bool,
    pub keep_non_patch_brackets_in_subject: bool,
    pub quoted_cr: QuotedCrAction,
    pub add_message_id: bool,
    pub use_scissors: bool,
    pub use_inbody_headers: bool,
    /// Nothing is re-encoded without it.
    pub metainfo_charset: Option<Vec<u8>>,
    /// The author, once the mail was processed.
    pub name: Vec<u8>,
    pub email: Vec<u8>,
    pub log_message: Vec<u8>,
    pub patch_lines: i32,

    patchfile: Option<Stream>,
    /// Boundaries of the parts we are in, innermost last.
    content: Vec<Vec<u8>>,
    charset: Vec<u8>,
    pub format_flowed: bool,
    delsp: bool,
    have_quoted_cr: bool,
    message_id: Option<Vec<u8>>,
    transfer_encoding: TransferEncoding,
    /// still reading log or are we copying patch?
    filter_stage: bool,
    /// still checking in-body headers?
    header_stage: bool,
    inbody_header_accum: Vec<u8>,
    p_hdr_data: HeaderData,
    s_hdr_data: HeaderData,
    input_error: i32,
}

/// The text up to the first NUL.
fn cstr(s: &[u8]) -> &[u8] {
    &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
}

fn find(s: &[u8], needle: &[u8]) -> Option<usize> {
    s.windows(needle.len()).position(|w| w == needle)
}

fn find_byte(s: &[u8], c: u8) -> Option<usize> {
    s.iter().position(|&x| x == c)
}

fn strcasestr(s: &[u8], needle: &[u8]) -> Option<usize> {
    cstr(s).windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle))
}

/// The byte at `i`, or the terminating NUL.
fn at(s: &[u8], i: usize) -> u8 {
    s.get(i).copied().unwrap_or(0)
}

/// Turns runs of white space into single spaces.
fn cleanup_space(sb: &mut Vec<u8>) {
    let mut in_space = false;
    sb.retain_mut(|c| {
        let keep = !(in_space && isspace(*c));
        in_space = isspace(*c);
        if in_space {
            *c = b' ';
        }
        keep
    });
}

fn get_sane_name(name: Vec<u8>, email: &[u8]) -> Vec<u8> {
    if name.is_empty() || 60 < name.len() || cstr(&name).iter().any(|c| b"@<>".contains(c)) {
        email.to_vec()
    } else {
        name
    }
}

fn unquote_comment<'a>(outbuf: &mut Vec<u8>, mut input: &'a [u8]) -> &'a [u8] {
    let mut take_next_literally = false;
    let mut depth = 1;
    outbuf.push(b'(');
    while let Some((&c, rest)) = input.split_first() {
        input = rest;
        if take_next_literally {
            take_next_literally = false;
        } else {
            match c {
                b'\\' => {
                    take_next_literally = true;
                    continue;
                }
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => (),
            }
        }
        outbuf.push(c);
        if depth == 0 {
            break;
        }
    }
    input
}

fn unquote_quoted_string<'a>(outbuf: &mut Vec<u8>, mut input: &'a [u8]) -> &'a [u8] {
    let mut take_next_literally = false;
    while let Some((&c, rest)) = input.split_first() {
        input = rest;
        if take_next_literally {
            take_next_literally = false;
        } else {
            match c {
                b'\\' => {
                    take_next_literally = true;
                    continue;
                }
                b'"' => break,
                _ => (),
            }
        }
        outbuf.push(c);
    }
    input
}

fn unquote_quoted_pair(line: &[u8]) -> Vec<u8> {
    let mut outbuf = Vec::with_capacity(line.len());
    let mut input = cstr(line);
    while let Some((&c, rest)) = input.split_first() {
        input = match c {
            b'"' => unquote_quoted_string(&mut outbuf, rest),
            b'(' => unquote_comment(&mut outbuf, rest),
            _ => {
                outbuf.push(c);
                rest
            }
        };
    }
    outbuf
}

// NOTE NOTE NOTE.  We do not claim we do full MIME.  We just attempt to have
// enough heuristics to grok MIME encoded patches often found on our mailing
// lists.  For example, we do not even treat header lines case insensitively.

fn slurp_attr(line: &[u8], name: &[u8]) -> Option<Vec<u8>> {
    let ap = &cstr(line)[strcasestr(line, name)? + name.len()..];
    let (ap, ends): (_, &[u8]) = match ap.strip_prefix(b"\"") {
        Some(ap) => (ap, b"\""),
        None => (ap, b"; \t"),
    };
    Some(ap.iter().copied().take_while(|c| !ends.contains(c)).collect())
}

fn has_attr_value(line: &[u8], name: &[u8], value: &[u8]) -> bool {
    slurp_attr(line, name).is_some_and(|v| v.eq_ignore_ascii_case(value))
}

fn skip_header<'a>(line: &'a [u8], hdr: &str) -> Option<&'a [u8]> {
    let line = cstr(line);
    let (name, val) = line.split_at_checked(hdr.len())?;
    let mut val = val.strip_prefix(b":").filter(|_| name.eq_ignore_ascii_case(hdr.as_bytes()))?;
    while let Some((_, rest)) = val.split_first().filter(|(c, _)| isspace(**c)) {
        val = rest;
    }
    Some(val)
}

fn is_format_patch_separator(line: &[u8]) -> bool {
    const SAMPLE: &[u8] = b"From e6807f3efca28b30decfecb1732a56c7db1137ee Mon Sep 17 00:00:00 2001\n";
    line.len() == SAMPLE.len()
        && line.starts_with(b"From ")
        && line[5..].iter().take_while(|c| b"0123456789abcdef".contains(c)).count() == 40
        && line[45..] == SAMPLE[45..]
}

fn decode_q_segment(q_seg: &[u8], rfc2047: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(q_seg.len());
    let mut input = cstr(q_seg);
    while let Some((&c, rest)) = input.split_first() {
        input = rest;
        if c == b'=' {
            if matches!(rest.first(), None | Some(b'\n')) {
                break; // drop trailing newline
            }
            if let Some(ch) = hex2chr(rest) {
                out.push(ch);
                input = &rest[2..];
                continue;
            }
            // garbage -- fall through
        }
        // rfc2047 4.2 (2)
        out.push(if rfc2047 && c == b'_' { b' ' } else { c });
    }
    out
}

fn decode_b_segment(b_seg: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b_seg.len());
    let (mut pos, mut acc) = (0, 0);
    for &c in cstr(b_seg) {
        let c = match c {
            b'+' => 62,
            b'/' => 63,
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            _ => continue, // garbage
        };
        match pos {
            0 => acc = c << 2,
            1 => {
                out.push(acc | (c >> 4));
                acc = (c & 15) << 4;
            }
            2 => {
                out.push(acc | (c >> 2));
                acc = (c & 3) << 6;
            }
            _ => {
                out.push(acc | c);
                acc = 0;
            }
        }
        pos = (pos + 1) % 4;
    }
    out
}

fn patchbreak(line: &[u8]) -> bool {
    // Beginning of a "diff -" header? CVS "Index: " line?
    if line.starts_with(b"diff -") || line.starts_with(b"Index: ") {
        return true;
    }
    // "--- <filename>" starts patches without headers
    // "---<sp>*" is a manual separator
    if line.len() < 4 || !line.starts_with(b"---") {
        return false;
    }
    // space followed by a filename?
    if line[3] == b' ' && !isspace(at(line, 4)) {
        return true;
    }
    // Just whitespace?
    line[3..].iter().find(|&&c| c == b'\n' || !isspace(c)) == Some(&b'\n')
}

fn is_scissors_line(line: &[u8]) -> bool {
    let line = cstr(line);
    let (mut scissors, mut gap, mut perforation) = (0, 0, 0);
    let (mut first_nonblank, mut last_nonblank) = (None, 0);
    let mut in_perforation = false;
    let mut i = 0;
    while i < line.len() {
        let c = line[i];
        i += 1;
        if isspace(c) {
            if in_perforation {
                perforation += 1;
                gap += 1;
            }
            continue;
        }
        last_nonblank = i - 1;
        first_nonblank.get_or_insert(i - 1);
        if c == b'-' {
            in_perforation = true;
            perforation += 1;
        } else if [&b">8"[..], b"8<", b">%", b"%<"].iter().any(|s| line[i - 1..].starts_with(s)) {
            in_perforation = true;
            perforation += 2;
            scissors += 2;
            i += 1;
        } else {
            in_perforation = false;
        }
    }
    // The mark must be at least 8 bytes long (e.g. "-- >8 --"). Even though
    // there can be arbitrary cruft on the same line (e.g. "cut here"), in
    // order to avoid misidentification, the perforation must occupy more than
    // a third of the visible width of the line, and dashes and scissors must
    // occupy more than half of the perforation.
    let visible = first_nonblank.map_or(0, |first| last_nonblank - first + 1);
    scissors != 0 && 8 <= visible && visible < perforation * 3 && gap * 2 < perforation
}

/// The section that defines the loosest possible field name is "3.6.8
/// Optional fields".
///
/// ```text
/// optional-field = field-name ":" unstructured CRLF
/// field-name = 1*ftext
/// ftext = %d33-57 / %59-126
/// ```
fn is_rfc2822_header(line: &[u8]) -> bool {
    // Count mbox From headers as headers
    line.starts_with(b"From ")
        || line.starts_with(b">From ")
        || line.iter().find(|&&c| !matches!(c, 33..=57 | 59..=126)) == Some(&b':')
}

/// Reads a header with its continuation lines. Returns false for the line that
/// ends the headers.
fn read_one_header_line(line: &mut Vec<u8>, input: &mut Stream) -> bool {
    // Get the first part of the line.
    if !strbuf::getdelim(line, input, b'\n') {
        return false;
    }
    // Is it an empty line or not a valid rfc2822 header?
    // If so, stop here, and return false ("not a header")
    strbuf::rtrim(line);
    if line.is_empty() || !is_rfc2822_header(line) {
        // Re-add the newline
        line.push(b'\n');
        return false;
    }
    // Now we need to eat all the continuation lines..
    // Yuck, 2822 header "folding"
    let mut continuation = Vec::new();
    while let Some(peek) = input.getc() {
        input.ungetc(peek);
        if peek != b' ' && peek != b'\t' || !strbuf::getdelim(&mut continuation, input, b'\n') {
            break;
        }
        continuation[0] = b' ';
        strbuf::rtrim(&mut continuation);
        line.extend_from_slice(&continuation);
    }
    true
}

fn output_header_lines(fout: &mut Vec<u8>, hdr: &str, data: &[u8]) {
    for line in cstr(data).split(|&c| c == b'\n') {
        addf!(*fout, "{}: {}\n", hdr, b(line));
    }
}

fn create(path: &[u8]) -> Option<Stream> {
    let fd = open_once(path, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC, 0o666);
    if fd < 0 {
        // perror()
        eprintf!("{}: {}\n", b(path), strerror(errno()));
        return None;
    }
    Some(Stream::from_fd(fd))
}

pub fn mailinfo_parse_quoted_cr_action(action: &[u8]) -> Option<QuotedCrAction> {
    match action {
        b"nowarn" => Some(QuotedCrAction::Nowarn),
        b"warn" => Some(QuotedCrAction::Warn),
        b"strip" => Some(QuotedCrAction::Strip),
        _ => None,
    }
}

impl Mailinfo {
    /// `setup_mailinfo()`
    pub fn new(r: Option<&'static Repository>) -> Mailinfo {
        let mut mi = Mailinfo {
            keep_subject: false,
            keep_non_patch_brackets_in_subject: false,
            quoted_cr: QuotedCrAction::Warn,
            add_message_id: false,
            use_scissors: false,
            use_inbody_headers: true,
            metainfo_charset: None,
            name: Vec::new(),
            email: Vec::new(),
            log_message: Vec::new(),
            patch_lines: 0,
            patchfile: None,
            content: Vec::new(),
            charset: Vec::new(),
            format_flowed: false,
            delsp: false,
            have_quoted_cr: false,
            message_id: None,
            transfer_encoding: TransferEncoding::DontCare,
            filter_stage: false,
            header_stage: true,
            inbody_header_accum: Vec::new(),
            p_hdr_data: HeaderData::default(),
            s_hdr_data: HeaderData::default(),
            input_error: 0,
        };
        repo_config(r, &mut |var, value, kvi| {
            if !var.starts_with(b"mailinfo.") {
                return git_default_config(var, value, kvi);
            }
            match var {
                b"mailinfo.scissors" => mi.use_scissors = git_config_bool(var, value),
                b"mailinfo.quotedcr" => {
                    let Some(value) = value else { return config_error_nonbool(var) };
                    let Some(action) = mailinfo_parse_quoted_cr_action(value) else {
                        return error!("bad action '{}' for '{}'", b(value), b(var));
                    };
                    mi.quoted_cr = action;
                }
                // perhaps others here
                _ => (),
            }
            0
        });
        mi
    }

    /// John Doe <johndoe>
    fn parse_bogus_from(&mut self, line: &[u8]) {
        // This is fallback, so do not bother if we already have an e-mail
        // address.
        if !self.email.is_empty() {
            return;
        }
        let line = cstr(line);
        let Some(bra) = find_byte(line, b'<') else { return };
        let Some(ket) = find_byte(&line[bra..], b'>') else { return };
        self.email = line[bra + 1..bra + ket].to_vec();
        let mut name = line[..bra].to_vec();
        strbuf::trim(&mut name);
        self.name = get_sane_name(name, &self.email);
    }

    fn handle_from(&mut self, from: &[u8]) {
        let mut f = unquote_quoted_pair(from);
        let Some(mut pos) = find_byte(&f, b'@') else {
            return self.parse_bogus_from(from);
        };
        // If we already have one email, don't take any confusing lines
        if !self.email.is_empty() && f[pos + 1..].contains(&b'@') {
            return;
        }
        // Pick up the string around '@', possibly delimited with <> pair; that
        // is the email part.
        while pos > 0 {
            let c = f[pos - 1];
            if isspace(c) {
                break;
            }
            if c == b'<' {
                f[pos - 1] = b' ';
                break;
            }
            pos -= 1;
        }
        let el = f[pos..].iter().take_while(|c| !b" \n\t\r\x0b\x0c>".contains(c)).count();
        self.email = f[pos..pos + el].to_vec();
        f.drain(pos..(pos + el + 1).min(f.len()));
        // The remainder is name.  It could be
        //
        // - "John Doe <john.doe@xz>"                   (a), or
        // - "john.doe@xz (John Doe)"                   (b), or
        // - "John (zzz) Doe <john.doe@xz> (Comment)"   (c)
        //
        // but we have removed the email part, so
        //
        // - remove extra spaces which could stay after email (case 'c'), and
        // - trim from both ends, possibly removing the () pair at the end
        //   (cases 'a' and 'b').
        cleanup_space(&mut f);
        strbuf::trim(&mut f);
        if f.first() == Some(&b'(') && f.last() == Some(&b')') {
            f.remove(0);
            f.pop();
        }
        self.name = get_sane_name(f, &self.email);
    }

    fn handle_content_type(&mut self, line: &[u8]) {
        self.format_flowed = has_attr_value(line, b"format=", b"flowed");
        self.delsp = has_attr_value(line, b"delsp=", b"yes");
        if let Some(boundary) = slurp_attr(line, b"boundary=") {
            if self.content.len() + 1 >= MAX_BOUNDARIES {
                error!("Too many boundaries to handle");
                self.input_error = -1;
                return;
            }
            self.content.push([b"--", &boundary[..]].concat());
        }
        self.charset = slurp_attr(line, b"charset=").unwrap_or_default();
    }

    fn handle_content_transfer_encoding(&mut self, line: &[u8]) {
        self.transfer_encoding = if strcasestr(line, b"base64").is_some() {
            TransferEncoding::Base64
        } else if strcasestr(line, b"quoted-printable").is_some() {
            TransferEncoding::QuotedPrintable
        } else {
            TransferEncoding::DontCare
        };
    }

    /// False outside of multipart messages.
    fn is_multipart_boundary(&self, line: &[u8]) -> bool {
        self.content.last().is_some_and(|top| line.starts_with(top))
    }

    fn cleanup_subject(&self, subject: &mut Vec<u8>) {
        let mut i = 0;
        while i < subject.len() {
            match subject[i] {
                b'r' | b'R' => {
                    if subject.len() > i + 3 && subject[i + 1].eq_ignore_ascii_case(&b'e') && subject[i + 2] == b':' {
                        subject.drain(i..i + 3);
                        continue;
                    }
                }
                b' ' | b'\t' | b':' => {
                    subject.remove(i);
                    continue;
                }
                b'[' => {
                    if let Some(pos) = find_byte(cstr(&subject[i..]), b']') {
                        let remove = pos + 1;
                        if !self.keep_non_patch_brackets_in_subject
                            || (7 <= remove && find(&subject[i..i + remove], b"PATCH").is_some())
                        {
                            subject.drain(i..i + remove);
                        } else {
                            // If the input had a space after the ], keep it.
                            // We don't bother with finding the end of the
                            // space, since we later normalize it anyway.
                            i += remove;
                            if isspace(at(subject, i)) {
                                i += 1;
                            }
                        }
                        continue;
                    }
                }
                _ => (),
            }
            break;
        }
        strbuf::trim(subject);
    }

    /// Returns false after complaining.
    fn convert_to_utf8(&mut self, line: &mut Vec<u8>, charset: &[u8]) -> bool {
        let Some(metainfo_charset) = &self.metainfo_charset else { return true };
        if charset.is_empty() || same_encoding(Some(metainfo_charset), Some(charset)) {
            return true;
        }
        match reencode_string(line, metainfo_charset, Some(charset)) {
            Some(out) => {
                *line = out;
                true
            }
            None => {
                error!("cannot convert from {} to {}", b(charset), b(metainfo_charset));
                self.input_error = -1;
                false
            }
        }
    }

    /// Decodes RFC2047 B and Q encodings. The error tells whether nothing was
    /// decoded so far, which is when the input counts as bad.
    fn decode_header_1(&mut self, it: &[u8]) -> Result<Vec<u8>, bool> {
        let mut outbuf = Vec::new();
        let mut found_error = true; // pessimism
        let mut start = 0;
        while let Some(ep) = find(&it[start..], b"=?").map(|n| start + n) {
            // We are about to process an encoded-word that begins at ep. If
            // there is something before the encoded word, we should not lose
            // that "something", unless we have just processed an encoded-word,
            // and there is only LWS before the one we are about to process.
            let before = &it[start..ep];
            if start == 0 || !before.iter().all(|&c| isspace(c)) {
                outbuf.extend_from_slice(before);
            }
            // E.g.
            // ep : "=?iso-2022-jp?B?GyR...?= foo"
            // ep : "=?ISO-8859-1?Q?Foo=FCbar?= baz"
            let ep = ep + 2;
            let cp = ep + find_byte(&it[ep..], b'?').ok_or(found_error)?;
            if cp + 3 > it.len() || it[cp + 2] != b'?' {
                return Err(found_error);
            }
            let end = cp + 3 + find(&it[cp + 3..], b"?=").ok_or(found_error)?;
            let piece = &it[cp + 3..end];
            let mut dec = match it[cp + 1] {
                b'b' | b'B' => decode_b_segment(piece),
                b'q' | b'Q' => decode_q_segment(piece, true),
                _ => return Err(found_error),
            };
            found_error = false;
            if !self.convert_to_utf8(&mut dec, &it[ep..cp]) {
                return Err(found_error);
            }
            outbuf.extend_from_slice(&dec);
            start = end + 2;
        }
        outbuf.extend_from_slice(&it[start..]);
        Ok(outbuf)
    }

    /// The value of the header in `line` with any RFC2047 encoding unwrapped,
    /// or as it is if that fails.
    fn parse_header(&mut self, line: &[u8], hdr: &str) -> Option<Vec<u8>> {
        let val = skip_header(line, hdr)?;
        match self.decode_header_1(val) {
            Ok(val) => Some(val),
            Err(found_error) => {
                if found_error {
                    self.input_error = -1;
                }
                Some(val.to_vec())
            }
        }
    }

    fn check_header(&mut self, line: &[u8], which: Headers) -> bool {
        // search for the interesting parts
        for (i, header) in HEADER.iter().enumerate() {
            let wanted = match which {
                Headers::Primary { overwrite } => overwrite || self.p_hdr_data[i].is_none(),
                Headers::Secondary => self.s_hdr_data[i].is_none(),
            };
            if !wanted {
                continue;
            }
            if let Some(val) = self.parse_header(line, header) {
                match which {
                    Headers::Primary { .. } => self.p_hdr_data[i] = Some(val),
                    Headers::Secondary => self.s_hdr_data[i] = Some(val),
                }
                return true;
            }
        }
        // Content stuff
        if let Some(val) = self.parse_header(line, "Content-Type") {
            self.handle_content_type(&val);
            return true;
        }
        if let Some(val) = self.parse_header(line, "Content-Transfer-Encoding") {
            self.handle_content_transfer_encoding(&val);
            return true;
        }
        if let Some(val) = self.parse_header(line, "Message-ID") {
            if self.add_message_id {
                self.message_id = Some(val);
            }
            return true;
        }
        false
    }

    /// Whether the given line, or any line beginning with it, is an in-body
    /// header that was not seen yet.
    fn is_inbody_header(&self, line: &[u8]) -> bool {
        HEADER.iter().zip(&self.s_hdr_data).any(|(header, data)| data.is_none() && skip_header(line, header).is_some())
    }

    fn decode_transfer_encoding(&self, line: &mut Vec<u8>) {
        match self.transfer_encoding {
            TransferEncoding::QuotedPrintable => *line = decode_q_segment(line, false),
            TransferEncoding::Base64 => *line = decode_b_segment(line),
            TransferEncoding::DontCare => (),
        }
    }

    fn flush_inbody_header_accum(&mut self) {
        if self.inbody_header_accum.is_empty() {
            return;
        }
        let accum = std::mem::take(&mut self.inbody_header_accum);
        if !self.check_header(&accum, Headers::Secondary) {
            BUG!("inbody_header_accum, if not empty, must always contain a valid in-body header");
        }
    }

    fn check_inbody_header(&mut self, line: &[u8]) -> bool {
        if !self.inbody_header_accum.is_empty() && matches!(line.first(), Some(b' ' | b'\t')) {
            if self.use_scissors && is_scissors_line(line) {
                // This is a scissors line; do not consider this line as a
                // header continuation line.
                self.flush_inbody_header_accum();
                return false;
            }
            if self.inbody_header_accum.last() == Some(&b'\n') {
                self.inbody_header_accum.pop();
            }
            self.inbody_header_accum.extend_from_slice(line);
            return true;
        }
        self.flush_inbody_header_accum();
        if line.starts_with(b">From") && isspace(at(line, 5)) {
            return is_format_patch_separator(&line[1..]);
        }
        if line.starts_with(b"[PATCH]") && isspace(at(line, 7)) {
            self.s_hdr_data[SUBJECT] = Some(line.to_vec());
            return true;
        }
        if self.is_inbody_header(line) {
            self.inbody_header_accum.extend_from_slice(line);
            return true;
        }
        false
    }

    /// Returns true when the patch begins with `line`.
    fn handle_commit_msg(&mut self, line: &mut Vec<u8>) -> bool {
        if self.header_stage && (line.is_empty() || line == b"\n") {
            if !self.inbody_header_accum.is_empty() {
                self.flush_inbody_header_accum();
                self.header_stage = false;
            }
            return false;
        }
        // Only trim the first (blank) line of the commit message when ignoring
        // in-body headers.
        self.header_stage = self.use_inbody_headers && self.header_stage && self.check_inbody_header(line);
        if self.header_stage {
            return false;
        }
        // normalize the log message to UTF-8.
        let charset = self.charset.clone();
        if !self.convert_to_utf8(line, &charset) {
            return false;
        }
        if self.use_scissors && is_scissors_line(line) {
            self.log_message.clear();
            self.header_stage = true;
            // We may have already read "secondary headers"; purge them to give
            // ourselves a clean restart.
            self.s_hdr_data = HeaderData::default();
            return false;
        }
        if patchbreak(line) {
            if let Some(message_id) = &self.message_id {
                addf!(self.log_message, "Message-ID: {}\n", b(message_id));
            }
            return true;
        }
        self.log_message.extend_from_slice(line);
        false
    }

    fn handle_filter(&mut self, line: &mut Vec<u8>) {
        self.filter_stage = self.filter_stage || self.handle_commit_msg(line);
        if self.filter_stage {
            if let Some(patchfile) = &mut self.patchfile {
                patchfile.write(line);
            }
            self.patch_lines += 1;
        }
    }

    fn find_boundary(&self, line: &mut Vec<u8>, input: &mut Stream) -> bool {
        while strbuf::getdelim(line, input, b'\n') {
            if self.is_multipart_boundary(line) {
                return true;
            }
        }
        false
    }

    /// `line` is a boundary. Returns false if nothing follows.
    fn handle_boundary(&mut self, line: &mut Vec<u8>, input: &mut Stream) -> bool {
        let mut newline = b"\n".to_vec();
        while let Some(top) = self.content.last()
            && line.len() >= top.len() + 2
            && line[top.len()..].starts_with(b"--")
        {
            // we hit an end boundary
            // pop the current boundary off the stack
            self.content.pop();
            self.handle_filter(&mut newline);
            newline.clear(); // only the first of several ends adds a newline
            if self.input_error != 0 {
                return false;
            }
            // skip to the next boundary
            if !self.find_boundary(line, input) {
                return false;
            }
        }
        // set some defaults
        self.transfer_encoding = TransferEncoding::DontCare;
        self.charset.clear();
        // slurp in this section's info
        while read_one_header_line(line, input) {
            self.check_header(line, Headers::Primary { overwrite: false });
        }
        // replenish line
        if !strbuf::getdelim(line, input, b'\n') {
            return false;
        }
        line.push(b'\n');
        true
    }

    fn handle_filter_flowed(&mut self, line: &mut Vec<u8>, prev: &mut Vec<u8>) {
        if !self.format_flowed {
            if line.ends_with(b"\r\n") {
                self.have_quoted_cr = true;
                if self.quoted_cr == QuotedCrAction::Strip {
                    line.truncate(line.len() - 2);
                    line.push(b'\n');
                }
            }
            return self.handle_filter(line);
        }
        let mut len = line.len();
        if line.ends_with(b"\n") {
            len -= 1;
            if line[..len].ends_with(b"\r") {
                len -= 1;
            }
        }
        // Keep signature separator as-is.
        if &line[..len] == b"-- " {
            if !prev.is_empty() {
                self.handle_filter(prev);
                prev.clear();
            }
            return self.handle_filter(line);
        }
        // Unstuff space-stuffed line.
        if len != 0 && line[0] == b' ' {
            line.remove(0);
            len -= 1;
        }
        // Save flowed line for later, but without the soft line break.
        if len != 0 && line[len - 1] == b' ' {
            prev.extend_from_slice(&line[..len - usize::from(self.delsp)]);
            return;
        }
        // Prepend any previous partial lines
        line.splice(0..0, prev.drain(..));
        self.handle_filter(line);
    }

    fn summarize_quoted_cr(&self) {
        if self.have_quoted_cr && self.quoted_cr == QuotedCrAction::Warn {
            warning!("quoted CRLF detected");
        }
    }

    fn handle_body(&mut self, line: &mut Vec<u8>, input: &mut Stream) {
        let mut prev = Vec::new();
        // Skip up to the first boundary
        if !self.content.is_empty() && !self.find_boundary(line, input) {
            return;
        }
        loop {
            // process any boundary lines
            if self.is_multipart_boundary(line) {
                // flush any leftover
                if !prev.is_empty() {
                    self.handle_filter(&mut prev);
                    prev.clear();
                }
                self.summarize_quoted_cr();
                self.have_quoted_cr = false;
                if !self.handle_boundary(line, input) {
                    return;
                }
            }
            // Unwrap transfer encoding
            self.decode_transfer_encoding(line);
            if self.transfer_encoding == TransferEncoding::DontCare {
                self.handle_filter_flowed(line, &mut prev);
            } else {
                // Prepend any previous partial lines
                line.splice(0..0, prev.drain(..));
                // This is a decoded line that may contain multiple new lines.
                // Pass only one chunk at a time to handle_filter()
                for sb in line.split_inclusive(|&c| c == b'\n') {
                    if !sb.ends_with(b"\n") {
                        // Partial line, save it for later.
                        prev.extend_from_slice(sb);
                        break;
                    }
                    self.handle_filter_flowed(&mut sb.to_vec(), &mut prev);
                }
            }
            if self.input_error != 0 || !strbuf::getwholeline(line, input, b'\n') {
                break;
            }
        }
        if !prev.is_empty() {
            self.handle_filter(&mut prev);
        }
        self.summarize_quoted_cr();
        self.flush_inbody_header_accum();
    }

    fn handle_info(&mut self, output: &mut Vec<u8>) {
        for (i, header) in HEADER.iter().enumerate() {
            // only print inbody headers if we output a patch file
            let secondary = self.s_hdr_data[i].take().filter(|_| self.patch_lines != 0);
            let Some(mut hdr) = secondary.or_else(|| self.p_hdr_data[i].take()) else { continue };
            if hdr.contains(&0) {
                error!("a NUL byte in '{}' is not allowed.", header);
                self.input_error = -1;
            }
            match *header {
                "Subject" => {
                    if !self.keep_subject {
                        self.cleanup_subject(&mut hdr);
                        cleanup_space(&mut hdr);
                    }
                    output_header_lines(output, "Subject", &hdr);
                }
                "From" => {
                    cleanup_space(&mut hdr);
                    self.handle_from(&hdr);
                    addf!(*output, "Author: {}\n", b(cstr(&self.name)));
                    addf!(*output, "Email: {}\n", b(cstr(&self.email)));
                }
                _ => {
                    cleanup_space(&mut hdr);
                    addf!(*output, "{}: {}\n", header, b(cstr(&hdr)));
                }
            }
        }
        output.push(b'\n');
    }

    /// `mailinfo()`: writes the log message to the file `msg`, the patch to the
    /// file `patch` and the headers to
    /// `output`. Returns 0 on success.
    pub fn run(&mut self, input: &mut Stream, output: &mut Vec<u8>, msg: &[u8], patch: &[u8]) -> i32 {
        let Some(mut cmitmsg) = create(msg) else { return -1 };
        let Some(patchfile) = create(patch) else { return -1 };
        self.patchfile = Some(patchfile);
        loop {
            match input.getc() {
                None => return error!("empty patch: '{}'", b(patch)),
                Some(c) if isspace(c) => (),
                Some(c) => {
                    input.ungetc(c);
                    break;
                }
            }
        }
        // process the email header
        let mut line = Vec::new();
        while read_one_header_line(&mut line, input) {
            self.check_header(&line, Headers::Primary { overwrite: true });
        }
        self.handle_body(&mut line, input);
        cmitmsg.write(&self.log_message);
        cmitmsg.close();
        if let Some(patchfile) = self.patchfile.take() {
            patchfile.close();
        }
        self.handle_info(output);
        self.input_error
    }
}
