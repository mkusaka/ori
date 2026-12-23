//! Printing commits. Ported from pretty.c.

use crate::alloc::CommitRef;
use crate::color::{GIT_COLOR_BLUE, GIT_COLOR_GREEN, GIT_COLOR_RED, GIT_COLOR_RESET, GitColorbool, color_parse};
use crate::commit::{check_commit_signature, find_commit_header, list_iter};
use crate::config::{git_config_string, repo_config};
use crate::cstdlib::{strtol, strtoumax};
use crate::ctype::{isalnum, isprint, isspace};
use crate::date::{DateMode, DateModeType, Timestamp, date_overflows, show_date};
use crate::diff::{ColorDiff, diff_get_color, want_color};
use crate::environment::get_log_output_encoding;
use crate::gpg_interface::{SignatureCheck, TrustLevel};
use crate::grep::{GrepColor, GrepContext, GrepHeaderField, GrepParams, grep_next_match};
use crate::ident::{IdentSplit, ident_cmp, split_ident_line};
use crate::log_tree::{DecorationOptions, format_decorations, output_email_subject};
use crate::mailmap::Mailmap;
use crate::object_name::repo_find_unique_abbrev;
use crate::pager::{decimal_width, term_columns};
use crate::parse::git_parse_maybe_bool;
use crate::reflog_walk::ReflogWalkInfo;
use crate::regex::REG_NOTBOL;
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, get_revision_mark};
use crate::run_command::{ChildProcess, pipe_command};
use crate::strbuf::{expand_literal, expand_step, istarts_with, rtrim};
use crate::trailer::{ProcessTrailerOptions, format_trailers_from_commit};
use crate::usage::b;
use crate::utf8::{
    add_wrapped_bytes, add_wrapped_text, display_mode_esc_sequence_len, is_encoding_utf8, mbs_chrlen, reencode_string,
    same_encoding, utf8_replace, utf8_strnwidth, utf8_width,
};
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

/// The limit for formatting directives, which enable the caller to append
/// arbitrarily many bytes to the formatted buffer. This includes padding
/// and wrapping formatters.
const FORMATTING_LIMIT: i32 = 16 * 1024;

/// `enum cmit_fmt`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CmitFmt {
    Raw,
    #[default]
    Medium,
    Short,
    Full,
    Fuller,
    Oneline,
    Email,
    Mboxrd,
    Userformat,
    Unspecified,
}

impl CmitFmt {
    /// `cmit_fmt_is_mail()`: whether the commit format is mail.
    pub fn is_mail(self) -> bool {
        matches!(self, CmitFmt::Email | CmitFmt::Mboxrd)
    }

    /// `commit_format_is_empty()`: whether the format will produce an empty output.
    pub fn is_empty(self) -> bool {
        self == CmitFmt::Userformat && USER_FORMAT.with_borrow(|format| format.is_empty())
    }
}

/// `struct pretty_print_context`
pub struct PrettyPrintContext<'a> {
    // Callers should tweak these to change the behavior of pp_* functions.
    pub fmt: CmitFmt,
    pub abbrev: i32,
    pub after_subject: Option<Vec<u8>>,
    pub preserve_subject: bool,
    pub date_mode: DateMode,
    pub date_mode_explicit: bool,
    pub expand_tabs_in_log: i32,
    pub need_8bit_cte: i32,
    pub notes_message: Option<Vec<u8>>,
    pub reflog_info: Option<&'a ReflogWalkInfo>,
    pub rev: Option<&'a RevInfo>,
    pub output_encoding: Option<Vec<u8>>,
    pub mailmap: Option<&'a Mailmap>,
    pub color: GitColorbool,
    pub from_ident: Option<IdentSplit<'a>>,
    pub encode_email_headers: bool,
    /// How often %(describe) may still run.
    pub describe_max_invocations: Option<&'a Cell<u32>>,

    // Fields below here are manipulated internally by pp_* functions and
    // should not be counted on by callers.
    pub in_body_headers: Vec<Vec<u8>>,
    pub graph_width: usize,
}

impl Default for PrettyPrintContext<'_> {
    fn default() -> Self {
        PrettyPrintContext {
            // The first format, as in a zeroed structure.
            fmt: CmitFmt::Raw,
            abbrev: 0,
            after_subject: None,
            preserve_subject: false,
            date_mode: DateMode::default(),
            date_mode_explicit: false,
            expand_tabs_in_log: 0,
            need_8bit_cte: 0,
            notes_message: None,
            reflog_info: None,
            rev: None,
            output_encoding: None,
            mailmap: None,
            color: GitColorbool::Never,
            from_ident: None,
            encode_email_headers: false,
            describe_max_invocations: None,
            in_body_headers: Vec::new(),
            graph_width: 0,
        }
    }
}

impl PrettyPrintContext<'_> {
    fn grep_opt(&self) -> Option<&GrepParams> {
        self.rev.map(|rev| &rev.grep_filter.params)
    }
}

/// `struct cmt_fmt_map`
struct FormatMap {
    name: Vec<u8>,
    format: CmitFmt,
    is_tformat: bool,
    expand_tabs_in_log: i32,
    is_alias: bool,
    default_date_mode_type: DateModeType,
    user_format: Vec<u8>,
}

const BUILTIN_FORMATS_LEN: usize = 9;

thread_local! {
    static USER_FORMAT: RefCell<Rc<[u8]>> = RefCell::new(Rc::new([]));
    static COMMIT_FORMATS: RefCell<Option<Rc<Vec<FormatMap>>>> = const { RefCell::new(None) };
    static MAIL_MAP: OnceCell<&'static Mailmap> = const { OnceCell::new() };
}

fn save_user_format(rev: &mut RevInfo, cp: &[u8], is_tformat: bool) {
    USER_FORMAT.set(cp.into());
    if is_tformat {
        rev.use_terminator = true;
    }
    rev.commit_format = CmitFmt::Userformat;
}

fn git_pretty_formats_config(formats: &mut Vec<FormatMap>, var: &[u8], value: Option<&[u8]>) -> i32 {
    let Some(name) = var.strip_prefix(b"pretty.") else { return 0 };

    if formats[..BUILTIN_FORMATS_LEN].iter().any(|format| format.name == name) {
        return 0;
    }

    let mut fmt = None;
    if git_config_string(&mut fmt, var, value) != 0 {
        return -1;
    }
    let fmt = fmt.unwrap_or_default();

    let i = formats.iter().position(|format| format.name == name).unwrap_or_else(|| {
        formats.push(FormatMap {
            name: name.to_vec(),
            format: CmitFmt::Userformat,
            is_tformat: false,
            expand_tabs_in_log: 0,
            is_alias: false,
            default_date_mode_type: DateModeType::Normal,
            user_format: Vec::new(),
        });
        formats.len() - 1
    });
    // Like in C, an alias which is redefined as a format stays an alias.
    let format = &mut formats[i];
    if let Some(stripped) = fmt.strip_prefix(b"format:") {
        format.is_tformat = false;
        format.user_format = stripped.to_vec();
    } else if let Some(stripped) = fmt.strip_prefix(b"tformat:") {
        format.is_tformat = true;
        format.user_format = stripped.to_vec();
    } else if fmt.contains(&b'%') {
        format.is_tformat = true;
        format.user_format = fmt;
    } else {
        format.is_alias = true;
        format.user_format = fmt;
    }
    0
}

fn setup_commit_formats() -> Vec<FormatMap> {
    let builtin = |name: &str, format, is_tformat, expand_tabs_in_log| FormatMap {
        name: name.into(),
        format,
        is_tformat,
        expand_tabs_in_log,
        is_alias: false,
        default_date_mode_type: DateModeType::Normal,
        user_format: Vec::new(),
    };
    let mut formats = vec![
        builtin("raw", CmitFmt::Raw, false, 0),
        builtin("medium", CmitFmt::Medium, false, 8),
        builtin("short", CmitFmt::Short, false, 0),
        builtin("email", CmitFmt::Email, false, 0),
        builtin("mboxrd", CmitFmt::Mboxrd, false, 0),
        builtin("fuller", CmitFmt::Fuller, false, 8),
        builtin("full", CmitFmt::Full, false, 8),
        builtin("oneline", CmitFmt::Oneline, true, 0),
        FormatMap {
            default_date_mode_type: DateModeType::Short,
            user_format: b"%C(auto)%h (%s, %ad)".to_vec(),
            ..builtin("reference", CmitFmt::Userformat, true, 0)
        },
        // Please update $__git_log_pretty_formats in
        // git-completion.bash when you add new formats.
    ];
    debug_assert_eq!(formats.len(), BUILTIN_FORMATS_LEN);

    repo_config(Some(the_repository()), &mut |var, value, _| git_pretty_formats_config(&mut formats, var, value));
    formats
}

fn find_commit_format_recursive<'a>(
    formats: &'a [FormatMap],
    sought: &[u8],
    original: &[u8],
    num_redirections: usize,
) -> Option<&'a FormatMap> {
    if num_redirections >= formats.len() {
        die!("invalid --pretty format: '{}' references an alias which points to itself", b(original));
    }

    // The first one of the shortest names
    let found = formats.iter().filter(|format| istarts_with(&format.name, sought)).min_by_key(|f| f.name.len())?;
    if found.is_alias {
        return find_commit_format_recursive(formats, &found.user_format, original, num_redirections + 1);
    }
    Some(found)
}

/// `get_commit_format()`: sets the format of the revisions.
pub fn get_commit_format(arg: Option<&[u8]>, rev: &mut RevInfo) {
    rev.use_terminator = false;
    let Some(arg) = arg else {
        rev.commit_format = CmitFmt::default();
        return;
    };
    if let Some(arg) = arg.strip_prefix(b"format:") {
        save_user_format(rev, arg, false);
        return;
    }

    let tformat = arg.strip_prefix(b"tformat:");
    if arg.is_empty() || tformat.is_some() || arg.contains(&b'%') {
        save_user_format(rev, tformat.unwrap_or(arg), true);
        return;
    }

    let formats = COMMIT_FORMATS
        .with_borrow_mut(|formats| formats.get_or_insert_with(|| Rc::new(setup_commit_formats())).clone());
    let Some(format) = find_commit_format_recursive(&formats, arg, arg, 0) else {
        die!("invalid --pretty format: {}", b(arg));
    };

    rev.commit_format = format.format;
    rev.use_terminator = format.is_tformat;
    rev.expand_tabs_in_log_default = format.expand_tabs_in_log;
    if !rev.date_mode_explicit && format.default_date_mode_type != DateModeType::Normal {
        rev.date_mode.mode_type = format.default_date_mode_type;
    }
    if format.format == CmitFmt::Userformat {
        save_user_format(rev, &format.user_format, format.is_tformat);
    }
}

// Generic support for pretty-printing the header

/// Returns the length of the first line with its newline.
fn get_one_line(msg: &[u8]) -> usize {
    msg.iter().position(|&c| c == b'\n').map_or(msg.len(), |i| i + 1)
}

/// The message up to its first NUL, where it ends for C.
fn cstr(s: &[u8]) -> &[u8] {
    &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
}

/// High bit set, or ISO-2022-INT
fn non_ascii(ch: u8) -> bool {
    !ch.is_ascii() || ch == 0o33
}

pub fn has_non_ascii(s: &[u8]) -> bool {
    cstr(s).iter().any(|&ch| non_ascii(ch))
}

fn needs_rfc822_quoting(s: &[u8]) -> bool {
    s.iter().any(|c| b"()<>[]:;@,.\"\\".contains(c))
}

/// How many bytes are already used on the last line?
fn last_line_length(sb: &[u8]) -> usize {
    sb.iter().rev().take_while(|&&c| c != b'\n').count()
}

fn add_rfc822_quoted(out: &mut Vec<u8>, s: &[u8]) {
    out.push(b'"');
    for &c in s {
        if matches!(c, b'"' | b'\\') {
            out.push(b'\\');
        }
        out.push(c);
    }
    out.push(b'"');
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rfc2047Type {
    Subject,
    Address,
}

fn is_rfc2047_special(ch: u8, ty: Rfc2047Type) -> bool {
    // rfc2047, section 4.2:
    //
    //    8-bit values which correspond to printable ASCII characters other
    //    than "=", "?", and "_" (underscore), MAY be represented as those
    //    characters.  (But see section 5 for restrictions.)  In
    //    particular, SPACE and TAB MUST NOT be represented as themselves
    //    within encoded words.

    // rule out non-ASCII characters and non-printable characters (the
    // non-ASCII check should be redundant as isprint() is not localized
    // and only knows about ASCII, but be defensive about that)
    if non_ascii(ch) || !isprint(ch) {
        return true;
    }

    // rule out special printable characters (' ' should be the only
    // whitespace character considered printable, but be defensive and use
    // isspace())
    if isspace(ch) || matches!(ch, b'=' | b'?' | b'_') {
        return true;
    }

    // rfc2047, section 5.3:
    //
    //    As a replacement for a 'word' entity within a 'phrase', for example,
    //    one that precedes an address in a From, To, or Cc header.  The ABNF
    //    definition for 'phrase' from RFC 822 thus becomes:
    //
    //    phrase = 1*( encoded-word / word )
    //
    //    In this case the set of characters that may be used in a "Q"-encoded
    //    'encoded-word' is restricted to: <upper and lower case ASCII
    //    letters, decimal digits, "!", "*", "+", "-", "/", "=", and "_"
    //    (underscore, ASCII 95.)>.  An 'encoded-word' that appears within a
    //    'phrase' MUST be separated from any adjacent 'word', 'text' or
    //    'special' by 'linear-white-space'.
    if ty != Rfc2047Type::Address {
        return false;
    }

    // '=' and '_' are special cases and have been checked above
    !(isalnum(ch) || matches!(ch, b'!' | b'*' | b'+' | b'-' | b'/'))
}

fn needs_rfc2047_encoding(line: &[u8]) -> bool {
    line.iter().any(|&ch| non_ascii(ch) || ch == b'\n') || line.windows(2).any(|w| w == b"=?")
}

fn add_rfc2047(sb: &mut Vec<u8>, mut line: &[u8], encoding: &[u8], ty: Rfc2047Type) {
    const MAX_ENCODED_LENGTH: usize = 76; // per rfc2047
    let mut line_len = last_line_length(sb);

    addf!(*sb, "=?{}?q?", b(encoding));
    line_len += encoding.len() + 5; // 5 for =??q?

    while !line.is_empty() {
        // RFC 2047, section 5 (3):
        //
        // Each 'encoded-word' MUST represent an integral number of
        // characters.  A multi-octet character may not be split across
        // adjacent 'encoded- word's.
        let p = line;
        let chrlen = mbs_chrlen(&mut line, Some(encoding));
        let is_special = chrlen > 1 || is_rfc2047_special(p[0], ty);

        // "=%02X" * chrlen, or the byte itself
        let encoded_len = if is_special { 3 * chrlen } else { 1 };

        // According to RFC 2047, we could encode the special character
        // ' ' (space) with '_' (underscore) for readability. But many
        // programs do not understand this and just leave the
        // underscore in place. Thus, we do nothing special here, which
        // causes ' ' to be encoded as '=20', avoiding this problem.

        if line_len + encoded_len + 2 > MAX_ENCODED_LENGTH {
            // It won't fit with trailing "?=" --- break the line
            addf!(*sb, "?=\n =?{}?q?", b(encoding));
            line_len = encoding.len() + 5 + 1; // =??q? plus SP
        }

        for &c in &p[..chrlen] {
            if is_special {
                addf!(*sb, "={c:02X}");
            } else {
                sb.push(c);
            }
        }
        line_len += encoded_len;
    }
    sb.extend_from_slice(b"?=");
}

pub fn show_ident_date(ident: &IdentSplit<'_>, mode: &DateMode) -> Vec<u8> {
    let (mut date, mut tz): (Timestamp, i64) = (0, 0);
    if let Some((date_text, tz_text)) = ident.date {
        date = strtoumax(date_text).0;
        if date_overflows(date) {
            date = 0;
        } else {
            tz = strtol(tz_text).0;
            if tz >= i64::from(i32::MAX) || tz <= i64::from(i32::MIN) {
                tz = 0;
            }
        }
    }
    show_date(date, tz as i32, mode)
}

fn date_mode(mode_type: DateModeType) -> DateMode {
    DateMode { mode_type, ..DateMode::default() }
}

fn add_with_color(sb: &mut Vec<u8>, color: &[u8], buf: &[u8]) {
    sb.extend_from_slice(color);
    sb.extend_from_slice(buf);
    if !color.is_empty() {
        sb.extend_from_slice(GIT_COLOR_RESET);
    }
}

fn append_line_with_color(
    sb: &mut Vec<u8>,
    opt: Option<&GrepParams>,
    line: &[u8],
    color: GitColorbool,
    ctx: GrepContext,
    field: Option<GrepHeaderField>,
) {
    let Some(opt) = opt.filter(|opt| want_color(color) && !opt.invert) else {
        sb.extend_from_slice(line);
        return;
    };

    let line_color = &opt.colors[GrepColor::Selected as usize];
    let match_color = &opt.colors[GrepColor::MatchSelected as usize];

    let mut buf = line;
    let mut eflags = 0;
    while let Some(m) = grep_next_match(opt, buf, ctx, field, eflags) {
        if m.start == m.end {
            break;
        }
        add_with_color(sb, line_color, &buf[..m.start]);
        add_with_color(sb, match_color, &buf[m.start..m.end]);
        buf = &buf[m.end..];
        eflags = REG_NOTBOL;
    }

    if eflags != 0 {
        add_with_color(sb, line_color, buf);
    } else {
        sb.extend_from_slice(buf);
    }
}

/// `pp_user_info()`: adds a formatted ident line.
pub fn pp_user_info(pp: &mut PrettyPrintContext<'_>, what: &str, sb: &mut Vec<u8>, line: &[u8], encoding: &[u8]) {
    let mut max_length = 78; // per rfc2822

    if pp.fmt == CmitFmt::Oneline {
        return;
    }

    let line = line.split(|&c| c == b'\n').next().unwrap_or(line);
    let Some(ident) = split_ident_line(line) else { return };
    let (mut mail, mut name) = (ident.mail, ident.name);
    if let Some(mailmap) = pp.mailmap {
        mailmap.map_user(&mut mail, &mut name);
    }

    if pp.fmt.is_mail() {
        if let Some(from_ident) = pp.from_ident
            && (pp.rev.is_some_and(|rev| rev.force_in_body_from) || ident_cmp(&from_ident, &ident).is_ne())
        {
            pp.in_body_headers.push([b"From: ", name, b" <", mail, b">\n"].concat());
            mail = from_ident.mail;
            name = from_ident.name;
        }

        sb.extend_from_slice(b"From: ");
        if pp.encode_email_headers && needs_rfc2047_encoding(name) {
            add_rfc2047(sb, name, encoding, Rfc2047Type::Address);
            max_length = 76; // per rfc2047
        } else if needs_rfc822_quoting(name) {
            let mut quoted = Vec::new();
            add_rfc822_quoted(&mut quoted, name);
            add_wrapped_bytes(sb, &quoted, -6, 1, max_length);
        } else {
            add_wrapped_bytes(sb, name, -6, 1, max_length);
        }

        if (max_length as usize) < last_line_length(sb) + " <".len() + mail.len() + ">".len() {
            sb.push(b'\n');
        }
        addf!(*sb, " <{}>\n", b(mail));
    } else {
        let field = match what {
            "Author" => Some(GrepHeaderField::Author),
            "Commit" => Some(GrepHeaderField::Committer),
            _ => None,
        };

        addf!(*sb, "{what}: ");
        if pp.fmt == CmitFmt::Fuller {
            sb.extend_from_slice(b"    ");
        }

        let id = [name, b" <", mail, b">"].concat();
        append_line_with_color(sb, pp.grep_opt(), &id, pp.color, GrepContext::Head, field);
        sb.push(b'\n');
    }

    match pp.fmt {
        CmitFmt::Medium => addf!(*sb, "Date:   {}\n", b(&show_ident_date(&ident, &pp.date_mode))),
        CmitFmt::Email | CmitFmt::Mboxrd => {
            addf!(*sb, "Date: {}\n", b(&show_ident_date(&ident, &date_mode(DateModeType::Rfc2822))));
        }
        CmitFmt::Fuller => addf!(*sb, "{what}Date: {}\n", b(&show_ident_date(&ident, &pp.date_mode))),
        _ => {}
    }
}

/// `is_blank_line()`: the line without the space at its end.
fn trim_line(line: &[u8]) -> &[u8] {
    &line[..line.iter().rposition(|&c| !isspace(c)).map_or(0, |i| i + 1)]
}

pub fn skip_blank_lines(mut msg: &[u8]) -> &[u8] {
    loop {
        let linelen = get_one_line(msg);
        if linelen == 0 || !trim_line(&msg[..linelen]).is_empty() {
            return msg;
        }
        msg = &msg[linelen..];
    }
}

fn add_merge_info(pp: &PrettyPrintContext<'_>, sb: &mut Vec<u8>, commit: CommitRef) {
    if pp.fmt == CmitFmt::Oneline || pp.fmt.is_mail() || list_iter(commit.parents()).nth(1).is_none() {
        return;
    }

    sb.extend_from_slice(b"Merge:");
    for parent in list_iter(commit.parents()) {
        let oid = &parent.object.oid;
        if pp.abbrev != 0 {
            addf!(*sb, " {}", repo_find_unique_abbrev(the_repository(), oid, pp.abbrev));
        } else {
            addf!(*sb, " {oid}");
        }
    }
    sb.push(b'\n');
}

fn replace_encoding_header(buf: &mut Vec<u8>, encoding: &[u8]) {
    // guess if there is an encoding header before a \n\n
    let mut start = 0;
    while !buf[start..].starts_with(b"encoding ") {
        let Some(eol) = buf[start..].iter().position(|&c| c == b'\n') else { return };
        start += eol + 1;
        if buf.get(start) == Some(&b'\n') {
            return;
        }
    }
    let Some(len) = buf[start..].iter().position(|&c| c == b'\n').map(|eol| eol + 1) else {
        return; // should not happen but be defensive
    };

    if is_encoding_utf8(Some(encoding)) {
        // we have re-coded to UTF-8; drop the header
        buf.drain(start..start + len);
    } else {
        // just replaces XXXX in 'encoding XXXX\n'
        buf.splice(start + b"encoding ".len()..start + len - 1, encoding.iter().copied());
    }
}

/// `repo_logmsg_reencode()`: the commit in the output encoding, up to its first
/// NUL, and the encoding that it has in the object database.
pub fn repo_logmsg_reencode(
    r: &'static Repository,
    commit: CommitRef,
    output_encoding: Option<&[u8]>,
) -> (Rc<Vec<u8>>, Option<Vec<u8>>) {
    let (mut msg, encoding) = logmsg_reencode(r, commit, output_encoding);
    let len = cstr(&msg).len();
    if len != msg.len() {
        msg = Rc::new(msg[..len].to_vec());
    }
    (msg, encoding)
}

/// The same with what may follow the first NUL if the message is not re-encoded.
fn logmsg_reencode(
    r: &'static Repository,
    commit: CommitRef,
    output_encoding: Option<&[u8]>,
) -> (Rc<Vec<u8>>, Option<Vec<u8>>) {
    let mut msg = commit.buffer(r);

    let encoding = find_commit_header(cstr(&msg), "encoding").map(<[u8]>::to_vec);
    let Some(output_encoding) = output_encoding.filter(|encoding| !encoding.is_empty()) else {
        return (msg, encoding);
    };
    let use_encoding = encoding.as_deref().unwrap_or(b"UTF-8");
    let out = if same_encoding(Some(use_encoding), Some(output_encoding)) {
        // No encoding work to be done. If we have no encoding header
        // at all, then there's nothing to do, and we can return the
        // message verbatim.
        if encoding.is_none() {
            return (msg, encoding);
        }

        // Otherwise, we still want to munge the encoding header in the
        // result, which will be done by modifying a copy of the buffer.
        Some(cstr(&msg).to_vec())
    } else {
        // There's actual encoding work to do. Do the reencoding, which
        // still leaves the header to be replaced in the next step.
        reencode_string(cstr(&msg), output_encoding, Some(use_encoding)).map(|out| cstr(&out).to_vec())
    };

    // If the re-encoding failed, we just return the commit message verbatim.
    if let Some(mut out) = out {
        replace_encoding_header(&mut out, output_encoding);
        msg = Rc::new(out);
    }
    (msg, encoding)
}

fn mail_map() -> &'static Mailmap {
    MAIL_MAP.with(|mail_map| {
        *mail_map.get_or_init(|| {
            let mut mail_map = Mailmap::default();
            mail_map.read(the_repository());
            Box::leak(Box::new(mail_map))
        })
    })
}

/// Returns the length of the placeholder, 0 if it is unknown.
fn format_person_part(sb: &mut Vec<u8>, part: u8, msg: &[u8], dmode: &DateMode) -> usize {
    // currently all placeholders have same length
    const PLACEHOLDER_LEN: usize = 2;

    // reading from either a bogus commit, or a reflog entry with
    // %gn, %ge, etc.; 'sb' cannot be updated, but we still need
    // to compute a valid return value.
    let skip = if b"netdDri".contains(&part) { PLACEHOLDER_LEN } else { 0 };

    let Some(s) = split_ident_line(msg) else { return skip };
    let (mut name, mut mail) = (s.name, s.mail);
    if matches!(part, b'N' | b'E' | b'L') {
        // mailmap lookup
        mail_map().map_user(&mut mail, &mut name);
    }
    match part {
        b'n' | b'N' => sb.extend_from_slice(name),
        b'e' | b'E' => sb.extend_from_slice(mail),
        b'l' | b'L' => sb.extend(mail.iter().take_while(|&&c| c != b'@')), // local-part
        _ => {
            let Some((date, _)) = s.date else { return skip };
            let date = match part {
                b't' => date.to_vec(), // date, UNIX timestamp
                b'd' => show_ident_date(&s, dmode),
                b'D' => show_ident_date(&s, &date_mode(DateModeType::Rfc2822)),
                b'r' => show_ident_date(&s, &date_mode(DateModeType::Relative)),
                b'i' => show_ident_date(&s, &date_mode(DateModeType::Iso8601)),
                b'I' => show_ident_date(&s, &date_mode(DateModeType::Iso8601Strict)),
                b'h' => show_ident_date(&s, &date_mode(DateModeType::Human)),
                b's' => show_ident_date(&s, &date_mode(DateModeType::Short)),
                _ => return skip,
            };
            sb.extend_from_slice(&date);
        }
    }
    PLACEHOLDER_LEN
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FlushType {
    None,
    Right,
    Left,
    LeftAndSteal,
    Both,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TruncType {
    None,
    Left,
    Middle,
    Right,
}

struct FormatCommitContext<'a> {
    repository: &'static Repository,
    commit: CommitRef,
    pretty_ctx: &'a PrettyPrintContext<'a>,
    commit_header_parsed: bool,
    commit_message_parsed: bool,
    signature_check: SignatureCheck,
    flush_type: FlushType,
    truncate: TruncType,
    message: Rc<Vec<u8>>,
    commit_encoding: Option<Vec<u8>>,
    width: usize,
    indent1: usize,
    indent2: usize,
    auto_color: GitColorbool,
    padding: i32,

    // These offsets are relative to the start of the commit message.
    author: std::ops::Range<usize>,
    committer: std::ops::Range<usize>,
    message_off: usize,
    subject_off: usize,
    body_off: usize,

    // The following ones are relative to the result buffer.
    wrap_start: usize,
}

fn istitlechar(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'.' || c == b'_'
}

/// `format_sanitized_subject()`: makes the subject of a commit message suitable
/// for a filename.
pub fn format_sanitized_subject(sb: &mut Vec<u8>, msg: &[u8]) {
    let start_len = sb.len();
    let mut space = 2;
    let mut i = 0;
    while i < msg.len() {
        if istitlechar(msg[i]) {
            if space == 1 {
                sb.push(b'-');
            }
            space = 0;
            sb.push(msg[i]);
            if msg[i] == b'.' {
                while msg.get(i + 1) == Some(&b'.') {
                    i += 1;
                }
            }
        } else {
            space |= 1;
        }
        i += 1;
    }

    // trim any trailing '.' or '-' characters
    while sb.len() > start_len && matches!(sb.last(), Some(b'.' | b'-')) {
        sb.pop();
    }
}

/// `format_subject()`: adds the first paragraph, with its lines joined by the
/// separator. Returns the rest of the message.
pub fn format_subject<'a>(mut sb: Option<&mut Vec<u8>>, mut msg: &'a [u8], line_separator: &[u8]) -> &'a [u8] {
    let mut first = true;
    loop {
        let (line, rest) = msg.split_at(get_one_line(msg));
        msg = rest;
        let line = trim_line(line);
        if line.is_empty() {
            return msg;
        }

        let Some(sb) = &mut sb else { continue };
        if !first {
            sb.extend_from_slice(line_separator);
        }
        sb.extend_from_slice(line);
        first = false;
    }
}

fn wrap(sb: &mut Vec<u8>, pos: usize, width: usize, indent1: usize, indent2: usize) {
    let text = sb.split_off(pos);
    add_wrapped_text(sb, cstr(&text), indent1 as i32, indent2 as i32, width as i32);
}

fn format_reflog_person(sb: &mut Vec<u8>, part: u8, log: Option<&ReflogWalkInfo>, dmode: &DateMode) -> usize {
    match log.and_then(ReflogWalkInfo::ident) {
        Some(ident) => format_person_part(sb, part, ident, dmode),
        None => 2,
    }
}

/// Returns the length of the placeholder, 0 if it is not one.
fn parse_color(sb: &mut Vec<u8>, placeholder: &[u8], c: &FormatCommitContext<'_>) -> usize {
    let color = c.pretty_ctx.color;
    if placeholder.get(1) == Some(&b'(') {
        let Some(end) = placeholder.iter().position(|&c| c == b')') else { return 0 };
        let consumed = end + 1;
        let mut begin = &placeholder[2..end];

        // The option may end after the first parenthesis only if there is none.
        if let Some(rest) = begin.strip_prefix(b"auto,") {
            if !want_color(color) {
                return consumed;
            }
            begin = rest;
        } else if let Some(rest) = begin.strip_prefix(b"always,") {
            // nothing to do; we do not respect want_color at all
            begin = rest;
        } else if !want_color(color) {
            // the default is the same as "auto"
            return consumed;
        }

        let Some(color) = color_parse(begin) else { die!("unable to parse --pretty format") };
        sb.extend_from_slice(&color);
        return consumed;
    }

    // We handle things like "%C(red)" above; for historical reasons, there
    // are a few colors that can be specified without parentheses (and
    // they cannot support things like "auto" or "always" at all).
    let basic: [(&[u8], &[u8]); 4] =
        [(b"red", GIT_COLOR_RED), (b"green", GIT_COLOR_GREEN), (b"blue", GIT_COLOR_BLUE), (b"reset", GIT_COLOR_RESET)];
    let Some((name, basic_color)) = basic.iter().find(|(name, _)| placeholder[1..].starts_with(name)) else {
        return 0;
    };
    if want_color(color) {
        sb.extend_from_slice(basic_color);
    }
    1 + name.len()
}

/// Returns the length of the placeholder, 0 if it is not one.
fn parse_padding_placeholder(placeholder: &[u8], c: &mut FormatCommitContext<'_>) -> usize {
    let (flush_type, mut pos) = match placeholder {
        [b'<', ..] => (FlushType::Right, 1),
        [b'>', b'<', ..] => (FlushType::Both, 2),
        [b'>', b'>', ..] => (FlushType::LeftAndSteal, 2),
        [b'>', ..] => (FlushType::Left, 1),
        _ => return 0,
    };

    // the next value means "wide enough to that column"
    let to_column = placeholder.get(pos) == Some(&b'|');
    if to_column {
        pos += 1;
    }

    if placeholder.get(pos) != Some(&b'(') {
        return 0;
    }
    let start = pos + 1;
    let Some(mut end) = placeholder[start..].iter().position(|c| b",)".contains(c)).map(|len| start + len) else {
        return 0;
    };
    if end == start {
        return 0;
    }
    let (width, used) = strtol(&placeholder[start..]);
    let mut width = width as i32;

    // We need to limit the amount of padding, or otherwise this
    // would allow the user to pad the buffer by arbitrarily many
    // bytes and thus cause resource exhaustion.
    if !(-FORMATTING_LIMIT..=FORMATTING_LIMIT).contains(&width) {
        return 0;
    }

    if used == 0 || width == 0 {
        return 0;
    }
    if width < 0 {
        if to_column {
            width += term_columns();
        }
        if width < 0 {
            return 0;
        }
    }
    c.padding = if to_column { -width } else { width };
    c.flush_type = flush_type;

    c.truncate = TruncType::None;
    if placeholder[end] == b',' {
        let start = end + 1;
        let Some(len) = placeholder[start..].iter().position(|&c| c == b')').filter(|&len| len > 0) else {
            return 0;
        };
        end = start + len;
        c.truncate = match &placeholder[start..end] {
            b"trunc" => TruncType::Right,
            b"ltrunc" => TruncType::Left,
            b"mtrunc" => TruncType::Middle,
            _ => return 0,
        };
    }
    end + 1
}

/// `match_placeholder_arg_value()`: skips the argument `candidate`. The inner
/// value is `None` without a `=`.
fn match_placeholder_arg_value<'a>(arg: &mut &'a [u8], candidate: &str) -> Option<Option<&'a [u8]>> {
    let mut p = arg.strip_prefix(candidate.as_bytes())?;
    let mut value = None;
    if let Some(text) = p.strip_prefix(b"=") {
        let len = text.iter().position(|c| b",)".contains(c)).unwrap_or(text.len());
        value = Some(&text[..len]);
        p = &text[len..];
    }
    match p.first() {
        Some(b',') => *arg = &p[1..],
        Some(b')') => *arg = p,
        _ => return None,
    }
    Some(value)
}

fn match_placeholder_bool_arg(arg: &mut &[u8], candidate: &str) -> Option<bool> {
    let mut end = *arg;
    let val = match match_placeholder_arg_value(&mut end, candidate)? {
        None => true,
        Some(value) => git_parse_maybe_bool(Some(value))?,
    };
    *arg = end;
    Some(val)
}

fn expand_string_arg(argval: &[u8]) -> Vec<u8> {
    let mut sb = Vec::new();
    let mut format = argval;
    while expand_step(&mut sb, &mut format) {
        if let Some(rest) = format.strip_prefix(b"%") {
            sb.push(b'%');
            format = rest;
            continue;
        }
        match expand_literal(&mut sb, format) {
            0 => sb.push(b'%'),
            len => format = &format[len..],
        }
    }
    sb
}

/// Options for `%(trailers)`, together with the keys that its filter accepts.
#[derive(Default)]
pub struct TrailerFormat {
    pub opts: ProcessTrailerOptions<'static>,
    keys: Vec<Vec<u8>>,
}

impl TrailerFormat {
    /// `format_set_trailers_options()`: parses options up to `)`. The error is the
    /// invalid argument, if there is one.
    pub fn parse_options(&mut self, arg: &mut &[u8]) -> Result<(), Option<Vec<u8>>> {
        while !arg.starts_with(b")") {
            if let Some(argval) = match_placeholder_arg_value(arg, "key") {
                let argval = argval.ok_or(None)?;
                self.keys.push(argval.strip_suffix(b":").unwrap_or(argval).to_vec());
                self.opts.only_trailers = true;
            } else if let Some(argval) = match_placeholder_arg_value(arg, "separator") {
                self.opts.separator = Some(expand_string_arg(argval.unwrap_or_default()));
            } else if let Some(argval) = match_placeholder_arg_value(arg, "key_value_separator") {
                self.opts.key_value_separator = Some(expand_string_arg(argval.unwrap_or_default()));
            } else if let Some(val) = match_placeholder_bool_arg(arg, "only") {
                self.opts.only_trailers = val;
            } else if let Some(val) = match_placeholder_bool_arg(arg, "unfold") {
                self.opts.unfold = val;
            } else if let Some(val) = match_placeholder_bool_arg(arg, "keyonly") {
                self.opts.key_only = val;
            } else if let Some(val) = match_placeholder_bool_arg(arg, "valueonly") {
                self.opts.value_only = val;
            } else {
                let len = arg.iter().position(|c| b",)".contains(c)).unwrap_or(arg.len());
                return Err(Some(arg[..len].to_vec()));
            }
        }
        Ok(())
    }

    /// `format_trailers_from_commit()`
    pub fn format(&self, msg: &[u8], out: &mut Vec<u8>) {
        let filter = |key: &[u8]| self.keys.iter().any(|item| item.eq_ignore_ascii_case(key));
        let opts = ProcessTrailerOptions {
            filter: if self.keys.is_empty() { None } else { Some(&filter) },
            separator: self.opts.separator.clone(),
            key_value_separator: self.opts.key_value_separator.clone(),
            ..self.opts
        };
        format_trailers_from_commit(&opts, msg, out);
    }
}

/// Returns the rest after the arguments, or `start` if one is invalid.
fn parse_describe_args<'a>(start: &'a [u8], args: &mut Vec<Vec<u8>>) -> &'a [u8] {
    let mut arg = start;
    loop {
        if let Some(val) = match_placeholder_bool_arg(&mut arg, "tags") {
            args.push(if val { b"--tags".to_vec() } else { b"--no-tags".to_vec() });
        } else if let Some(val) = match_placeholder_arg_value(&mut arg, "abbrev") {
            let val = val.unwrap_or_default();
            if val.is_empty() || strtol(val).1 != val.len() {
                return start;
            }
            args.push([b"--abbrev=", val].concat());
        } else if let Some((name, val)) = ["exclude", "match"]
            .iter()
            .find_map(|name| match_placeholder_arg_value(&mut arg, name).map(|val| (name, val.unwrap_or_default())))
        {
            if val.is_empty() {
                return start;
            }
            args.push([b"--", name.as_bytes(), b"=", val].concat());
        } else {
            return arg;
        }
    }
}

fn parse_decoration_options(arg: &mut &[u8], opts: &mut DecorationOptions) {
    loop {
        let (slot, val) = if let Some(val) = match_placeholder_arg_value(arg, "prefix") {
            (&mut opts.prefix, val)
        } else if let Some(val) = match_placeholder_arg_value(arg, "suffix") {
            (&mut opts.suffix, val)
        } else if let Some(val) = match_placeholder_arg_value(arg, "separator") {
            (&mut opts.separator, val)
        } else if let Some(val) = match_placeholder_arg_value(arg, "pointer") {
            (&mut opts.pointer, val)
        } else if let Some(val) = match_placeholder_arg_value(arg, "tag") {
            (&mut opts.tag, val)
        } else {
            return;
        };
        *slot = Some(expand_string_arg(val.unwrap_or_default()));
    }
}

impl FormatCommitContext<'_> {
    fn parse_commit_header(&mut self) {
        let msg = self.message.clone();
        let mut i = 0;
        // A NUL ends a line, but not the header: the loop of upstream steps over it.
        while i < msg.len() && msg[i] != 0 {
            let eol = msg[i..].iter().position(|&c| c == b'\n' || c == 0).map_or(msg.len(), |len| i + len);
            let line = &msg[i..eol];
            if line.is_empty() {
                break;
            } else if line.starts_with(b"author ") {
                self.author = i + b"author ".len()..eol;
            } else if line.starts_with(b"committer ") {
                self.committer = i + b"committer ".len()..eol;
            }
            i = eol + 1;
        }
        self.message_off = i.min(msg.len());
        let end = self.message_off + cstr(&msg[self.message_off..]).len();
        if end != msg.len() {
            self.message = Rc::new(msg[..end].to_vec());
        }
        self.commit_header_parsed = true;
    }

    fn parse_commit_message(&mut self) {
        let message = &self.message[self.message_off..];
        let len = self.message.len();

        let msg = skip_blank_lines(message);
        self.subject_off = len - msg.len();

        let msg = skip_blank_lines(format_subject(None, msg, b""));
        self.body_off = len - msg.len();

        self.commit_message_parsed = true;
    }

    fn rewrap_message_tail(&mut self, sb: &mut Vec<u8>, new_width: usize, new_indent1: usize, new_indent2: usize) {
        if (self.width, self.indent1, self.indent2) == (new_width, new_indent1, new_indent2) {
            return;
        }
        if self.wrap_start < sb.len() {
            wrap(sb, self.wrap_start, self.width, self.indent1, self.indent2);
        }
        self.wrap_start = sb.len();
        self.width = new_width;
        self.indent1 = new_indent1;
        self.indent2 = new_indent2;
    }

    fn abbrev(&self, oid: &crate::hash::ObjectId) -> String {
        repo_find_unique_abbrev(the_repository(), oid, self.pretty_ctx.abbrev)
    }

    fn format_wrap(&mut self, sb: &mut Vec<u8>, placeholder: &[u8]) -> usize {
        if placeholder.get(1) != Some(&b'(') {
            return 0;
        }
        let Some(end) = placeholder.iter().position(|&c| c == b')') else { return 0 };
        let mut values = [0; 3];
        if end > 2 {
            let mut next = &placeholder[2..];
            for (i, value) in values.iter_mut().enumerate() {
                if i > 0 {
                    let Some(rest) = next.strip_prefix(b",") else { break };
                    next = rest;
                }
                let (val, used) = strtoumax(next);
                *value = val;
                next = &next[used..];
            }
            if !next.starts_with(b")") {
                return 0;
            }
        }

        // We need to limit the format here as it allows the
        // user to prepend arbitrarily many bytes to the buffer
        // when rewrapping.
        if values.iter().any(|&value| value > FORMATTING_LIMIT as u64) {
            return 0;
        }
        let [width, indent1, indent2] = values.map(|value| value as usize);
        self.rewrap_message_tail(sb, width, indent1, indent2);
        end + 1
    }

    fn format_describe(&self, sb: &mut Vec<u8>, placeholder: &[u8], mut arg: &[u8]) -> usize {
        if let Some(max_invocations) = self.pretty_ctx.describe_max_invocations {
            if max_invocations.get() == 0 {
                return 0;
            }
            max_invocations.set(max_invocations.get() - 1);
        }

        let mut cmd = ChildProcess::new();
        cmd.git_cmd = true;
        cmd.args.push(b"describe".to_vec());

        if let Some(rest) = arg.strip_prefix(b":") {
            arg = parse_describe_args(rest, &mut cmd.args);
        }
        if !arg.starts_with(b")") {
            return 0;
        }

        cmd.args.push(self.commit.object.oid.to_string().into_bytes());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        pipe_command(&mut cmd, None, Some((&mut out, 0)), Some((&mut err, 0)));
        rtrim(&mut out);
        sb.extend_from_slice(&out);
        placeholder.len() - arg.len() + 1
    }

    fn format_signature(&mut self, sb: &mut Vec<u8>, kind: Option<&u8>) -> usize {
        if self.signature_check.result == 0 {
            check_commit_signature(self.commit, &mut self.signature_check);
        }
        let sigc = &self.signature_check;
        let text = match kind {
            Some(b'G') => &sigc.output,
            Some(b'?') => {
                match sigc.result {
                    b'G' if matches!(sigc.trust_level, TrustLevel::Undefined | TrustLevel::Never) => sb.push(b'U'),
                    b'G' | b'B' | b'E' | b'N' | b'X' | b'Y' | b'R' => sb.push(sigc.result),
                    _ => {}
                }
                &None
            }
            Some(b'S') => &sigc.signer,
            Some(b'K') => &sigc.key,
            Some(b'F') => &sigc.fingerprint,
            Some(b'P') => &sigc.primary_key_fingerprint,
            Some(b'T') => {
                sb.extend_from_slice(sigc.trust_level.name().as_bytes());
                &None
            }
            _ => return 0,
        };
        sb.extend_from_slice(text.as_deref().unwrap_or_default());
        2
    }

    /// `format_commit_one()`: adds the text for a placeholder, in UTF-8. Returns
    /// the length of the placeholder, 0 if it is unknown.
    fn format_one(&mut self, sb: &mut Vec<u8>, placeholder: &[u8]) -> usize {
        let commit = self.commit;
        let pretty_ctx = self.pretty_ctx;

        // these are independent of the commit
        let res = expand_literal(sb, placeholder);
        if res != 0 {
            return res;
        }

        let first = placeholder.first().copied().unwrap_or(0);
        match first {
            b'C' => {
                if placeholder[1..].starts_with(b"(auto)") {
                    self.auto_color = pretty_ctx.color;
                    if want_color(self.auto_color) && !sb.is_empty() {
                        sb.extend_from_slice(GIT_COLOR_RESET);
                    }
                    return 7; // consumed 7 bytes, "C(auto)"
                }
                let ret = parse_color(sb, placeholder, self);
                if ret != 0 {
                    self.auto_color = GitColorbool::Never;
                }
                // Otherwise, we decided to treat %C<unknown>
                // as a literal string, and the previous
                // %C(auto) is still valid.
                return ret;
            }
            b'w' => return self.format_wrap(sb, placeholder),
            b'<' | b'>' => return parse_padding_placeholder(placeholder, self),
            _ => {}
        }

        if let Some(arg) = placeholder.strip_prefix(b"(describe") {
            return self.format_describe(sb, placeholder, arg);
        }

        // these depend on the commit
        if !commit.object.parsed() {
            the_repository().parse_object(&commit.object.oid);
        }

        if placeholder.starts_with(b"(count)") {
            let Some(rev) = pretty_ctx.rev else { die!("{} is not supported by this command", "%(count)") };
            addf!(*sb, "{:0width$}", rev.nr, width = decimal_width(rev.total as u64));
            return 7;
        }

        if placeholder.starts_with(b"(total)") {
            let Some(rev) = pretty_ctx.rev else { die!("{} is not supported by this command", "%(total)") };
            addf!(*sb, "{}", rev.total);
            return 7;
        }

        match first {
            b'H' | b'h' => {
                // commit hash
                sb.extend_from_slice(diff_get_color(self.auto_color, ColorDiff::Commit));
                if first == b'H' {
                    addf!(*sb, "{}", commit.object.oid);
                } else {
                    addf!(*sb, "{}", self.abbrev(&commit.object.oid));
                }
                sb.extend_from_slice(diff_get_color(self.auto_color, ColorDiff::Reset));
                return 1;
            }
            b'T' | b't' => {
                // tree hash
                let Some(oid) = commit.tree_oid(the_repository()) else {
                    die!("unable to read tree of commit {}", commit.object.oid)
                };
                if first == b'T' {
                    addf!(*sb, "{oid}");
                } else {
                    addf!(*sb, "{}", self.abbrev(&oid));
                }
                return 1;
            }
            b'P' | b'p' => {
                // parent hashes
                for (i, p) in list_iter(commit.parents()).enumerate() {
                    if i > 0 {
                        sb.push(b' ');
                    }
                    if first == b'P' {
                        addf!(*sb, "{}", p.object.oid);
                    } else {
                        addf!(*sb, "{}", self.abbrev(&p.object.oid));
                    }
                }
                return 1;
            }
            b'm' => {
                // left/right/bottom
                sb.extend_from_slice(get_revision_mark(None, commit).as_bytes());
                return 1;
            }
            b'd' => {
                format_decorations(sb, commit, self.auto_color, &DecorationOptions::default());
                return 1;
            }
            b'D' => {
                let opts = DecorationOptions {
                    prefix: Some(Vec::new()),
                    suffix: Some(Vec::new()),
                    ..DecorationOptions::default()
                };
                format_decorations(sb, commit, self.auto_color, &opts);
                return 1;
            }
            b'S' => {
                // tag/branch like --source
                let sources = pretty_ctx.rev.and_then(|rev| rev.sources.as_ref());
                let Some(name) = sources.and_then(|sources| sources.peek(commit)?.as_ref()) else { return 0 };
                sb.extend_from_slice(name);
                return 1;
            }
            b'g' => {
                // reflog info
                let info = pretty_ctx.reflog_info;
                let kind = placeholder.get(1).copied().unwrap_or(0);
                match kind {
                    b'd' | b'D' => {
                        // reflog selector
                        if let Some(info) = info {
                            info.selector(sb, &pretty_ctx.date_mode, pretty_ctx.date_mode_explicit, kind == b'd');
                        }
                        return 2;
                    }
                    b's' => {
                        // reflog message
                        if let Some(info) = info {
                            info.message(sb);
                        }
                        return 2;
                    }
                    b'n' | b'N' | b'e' | b'E' => {
                        return format_reflog_person(sb, kind, info, &pretty_ctx.date_mode);
                    }
                    _ => return 0, // unknown %g placeholder
                }
            }
            b'N' => {
                let Some(notes) = &pretty_ctx.notes_message else { return 0 };
                sb.extend_from_slice(cstr(notes));
                return 1;
            }
            b'G' => return self.format_signature(sb, placeholder.get(1)),
            _ => {}
        }

        if let Some(mut arg) = placeholder.strip_prefix(b"(decorate") {
            let mut opts = DecorationOptions::default();
            if let Some(rest) = arg.strip_prefix(b":") {
                arg = rest;
                parse_decoration_options(&mut arg, &mut opts);
            }
            if !arg.starts_with(b")") {
                return 0;
            }
            format_decorations(sb, commit, self.auto_color, &opts);
            return placeholder.len() - arg.len() + 1;
        }

        // For the rest we have to parse the commit header.
        if !self.commit_header_parsed {
            (self.message, self.commit_encoding) = logmsg_reencode(self.repository, commit, Some(b"UTF-8"));
            self.parse_commit_header();
        }

        let person = placeholder.get(1).copied().unwrap_or(0);
        match first {
            // author ...
            b'a' => {
                return format_person_part(sb, person, &self.message[self.author.clone()], &pretty_ctx.date_mode);
            }
            // committer ...
            b'c' => {
                return format_person_part(sb, person, &self.message[self.committer.clone()], &pretty_ctx.date_mode);
            }
            b'e' => {
                // encoding
                sb.extend_from_slice(self.commit_encoding.as_deref().unwrap_or_default());
                return 1;
            }
            b'B' => {
                // raw body
                // message_off is always left at the initial newline
                sb.extend_from_slice(self.message.get(self.message_off + 1..).unwrap_or_default());
                return 1;
            }
            _ => {}
        }

        // Now we need to parse the commit message.
        if !self.commit_message_parsed {
            self.parse_commit_message();
        }
        let subject = &self.message[self.subject_off..];

        match first {
            b's' => {
                format_subject(Some(sb), subject, b" ");
                return 1;
            }
            b'f' => {
                // sanitized subject
                format_sanitized_subject(sb, subject.split(|&c| c == b'\n').next().unwrap_or_default());
                return 1;
            }
            b'b' => {
                // body
                sb.extend_from_slice(&self.message[self.body_off..]);
                return 1;
            }
            _ => {}
        }

        if let Some(mut arg) = placeholder.strip_prefix(b"(trailers") {
            let mut format = TrailerFormat::default();
            format.opts.no_divider = true;

            if let Some(rest) = arg.strip_prefix(b":") {
                arg = rest;
                if format.parse_options(&mut arg).is_err() {
                    return 0;
                }
            }
            if !arg.starts_with(b")") {
                return 0;
            }
            format.format(subject, sb);
            return placeholder.len() - arg.len() + 1;
        }

        0 // unknown placeholder
    }

    fn format_and_pad(&mut self, sb: &mut Vec<u8>, mut placeholder: &[u8]) -> usize {
        let mut local_sb = Vec::new();
        let mut total_consumed = 0;
        let mut padding = self.padding;

        if padding < 0 {
            let text = cstr(sb);
            let start = text.iter().rposition(|&c| c == b'\n').unwrap_or(0);
            let occupied = utf8_strnwidth(&text[start..], true) + self.pretty_ctx.graph_width as i32;
            padding = -padding - occupied;
        }
        loop {
            let modifier = placeholder.starts_with(b"C");
            let consumed = self.format_one(&mut local_sb, placeholder);
            total_consumed += consumed;

            if !modifier {
                break;
            }

            let Some(rest) = placeholder[consumed..].strip_prefix(b"%") else { break };
            placeholder = rest;
            total_consumed += 1;
        }
        let len = utf8_strnwidth(&local_sb, true);

        if self.flush_type == FlushType::LeftAndSteal {
            // The length to keep
            let mut keep = sb.len();
            while len > padding && keep > 1 {
                if sb[keep - 1] == b' ' {
                    keep -= 1;
                    padding += 1;
                    continue;
                }
                // check for trailing ansi sequences
                if sb[keep - 1] != b'm' {
                    break;
                }
                let mut p = keep - 2;
                while p > 0 && keep - 1 - p < 10 && sb[p] != 0o33 {
                    p -= 1;
                }
                if sb[p] != 0o33 || keep - p != display_mode_esc_sequence_len(&sb[p..]) {
                    break;
                }
                // got a good ansi sequence, put it back to
                // local_sb as we're cutting sb
                local_sb.splice(0..0, sb[p..keep].iter().copied());
                keep = p;
            }
            sb.truncate(keep);
            self.flush_type = FlushType::Left;
        }

        if len > padding {
            let pos = match self.truncate {
                TruncType::Left => Some(0),
                TruncType::Middle => Some(padding / 2 - 1),
                TruncType::Right => Some(padding - 2),
                TruncType::None => None,
            };
            if let Some(pos) = pos {
                utf8_replace(&mut local_sb, pos, len - (padding - 2), Some(b".."));
            }
            sb.extend_from_slice(&local_sb);
        } else {
            let total = (padding - len) as usize;
            let before = match self.flush_type {
                FlushType::Left => total,
                FlushType::Both => total / 2,
                _ => 0,
            };
            sb.resize(sb.len() + before, b' ');
            sb.extend_from_slice(&local_sb);
            sb.resize(sb.len() + total - before, b' ');
        }
        self.flush_type = FlushType::None;
        total_consumed
    }

    /// `format_commit_item()`: `sb` is in UTF-8.
    fn format_item(&mut self, sb: &mut Vec<u8>, placeholder: &[u8]) -> usize {
        // `-` deletes line feeds before empty strings, `+` and ` ` add a character
        // before non-empty ones.
        let magic = placeholder.first().copied().filter(|c| b"-+ ".contains(c));
        let item = if magic.is_some() { &placeholder[1..] } else { placeholder };
        if magic.is_some() && item.starts_with(b"w") {
            // `%+w()` cannot ever expand to a non-empty string,
            // and it potentially changes the layout of preceding
            // contents. We're thus not able to handle the magic in
            // this combination and refuse the pattern.
            return 0;
        }

        let orig_len = sb.len();
        let consumed =
            if self.flush_type == FlushType::None { self.format_one(sb, item) } else { self.format_and_pad(sb, item) };
        let Some(magic) = magic else { return consumed };

        if orig_len == sb.len() {
            if magic == b'-' {
                while sb.last() == Some(&b'\n') {
                    sb.pop();
                }
            }
        } else if magic != b'-' {
            // %>>() may have removed text.
            sb.insert(orig_len.min(sb.len()), if magic == b'+' { b'\n' } else { b' ' });
        }
        consumed + 1
    }
}

/// `struct userformat_want`
#[derive(Clone, Copy, Debug, Default)]
pub struct UserformatWant {
    pub notes: bool,
    pub source: bool,
    pub decorate: bool,
}

/// `userformat_find_requirements()`: what must be loaded for the format, by
/// default the one of the user.
pub fn userformat_find_requirements(fmt: Option<&[u8]>, w: &mut UserformatWant) {
    let user_format = USER_FORMAT.with_borrow(Rc::clone);
    let mut fmt = fmt.unwrap_or(&user_format);
    while let Some(percent) = fmt.iter().position(|&c| c == b'%') {
        fmt = &fmt[percent + 1..];
        if let Some(rest) = fmt.strip_prefix(b"%") {
            fmt = rest;
            continue;
        }

        if matches!(fmt.first(), Some(b'+' | b'-' | b' ')) {
            fmt = &fmt[1..];
        }

        match fmt.first() {
            Some(b'N') => w.notes = true,
            Some(b'S') => w.source = true,
            Some(b'd' | b'D') => w.decorate = true,
            Some(b'(') if fmt[1..].starts_with(b"decorate") => w.decorate = true,
            _ => {}
        }
    }
}

/// `repo_format_commit_message()`: adds the expanded format to `sb`.
pub fn repo_format_commit_message(
    r: &'static Repository,
    commit: CommitRef,
    mut format: &[u8],
    sb: &mut Vec<u8>,
    pretty_ctx: &PrettyPrintContext<'_>,
) {
    let mut context = FormatCommitContext {
        repository: r,
        commit,
        pretty_ctx,
        commit_header_parsed: false,
        commit_message_parsed: false,
        signature_check: SignatureCheck::default(),
        flush_type: FlushType::None,
        truncate: TruncType::None,
        message: Rc::default(),
        commit_encoding: None,
        width: 0,
        indent1: 0,
        indent2: 0,
        auto_color: GitColorbool::Never,
        padding: 0,
        author: 0..0,
        committer: 0..0,
        message_off: 0,
        subject_off: 0,
        body_off: 0,
        wrap_start: sb.len(),
    };

    while expand_step(sb, &mut format) {
        if let Some(rest) = format.strip_prefix(b"%") {
            sb.push(b'%');
            format = rest;
            continue;
        }
        match context.format_item(sb, format) {
            0 => sb.push(b'%'),
            len => format = &format[len..],
        }
    }
    context.rewrap_message_tail(sb, 0, 0, 0);

    // Convert output to an actual output encoding; note that
    // format_item() will always use UTF-8, so we don't
    // have to bother if that's what the output wants.
    let output_enc = pretty_ctx.output_encoding.as_ref().or(context.commit_encoding.as_ref());
    if let Some(output_enc) = output_enc.filter(|enc| !same_encoding(Some(b"UTF-8"), Some(enc)))
        && let Some(out) = reencode_string(sb, output_enc, Some(b"UTF-8"))
    {
        *sb = out;
    }
}

fn pp_header(pp: &mut PrettyPrintContext<'_>, encoding: &[u8], commit: CommitRef, msg: &mut &[u8], sb: &mut Vec<u8>) {
    let mut parents_shown = false;

    loop {
        let (line, rest) = msg.split_at(get_one_line(msg));
        *msg = rest;

        if line.len() <= 1 {
            // End of header
            return;
        }

        if pp.fmt == CmitFmt::Raw {
            sb.extend_from_slice(line);
            continue;
        }

        if line.starts_with(b"parent ") {
            if line.len() != the_repository().hash_algo().hexsz() + 8 {
                die!("bad parent line in commit");
            }
            continue;
        }

        if !parents_shown {
            add_merge_info(pp, sb, commit);
            parents_shown = true;
        }

        // MEDIUM == DEFAULT shows only author with dates.
        // FULL shows both authors but not dates.
        // FULLER shows both authors and dates.
        if let Some(name) = line.strip_prefix(b"author ") {
            pp_user_info(pp, "Author", sb, name, encoding);
        }
        if let Some(name) = line.strip_prefix(b"committer ")
            && matches!(pp.fmt, CmitFmt::Full | CmitFmt::Fuller)
        {
            pp_user_info(pp, "Commit", sb, name, encoding);
        }
    }
}

/// `pp_email_subject()`: adds the subject as a header, and everything that
/// belongs before the body. `need_8bit_cte` is negative for "never".
pub fn pp_email_subject(
    pp: &mut PrettyPrintContext<'_>,
    msg: &mut &[u8],
    sb: &mut Vec<u8>,
    encoding: &[u8],
    mut need_8bit_cte: i32,
) {
    const MAX_LENGTH: i32 = 78; // per rfc2047

    let mut title = Vec::new();
    *msg = format_subject(Some(&mut title), msg, if pp.preserve_subject { b"\n" } else { b" " });

    output_email_subject(sb, pp.rev);
    if pp.encode_email_headers && needs_rfc2047_encoding(&title) {
        add_rfc2047(sb, &title, encoding, Rfc2047Type::Subject);
    } else {
        let indent = -(last_line_length(sb) as i32);
        add_wrapped_bytes(sb, &title, indent, 1, MAX_LENGTH);
    }
    sb.push(b'\n');

    if need_8bit_cte == 0 && pp.in_body_headers.iter().any(|header| has_non_ascii(header)) {
        need_8bit_cte = 1;
    }

    if need_8bit_cte > 0 {
        addf!(
            *sb,
            "MIME-Version: 1.0\nContent-Type: text/plain; charset={}\nContent-Transfer-Encoding: 8bit\n",
            b(encoding)
        );
    }
    if let Some(after_subject) = &pp.after_subject {
        sb.extend_from_slice(after_subject);
    }

    sb.push(b'\n');

    if !pp.in_body_headers.is_empty() {
        for header in pp.in_body_headers.drain(..) {
            sb.extend_from_slice(&header);
        }
        sb.push(b'\n');
    }
}

fn pp_utf8_width(mut text: &[u8]) -> Option<i32> {
    let mut width = 0;
    while !text.is_empty() {
        width += utf8_width(&mut text).filter(|&n| n >= 0)?;
    }
    Some(width)
}

fn add_tabexpand(sb: &mut Vec<u8>, opt: Option<&GrepParams>, color: GitColorbool, tabwidth: i32, mut line: &[u8]) {
    while let Some(tab) = line.iter().position(|&c| c == b'\t') {
        // If it wasn't well-formed utf8, or it
        // had characters with badly defined
        // width (control characters etc), just
        // give up on trying to align things.
        let Some(width) = pp_utf8_width(&line[..tab]) else { break };

        // Output the data ..
        append_line_with_color(sb, opt, &line[..tab], color, GrepContext::Body, None);

        // .. and the de-tabified tab
        sb.resize(sb.len() + (tabwidth - width % tabwidth) as usize, b' ');

        // Skip over the printed part ..
        line = &line[tab + 1..];
    }

    // Print out everything after the last tab without
    // worrying about width - there's nothing more to
    // align.
    append_line_with_color(sb, opt, line, color, GrepContext::Body, None);
}

fn is_mboxrd_from(line: &[u8]) -> bool {
    // a line matching /^From $/ here would only have len == 4
    // at this point because is_empty_line would've trimmed all
    // trailing space
    line.len() > 4 && line[line.iter().take_while(|&&c| c == b'>').count()..].starts_with(b"From ")
}

/// `pp_remainder()`: adds the body of the message.
pub fn pp_remainder(pp: &PrettyPrintContext<'_>, msg: &mut &[u8], sb: &mut Vec<u8>, indent: usize) {
    let mut first = true;

    loop {
        let (line, rest) = msg.split_at(get_one_line(msg));
        *msg = rest;

        if line.is_empty() {
            break;
        }

        let line = trim_line(line);
        if line.is_empty() {
            if first {
                continue;
            }
            if pp.fmt == CmitFmt::Short {
                break;
            }
        }
        first = false;

        sb.resize(sb.len() + indent, b' ');
        if pp.expand_tabs_in_log != 0 {
            add_tabexpand(sb, pp.grep_opt(), pp.color, pp.expand_tabs_in_log, line);
        } else {
            if indent == 0 && pp.fmt == CmitFmt::Mboxrd && is_mboxrd_from(line) {
                sb.push(b'>');
            }
            append_line_with_color(sb, pp.grep_opt(), line, pp.color, GrepContext::Body, None);
        }
        sb.push(b'\n');
    }
}

/// `pretty_print_commit()`: adds the commit in the format of the context.
pub fn pretty_print_commit(pp: &mut PrettyPrintContext<'_>, commit: CommitRef, sb: &mut Vec<u8>) {
    let mut need_8bit_cte = pp.need_8bit_cte;

    if pp.fmt == CmitFmt::Userformat {
        let user_format = USER_FORMAT.with_borrow(Rc::clone);
        repo_format_commit_message(the_repository(), commit, &user_format, sb, pp);
        return;
    }

    let encoding = get_log_output_encoding();
    let (reencoded, _) = repo_logmsg_reencode(the_repository(), commit, Some(&encoding));
    let mut msg: &[u8] = &reencoded;

    let indent = if pp.fmt == CmitFmt::Oneline || pp.fmt.is_mail() { 0 } else { 4 };

    // We need to check and emit Content-type: to mark it
    // as 8-bit if we haven't done so.
    //
    // author could be non 7-bit ASCII but
    // the log may be so; skip over the
    // header part first.
    if pp.fmt.is_mail()
        && need_8bit_cte == 0
        && let Some(body) = msg.windows(2).position(|w| w == b"\n\n")
        && has_non_ascii(&msg[body + 1..])
    {
        need_8bit_cte = 1;
    }

    pp_header(pp, &encoding, commit, &mut msg, sb);
    if pp.fmt != CmitFmt::Oneline && !pp.fmt.is_mail() {
        sb.push(b'\n');
    }

    // Skip excess blank lines at the beginning of body, if any...
    msg = skip_blank_lines(msg);

    // These formats treat the title line specially.
    if pp.fmt == CmitFmt::Oneline {
        msg = format_subject(Some(sb), msg, b" ");
        sb.push(b'\n');
    } else if pp.fmt.is_mail() {
        pp_email_subject(pp, &mut msg, sb, &encoding, need_8bit_cte);
    }

    let beginning_of_body = sb.len();
    if pp.fmt != CmitFmt::Oneline {
        pp_remainder(pp, &mut msg, sb, indent);
    }
    rtrim(sb);

    // Make sure there is an EOLN for the non-oneline case
    if pp.fmt != CmitFmt::Oneline {
        sb.push(b'\n');
    }

    // The caller may append additional body text in e-mail
    // format.  Make sure we did not strip the blank line
    // between the header and the body.
    if pp.fmt.is_mail() && sb.len() <= beginning_of_body {
        sb.push(b'\n');
    }
}

/// `pp_commit_easy()`
pub fn pp_commit_easy(fmt: CmitFmt, commit: CommitRef, sb: &mut Vec<u8>) {
    let mut pp = PrettyPrintContext { fmt, ..PrettyPrintContext::default() };
    pretty_print_commit(&mut pp, commit, sb);
}
