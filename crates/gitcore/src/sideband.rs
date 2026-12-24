//! Messages multiplexed with the data of a connection. Ported from sideband.c.
//!
//! A demultiplexer often runs in its own thread, which cannot read the
//! configuration; call [`sideband_load_config`] before starting one.

use crate::color::{
    GIT_COLOR_BOLD_GREEN, GIT_COLOR_BOLD_RED, GIT_COLOR_BOLD_YELLOW, GIT_COLOR_RESET, GIT_COLOR_YELLOW, GitColorbool,
    color_parse, git_config_colorbool, is_terminal_dumb, want_color_fd,
};
use crate::config::{KeyValueInfo, config_error_nonbool, git_config_bool, git_die_config_linenr, repo_config};
use crate::cstdlib::{StrCase, c_str};
use crate::ctype::{isalnum, iscntrl, isspace};
use crate::parse::git_parse_maybe_bool;
use crate::pkt_line::{PacketReadStatus, packet_header};
use crate::repository::the_repository;
use crate::run_command::{check_pipe, in_async};
use crate::urlmatch::{UrlmatchCallbacks, UrlmatchConfig, url_normalize, urlmatch_config_entry};
use crate::usage::{b, errno};
use crate::wrapper::write_in_full;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// `enum sideband_type`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SidebandType {
    ProtocolError = -2,
    RemoteError = -1,
    Flush = 0,
    Primary = 1,
}

/// We use the keyword as config key so it should be a single alphanumeric word.
const KEYWORDS: [(&str, &[u8]); 4] = [
    ("hint", GIT_COLOR_YELLOW),
    ("warning", GIT_COLOR_BOLD_YELLOW),
    ("success", GIT_COLOR_BOLD_GREEN),
    ("error", GIT_COLOR_BOLD_RED),
];

const ALLOW_NO_CONTROL_CHARACTERS: u32 = 0;
const ALLOW_ANSI_COLOR_SEQUENCES: u32 = 1 << 0;
const ALLOW_ANSI_CURSOR_MOVEMENTS: u32 = 1 << 1;
const ALLOW_ANSI_ERASE: u32 = 1 << 2;
const ALLOW_ALL_CONTROL_CHARACTERS: u32 = 1 << 3;
const ALLOW_DEFAULT_ANSI_SEQUENCES: u32 = ALLOW_ANSI_COLOR_SEQUENCES;

const ALLOW_KEY: &str = "sideband.allowcontrolcharacters";
/// The variables that decide about colors and control characters.
const CONFIG_KEYS: [&str; 7] = [
    ALLOW_KEY,
    "color.remote",
    "color.ui",
    "color.remote.hint",
    "color.remote.warning",
    "color.remote.success",
    "color.remote.error",
];
/// A value, and the file and line it is from.
type RawValue = (Option<Vec<u8>>, Option<Vec<u8>>, i32);
/// The last value of each of the variables, if there is any.
type RawConfig = [Option<RawValue>; CONFIG_KEYS.len()];

#[derive(Clone)]
struct Colors {
    use_colors: GitColorbool,
    keywords: [Vec<u8>; KEYWORDS.len()],
}

static ALLOW_CONTROL_CHARACTERS: Mutex<Option<u32>> = Mutex::new(None);
static RAW_CONFIG: Mutex<Option<RawConfig>> = Mutex::new(None);
static COLORS: Mutex<Option<Colors>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn allowed() -> u32 {
    lock(&ALLOW_CONTROL_CHARACTERS).unwrap_or(ALLOW_DEFAULT_ANSI_SEQUENCES)
}

/// Parses and sets the sideband allow control characters configuration.
pub fn sideband_allow_control_characters_config(var: &[u8], value: Option<&[u8]>) -> i32 {
    let mut allow = ALLOW_NO_CONTROL_CHARACTERS;
    match git_parse_maybe_bool(value) {
        Some(false) => {}
        Some(true) => allow = ALLOW_ALL_CONTROL_CHARACTERS,
        None => {
            // An empty item at the end is not one.
            let value = value.unwrap_or_default();
            for item in value.strip_suffix(b",").unwrap_or(value).split(|c| *c == b',') {
                match item {
                    b"color" => allow |= ALLOW_ANSI_COLOR_SEQUENCES,
                    b"cursor" => allow |= ALLOW_ANSI_CURSOR_MOVEMENTS,
                    b"erase" => allow |= ALLOW_ANSI_ERASE,
                    b"true" => allow = ALLOW_ALL_CONTROL_CHARACTERS,
                    b"false" => allow = ALLOW_NO_CONTROL_CHARACTERS,
                    _ => {
                        warning!("unrecognized value for '{}': '{}'", b(var), b(item));
                    }
                }
            }
        }
    }
    *lock(&ALLOW_CONTROL_CHARACTERS) = Some(allow);
    0
}

struct ConfigCallbacks;
impl UrlmatchCallbacks<KeyValueInfo> for ConfigCallbacks {
    fn collect(&mut self, var: &[u8], value: Option<&[u8]>, _: &KeyValueInfo) -> i32 {
        if var == ALLOW_KEY.as_bytes() { sideband_allow_control_characters_config(var, value) } else { 0 }
    }
}

/// Applies the sideband configuration for the given URL. This should be called
/// when a transport is created to allow URL-specific configuration of sideband
/// behavior (e.g., `sideband.<url>.allowControlCharacters`).
pub fn sideband_apply_url_config(url: &[u8]) {
    let mut config =
        UrlmatchConfig { section: b"sideband".to_vec(), url: url_normalize(url).ok(), ..Default::default() };
    repo_config(Some(the_repository()), &mut |var, value, kvi| {
        urlmatch_config_entry(var, value, kvi, &mut config, &mut ConfigCallbacks)
    });
}

/// Reads the configuration that messages from the remote side need, for the
/// demultiplexers that are started later.
pub fn sideband_load_config() {
    let config = the_repository().config();
    *lock(&RAW_CONFIG) = Some(CONFIG_KEYS.map(|key| {
        let v = config.get_last(key.as_bytes())?;
        Some((v.value.clone(), v.kvi.filename.as_deref().map(<[u8]>::to_vec), v.kvi.linenr))
    }));
}

/// Returns a color setting and the colors of the keywords.
fn sideband_colors() -> Colors {
    if let Some(colors) = lock(&COLORS).as_ref() {
        return colors.clone();
    }
    if !in_async() {
        sideband_load_config();
    }
    let raw = lock(&RAW_CONFIG).clone().unwrap_or_else(|| BUG!("sideband_load_config() has not been called"));
    let value_of = |key: &str| raw.iter().zip(CONFIG_KEYS).find(|(_, k)| *k == key).and_then(|(v, _)| v.as_ref());
    let string_of = |key: &str| {
        let (value, filename, linenr) = value_of(key)?;
        if value.is_none() {
            config_error_nonbool(key.as_bytes());
            git_die_config_linenr(key.as_bytes(), filename.as_deref(), *linenr);
        }
        value.as_deref()
    };

    if lock(&ALLOW_CONTROL_CHARACTERS).is_none()
        && let Some((value, ..)) = value_of(ALLOW_KEY)
    {
        sideband_allow_control_characters_config(ALLOW_KEY.as_bytes(), value.as_deref());
    }
    let find = |key: &'static str| Some((key, string_of(key)?));
    let use_colors = match find("color.remote").or_else(|| find("color.ui")) {
        Some((key, value)) => git_config_colorbool(Some(key.as_bytes()), Some(value), git_config_bool),
        None => GitColorbool::Auto,
    };
    let keywords = KEYWORDS.map(|(keyword, default)| {
        let configured = string_of(&format!("color.remote.{keyword}"));
        configured.and_then(color_parse).unwrap_or_else(|| default.to_vec())
    });
    let colors = Colors { use_colors, keywords };
    *lock(&COLORS) = Some(colors.clone());
    colors
}

/// `list_config_color_sideband_slots()`: the names of the slots.
pub fn config_color_sideband_slots() -> impl Iterator<Item = &'static str> {
    KEYWORDS.iter().map(|(keyword, _)| *keyword)
}

/// The length of the allowed ANSI sequence at the start of `src`.
///
/// Valid ANSI color sequences are of the form
///
///     ESC [ [<n> [; <n>]*] m
///
/// where <n> can be either zero-length, or a decimal number, or a
/// series of decimal numbers separated by a colon (for 256-color or
/// true-color codes).
///
/// These are part of the Select Graphic Rendition sequences which
/// contain more than just color sequences, for more details see
/// <https://en.wikipedia.org/wiki/ANSI_escape_code#SGR>.
///
/// The cursor movement sequences are:
///
///     ESC [ n A - Cursor up n lines (CUU)
///     ESC [ n B - Cursor down n lines (CUD)
///     ESC [ n C - Cursor forward n columns (CUF)
///     ESC [ n D - Cursor back n columns (CUB)
///     ESC [ n E - Cursor next line, beginning (CNL)
///     ESC [ n F - Cursor previous line, beginning (CPL)
///     ESC [ n G - Cursor to column n (CHA)
///     ESC [ n ; m H - Cursor position (row n, col m) (CUP)
///     ESC [ n ; m f - Same as H (HVP)
///
/// The sequences to erase characters are:
///
///     ESC [ 0 J - Clear from cursor to end of screen (ED)
///     ESC [ 1 J - Clear from cursor to beginning of screen (ED)
///     ESC [ 2 J - Clear entire screen (ED)
///     ESC [ 3 J - Clear entire screen + scrollback (ED) - xterm extension
///     ESC [ 0 K - Clear from cursor to end of line (EL)
///     ESC [ 1 K - Clear from cursor to beginning of line (EL)
///     ESC [ 2 K - Clear entire line (EL)
///     ESC [ n M - Delete n lines (DL)
///     ESC [ n P - Delete n characters (DCH)
///     ESC [ n X - Erase n characters (ECH)
///
/// For a comprehensive list of common ANSI Escape sequences, see
/// <https://www.xfree86.org/current/ctlseqs.html>
fn ansi_sequence_len(src: &[u8], allow: u32) -> Option<usize> {
    let params = src.strip_prefix(b"\x1b[")?;
    let len = params.iter().take_while(|c| c.is_ascii_digit() || b":;".contains(c)).count();
    let kind = match params.get(len)? {
        b'm' => ALLOW_ANSI_COLOR_SEQUENCES,
        b'A'..=b'H' | b'f' => ALLOW_ANSI_CURSOR_MOVEMENTS,
        b'J' | b'K' | b'M' | b'P' | b'X' => ALLOW_ANSI_ERASE,
        // strchr() finds the end of its list.
        0 => ALLOW_ANSI_CURSOR_MOVEMENTS | ALLOW_ANSI_ERASE,
        _ => return None,
    };
    (allow & kind != 0).then_some(2 + len + 1)
}

fn add_sanitized(dest: &mut Vec<u8>, mut src: &[u8]) {
    let allow = allowed();
    if allow & ALLOW_ALL_CONTROL_CHARACTERS != 0 {
        dest.extend_from_slice(src);
        return;
    }
    while let Some(&c) = src.first().filter(|&&c| c != 0) {
        let mut len = 1;
        if !iscntrl(c) || c == b'\t' || c == b'\n' {
            dest.push(c);
        } else if let Some(n) = ansi_sequence_len(src, allow) {
            dest.extend_from_slice(&src[..n]);
            len = n;
        } else {
            dest.extend_from_slice(&[b'^', if c == 0x7f { b'?' } else { 0x40 + c }]);
        }
        src = &src[len..];
    }
}

/// Optionally highlights one keyword in remote output if it appears at the start
/// of the line. This should be called for a single line only.
fn maybe_colorize_sideband(dest: &mut Vec<u8>, src: &[u8]) {
    let colors = sideband_colors();
    if !want_color_fd(2, colors.use_colors, || false) {
        return add_sanitized(dest, src);
    }
    let blanks = src.iter().take_while(|c| isspace(**c)).count();
    dest.extend_from_slice(&src[..blanks]);
    let mut src = &src[blanks..];
    for ((keyword, _), color) in KEYWORDS.iter().zip(&colors.keywords) {
        let len = keyword.len();
        // Match case insensitively, so we colorize output from existing servers
        // regardless of the case that they use for their messages. We only
        // highlight the word precisely, so "successful" stays uncolored.
        if src.get(..len).is_some_and(|word| word.strcaseeq(keyword.as_bytes()))
            && !src.get(len).is_some_and(|c| isalnum(*c))
        {
            dest.extend_from_slice(color);
            dest.extend_from_slice(&src[..len]);
            dest.extend_from_slice(GIT_COLOR_RESET);
            src = &src[len..];
            break;
        }
    }
    add_sanitized(dest, src);
}

/// What goes before a message, and after each line of one.
fn decoration() -> (&'static [u8], &'static [u8]) {
    static ON_TERMINAL: OnceLock<bool> = OnceLock::new();
    // SAFETY: isatty only inspects the descriptor.
    if *ON_TERMINAL.get_or_init(|| unsafe { libc::isatty(2) } != 0 && !is_terminal_dumb()) {
        (b"\x1b[Kremote: ", b"")
    } else {
        (b"remote: ", b"        ")
    }
}

fn show_progress_message(message: &[u8], scratch: &mut Vec<u8>) {
    let (prefix, suffix) = decoration();
    let mut rest = c_str(message);
    // Append a suffix to each nonempty line to clear the end of the screen line.
    //
    // The output is accumulated in a buffer and each line is printed to stderr
    // using write(2) to ensure inter-process atomicity.
    while let Some(linelen) = rest.iter().position(|c| b"\n\r".contains(c)) {
        // For message across packet boundary, there would have a nonempty
        // "scratch" buffer from last call of this function, and there may have a
        // leading CR/LF in "buf". For this case we should add a clear-to-eol
        // suffix to clean leftover letters we previously have written on the same
        // line.
        if scratch.is_empty() {
            scratch.extend_from_slice(prefix);
        } else if linelen == 0 {
            scratch.extend_from_slice(suffix);
        }

        // A use case that we should not add clear-to-eol suffix to empty lines:
        //
        // For progress reporting we may receive a bunch of percentage updates
        // followed by '\r' to remain on the same line, and at the end receive a
        // single '\n' to move to the next line. We should preserve the final
        // status report line by not appending clear-to-eol suffix to this single
        // line break.
        if linelen > 0 {
            maybe_colorize_sideband(scratch, &rest[..linelen]);
            scratch.extend_from_slice(suffix);
        }
        scratch.push(rest[linelen]);
        let _ = write_in_full(2, scratch);
        scratch.clear();
        rest = &rest[linelen + 1..];
    }
    if !rest.is_empty() {
        if scratch.is_empty() {
            scratch.extend_from_slice(prefix);
        }
        maybe_colorize_sideband(scratch, rest);
    }
}

/// Inspects a multiplexed packet read from the remote. If this packet is a
/// progress packet and thus should not be processed by the caller, returns
/// `None`. Otherwise, clears `scratch` and returns the type.
///
/// If this packet is a protocol error, a remote error or a progress packet, also
/// prints a message to stderr.
///
/// `scratch` is used to store progress messages split across multiple packets.
pub fn demultiplex_sideband(
    me: &str,
    status: PacketReadStatus,
    buf: &[u8],
    die_on_error: bool,
    scratch: &mut Vec<u8>,
) -> Option<SidebandType> {
    let separator = if scratch.is_empty() { "" } else { "\n" };
    let result = match (status, buf.split_first()) {
        (PacketReadStatus::Eof, _) => {
            addf!(*scratch, "{}{}: unexpected disconnect while reading sideband packet", separator, me);
            SidebandType::ProtocolError
        }
        (PacketReadStatus::Normal, None) => {
            addf!(*scratch, "{}{}: protocol error: missing sideband designator", separator, me);
            SidebandType::ProtocolError
        }
        // covers flush, delim, etc
        (_, None) => SidebandType::Flush,
        (_, Some((3, message))) => {
            if die_on_error {
                die!("remote error: {}", b(c_str(message)));
            }
            scratch.extend_from_slice(separator.as_bytes());
            scratch.extend_from_slice(decoration().0);
            maybe_colorize_sideband(scratch, message);
            SidebandType::RemoteError
        }
        (_, Some((2, message))) => {
            show_progress_message(message, scratch);
            return None;
        }
        // Leaves a pending message alone.
        (_, Some((1, _))) => return Some(SidebandType::Primary),
        (_, Some((band, _))) => {
            addf!(*scratch, "{}{}: protocol error: bad band #{}", separator, me, band);
            SidebandType::ProtocolError
        }
    };
    if die_on_error && result == SidebandType::ProtocolError {
        die!("{}", b(scratch));
    }
    if !scratch.is_empty() {
        scratch.push(b'\n');
        let _ = write_in_full(2, scratch);
    }
    scratch.clear();
    Some(result)
}

/// `fd` is connected to the remote side; sends the sideband data over
/// multiplexed packet stream. Without a band, sends plain packets.
pub fn send_sideband(fd: i32, band: Option<u8>, data: &[u8], packet_max: usize) {
    for chunk in data.chunks(packet_max - 5) {
        // In one piece, as upstream does with writev().
        let mut packet = packet_header(chunk.len() + 4 + usize::from(band.is_some())).to_vec();
        packet.extend(band);
        packet.extend_from_slice(chunk);
        if !write_in_full(fd, &packet) {
            check_pipe(errno());
            die_errno!("writev error");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sanitized(allow: &str, src: &[u8]) -> Vec<u8> {
        sideband_allow_control_characters_config(b"x", Some(allow.as_bytes()));
        let mut out = Vec::new();
        add_sanitized(&mut out, src);
        out
    }

    #[test]
    fn control_characters_are_sanitized() {
        let src = b"a\x1b[1;31mb\x1b[2Jc\x1b[3Ad\x07\x7f\te\x1b[1";
        assert_eq!(sanitized("color", src), b"a\x1b[1;31mb^[[2Jc^[[3Ad^G^?\te^[[1");
        assert_eq!(sanitized("false", src), b"a^[[1;31mb^[[2Jc^[[3Ad^G^?\te^[[1");
        assert_eq!(sanitized("cursor,erase", src), b"a^[[1;31mb\x1b[2Jc\x1b[3Ad^G^?\te^[[1");
        assert_eq!(sanitized("true", src), src);
        assert_eq!(sanitized("cursor", b"a\x1b[\0b\0c"), b"a\x1b[\0b");
        assert_eq!(sanitized("color", b"a\x1b[\0b\0c"), b"a^[[");
        assert_eq!(sanitized("true,false,", src), sanitized("no", src));
    }
}
