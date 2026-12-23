//! Color specifications and output. Ported from color.c.
//!
//! Colors are byte strings holding the terminal escape sequence, empty for no
//! color, or [`GIT_COLOR_NIL`].

use crate::cstdlib::strtol;
use crate::ctype::isspace;
use crate::hex::hexval;
use crate::stdio::Stream;
use crate::strbuf::{addf, istarts_with};
use crate::usage::b;
use crate::wrapper::getenv;
use std::fmt;
use std::sync::atomic::{AtomicI32, Ordering};

pub const GIT_COLOR_NORMAL: &[u8] = b"";
pub const GIT_COLOR_RESET: &[u8] = b"\x1b[m";
pub const GIT_COLOR_BOLD: &[u8] = b"\x1b[1m";
pub const GIT_COLOR_BLACK: &[u8] = b"\x1b[30m";
pub const GIT_COLOR_RED: &[u8] = b"\x1b[31m";
pub const GIT_COLOR_GREEN: &[u8] = b"\x1b[32m";
pub const GIT_COLOR_YELLOW: &[u8] = b"\x1b[33m";
pub const GIT_COLOR_BLUE: &[u8] = b"\x1b[34m";
pub const GIT_COLOR_MAGENTA: &[u8] = b"\x1b[35m";
pub const GIT_COLOR_CYAN: &[u8] = b"\x1b[36m";
pub const GIT_COLOR_WHITE: &[u8] = b"\x1b[37m";
pub const GIT_COLOR_DEFAULT: &[u8] = b"\x1b[39m";
pub const GIT_COLOR_BOLD_BLACK: &[u8] = b"\x1b[1;30m";
pub const GIT_COLOR_BOLD_RED: &[u8] = b"\x1b[1;31m";
pub const GIT_COLOR_BOLD_GREEN: &[u8] = b"\x1b[1;32m";
pub const GIT_COLOR_BOLD_YELLOW: &[u8] = b"\x1b[1;33m";
pub const GIT_COLOR_BOLD_BLUE: &[u8] = b"\x1b[1;34m";
pub const GIT_COLOR_BOLD_MAGENTA: &[u8] = b"\x1b[1;35m";
pub const GIT_COLOR_BOLD_CYAN: &[u8] = b"\x1b[1;36m";
pub const GIT_COLOR_BOLD_WHITE: &[u8] = b"\x1b[1;37m";
pub const GIT_COLOR_BOLD_DEFAULT: &[u8] = b"\x1b[1;39m";
pub const GIT_COLOR_FAINT_BLACK: &[u8] = b"\x1b[2;30m";
pub const GIT_COLOR_FAINT_RED: &[u8] = b"\x1b[2;31m";
pub const GIT_COLOR_FAINT_GREEN: &[u8] = b"\x1b[2;32m";
pub const GIT_COLOR_FAINT_YELLOW: &[u8] = b"\x1b[2;33m";
pub const GIT_COLOR_FAINT_BLUE: &[u8] = b"\x1b[2;34m";
pub const GIT_COLOR_FAINT_MAGENTA: &[u8] = b"\x1b[2;35m";
pub const GIT_COLOR_FAINT_CYAN: &[u8] = b"\x1b[2;36m";
pub const GIT_COLOR_FAINT_WHITE: &[u8] = b"\x1b[2;37m";
pub const GIT_COLOR_FAINT_DEFAULT: &[u8] = b"\x1b[2;39m";
pub const GIT_COLOR_BG_BLACK: &[u8] = b"\x1b[40m";
pub const GIT_COLOR_BG_RED: &[u8] = b"\x1b[41m";
pub const GIT_COLOR_BG_GREEN: &[u8] = b"\x1b[42m";
pub const GIT_COLOR_BG_YELLOW: &[u8] = b"\x1b[43m";
pub const GIT_COLOR_BG_BLUE: &[u8] = b"\x1b[44m";
pub const GIT_COLOR_BG_MAGENTA: &[u8] = b"\x1b[45m";
pub const GIT_COLOR_BG_CYAN: &[u8] = b"\x1b[46m";
pub const GIT_COLOR_BG_WHITE: &[u8] = b"\x1b[47m";
pub const GIT_COLOR_BG_DEFAULT: &[u8] = b"\x1b[49m";
pub const GIT_COLOR_FAINT: &[u8] = b"\x1b[2m";
pub const GIT_COLOR_FAINT_ITALIC: &[u8] = b"\x1b[2;3m";
pub const GIT_COLOR_REVERSE: &[u8] = b"\x1b[7m";

/// A special value meaning "no color selected"
pub const GIT_COLOR_NIL: &[u8] = b"NIL";

/// A default list of colors to use for commit graphs and show-branch output.
/// Unlike upstream's array it does not end in `GIT_COLOR_RESET`, so its length
/// is `column_colors_ansi_max`.
pub const COLUMN_COLORS_ANSI: [&[u8]; 12] = [
    GIT_COLOR_RED,
    GIT_COLOR_GREEN,
    GIT_COLOR_YELLOW,
    GIT_COLOR_BLUE,
    GIT_COLOR_MAGENTA,
    GIT_COLOR_CYAN,
    GIT_COLOR_BOLD_RED,
    GIT_COLOR_BOLD_GREEN,
    GIT_COLOR_BOLD_YELLOW,
    GIT_COLOR_BOLD_BLUE,
    GIT_COLOR_BOLD_MAGENTA,
    GIT_COLOR_BOLD_CYAN,
];

/// The first three are chosen to match common usage in the code, and what is
/// returned from [`git_config_colorbool`]. The "auto" value can be returned
/// from there, and will be converted by [`want_color_fd`] into a boolean.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum GitColorbool {
    #[default]
    Unknown = -1,
    Never = 0,
    Always = 1,
    Auto = 2,
}

/// `color.ui`, as a `GitColorbool` discriminant.
static GIT_USE_COLOR_DEFAULT: AtomicI32 = AtomicI32::new(GitColorbool::Auto as i32);

/// Generally the color code will lazily figure this out itself, but this
/// provides a mechanism for callers to override autodetection.
pub static COLOR_STDOUT_IS_TTY: AtomicI32 = AtomicI32::new(-1);

const COLOR_BACKGROUND_OFFSET: i32 = 10;
const COLOR_FOREGROUND_ANSI: i32 = 30;
const COLOR_FOREGROUND_RGB: i32 = 38;
const COLOR_FOREGROUND_256: i32 = 38;
const COLOR_FOREGROUND_BRIGHT_ANSI: i32 = 90;

/// An individual foreground or background color.
#[derive(Clone, Copy)]
enum Color {
    Normal,
    /// basic 0-7 ANSI colors + "default" (value = 9)
    Ansi(i32),
    Ansi256(i64),
    Rgb(u8, u8, u8),
}

fn parse_ansi_color(name: &[u8]) -> Option<Color> {
    // Positions in array must match ANSI color codes
    const COLOR_NAMES: [&str; 8] = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"];

    if name.eq_ignore_ascii_case(b"default") {
        // Restores to the terminal's default color, which may not be the same
        // as explicitly setting "white" or "black".
        //
        // ECMA-48 - Control Functions for Coded Character Sets, 5th edition
        // (June 1991):
        // > 39 default display colour (implementation-defined)
        // > 49 default background colour (implementation-defined)
        //
        // Although not supported /everywhere/--according to terminfo, some
        // terminals define "op" (original pair) as a blunt "set to white on
        // black", or even "send full SGR reset"-- it's standard and
        // well-supported enough that if a user asks for it in their config
        // this will do the right thing.
        return Some(Color::Ansi(9 + COLOR_FOREGROUND_ANSI));
    }

    let (offset, name) = if istarts_with(name, b"bright") {
        (COLOR_FOREGROUND_BRIGHT_ANSI, &name[6..])
    } else {
        (COLOR_FOREGROUND_ANSI, name)
    };
    let i = COLOR_NAMES.iter().position(|n| name.eq_ignore_ascii_case(n.as_bytes()))?;
    Some(Color::Ansi(i as i32 + offset))
}

fn parse_rgb(digits: &[u8]) -> Option<Color> {
    let width = digits.len() / 3;
    let part = |i: usize| {
        let d = &digits[i * width..][..width];
        Some(hexval(d[0])? << 4 | hexval(d[width - 1])?)
    };
    Some(Color::Rgb(part(0)?, part(1)?, part(2)?))
}

fn parse_color(name: &[u8]) -> Option<Color> {
    // First try the special word "normal"...
    if name.eq_ignore_ascii_case(b"normal") {
        return Some(Color::Normal);
    }

    // Try a 24- or 12-bit RGB value prefixed with '#'
    if let [b'#', digits @ ..] = name {
        if matches!(digits.len(), 3 | 6) {
            if let Some(color) = parse_rgb(digits) {
                return Some(color);
            }
        }
    }

    // Then pick from our human-readable color names...
    if let Some(color) = parse_ansi_color(name) {
        return Some(color);
    }

    // And finally try a literal 256-color-mode number
    let (val, used) = strtol(name);
    if used != name.len() {
        return None;
    }
    match val {
        // Allow "-1" as an alias for "normal", but other negative numbers are
        // bogus.
        -1 => Some(Color::Normal),
        // Rewrite 0-7 as more-portable standard colors.
        0..8 => Some(Color::Ansi(val as i32 + COLOR_FOREGROUND_ANSI)),
        // Rewrite 8-15 as more-portable aixterm colors.
        8..16 => Some(Color::Ansi(val as i32 - 8 + COLOR_FOREGROUND_BRIGHT_ANSI)),
        16..256 => Some(Color::Ansi256(val)),
        _ => None,
    }
}

fn parse_attr(name: &[u8]) -> Option<u32> {
    let (negate, name) = match name.strip_prefix(b"no") {
        Some(rest) => (true, rest.strip_prefix(b"-").unwrap_or(rest)),
        None => (false, name),
    };
    let (val, neg) = match name {
        b"bold" => (1, 22),
        b"dim" => (2, 22),
        b"italic" => (3, 23),
        b"ul" => (4, 24),
        b"blink" => (5, 25),
        b"reverse" => (7, 27),
        b"strike" => (9, 29),
        _ => return None,
    };
    Some(if negate { neg } else { val })
}

fn color_output(out: &mut Vec<u8>, c: Color, background: bool) {
    let offset = if background { COLOR_BACKGROUND_OFFSET } else { 0 };
    match c {
        Color::Normal => (),
        Color::Ansi(value) => addf!(*out, "{}", value + offset),
        Color::Ansi256(value) => addf!(*out, "{};5;{value}", COLOR_FOREGROUND_256 + offset),
        Color::Rgb(red, green, blue) => {
            addf!(*out, "{};2;{red};{green};{blue}", COLOR_FOREGROUND_RGB + offset);
        }
    }
}

/// Translate a Git color from `value` into a string that the terminal can
/// interpret. The Git color values are of the form "foreground [background]
/// [attr]" where fore- and background can be a color name ("red"), a RGB code
/// (#FF0000 or #F00) or a 256-color-mode from the terminal.
///
/// `None` means that the value is invalid.
pub fn color_parse_quietly(value: &[u8]) -> Option<Vec<u8>> {
    let mut has_reset = false;
    let mut attr = 0u32;
    let mut fg = None;
    let mut bg = None;

    // [reset] [fg [bg]] [attr]...
    for word in value.split(|&c| isspace(c)).filter(|w| !w.is_empty()) {
        if word.eq_ignore_ascii_case(b"reset") {
            has_reset = true;
        } else if let Some(c) = parse_color(word) {
            if fg.is_none() {
                fg = Some(c);
            } else if bg.is_none() {
                bg = Some(c);
            } else {
                return None;
            }
        } else {
            attr |= 1 << parse_attr(word)?;
        }
    }

    let visible = |c: Option<Color>| c.filter(|c| !matches!(c, Color::Normal));
    let (fg, bg) = (visible(fg), visible(bg));
    let mut dst = Vec::new();
    if has_reset || attr != 0 || fg.is_some() || bg.is_some() {
        dst.extend_from_slice(b"\x1b[");
        let mut sep = has_reset;
        let mut separate = |dst: &mut Vec<u8>| {
            if std::mem::replace(&mut sep, true) {
                dst.push(b';');
            }
        };
        for i in (0..u32::BITS).filter(|i| attr & (1 << i) != 0) {
            separate(&mut dst);
            addf!(dst, "{i}");
        }
        for (color, background) in [(fg, false), (bg, true)] {
            if let Some(color) = color {
                separate(&mut dst);
                color_output(&mut dst, color, background);
            }
        }
        dst.push(b'm');
    }
    Some(dst)
}

/// `color_parse()` and `color_parse_mem()`: like [`color_parse_quietly`], but
/// reports an invalid value as an error.
pub fn color_parse(value: &[u8]) -> Option<Vec<u8>> {
    let color = color_parse_quietly(value);
    if color.is_none() {
        error!("invalid color value: {}", b(value));
    }
    color
}

/// Parse a config option, which can be a boolean or one of "never", "auto",
/// "always". A positive boolean means "auto".
///
/// Without `var`, a boolean yields `Unknown`. `config_bool` is
/// `git_config_bool()`.
pub fn git_config_colorbool(
    var: Option<&[u8]>,
    value: Option<&[u8]>,
    config_bool: impl FnOnce(&[u8], Option<&[u8]>) -> bool,
) -> GitColorbool {
    if let Some(value) = value {
        if value.eq_ignore_ascii_case(b"never") {
            return GitColorbool::Never;
        }
        if value.eq_ignore_ascii_case(b"always") {
            return GitColorbool::Always;
        }
        if value.eq_ignore_ascii_case(b"auto") {
            return GitColorbool::Auto;
        }
    }

    match var {
        None => GitColorbool::Unknown,
        // Missing or explicit false to turn off colorization
        Some(var) if !config_bool(var, value) => GitColorbool::Never,
        // any normal truth value defaults to 'auto'
        Some(_) => GitColorbool::Auto,
    }
}

/// `is_terminal_dumb()` of editor.c.
pub fn is_terminal_dumb() -> bool {
    getenv("TERM").is_none_or(|terminal| terminal == b"dumb")
}

fn check_auto_color(fd: i32, pager_wants_color: impl FnOnce() -> bool) -> bool {
    static COLOR_STDERR_IS_TTY: AtomicI32 = AtomicI32::new(-1);
    let is_tty_p = if fd == 1 { &COLOR_STDOUT_IS_TTY } else { &COLOR_STDERR_IS_TTY };
    if is_tty_p.load(Ordering::Relaxed) < 0 {
        // SAFETY: isatty only inspects the descriptor.
        is_tty_p.store(unsafe { libc::isatty(fd) }, Ordering::Relaxed);
    }
    (is_tty_p.load(Ordering::Relaxed) != 0 || (fd == 1 && pager_wants_color())) && !is_terminal_dumb()
}

/// Return a boolean whether to use color on standard output (1) or standard
/// error (2). The automatic decision is made once per descriptor.
///
/// `pager_wants_color` is `pager_in_use() && pager_use_color`; it is only
/// evaluated if the decision depends on it.
pub fn want_color_fd(fd: i32, var: GitColorbool, pager_wants_color: impl FnOnce() -> bool) -> bool {
    static WANT_AUTO: [AtomicI32; 3] = [const { AtomicI32::new(-1) }; 3];

    let Some(want_auto) = usize::try_from(fd).ok().filter(|&fd| fd >= 1).and_then(|fd| WANT_AUTO.get(fd)) else {
        BUG!("file descriptor out of range: {}", fd);
    };
    let mut var = var as i32;
    if var == GitColorbool::Unknown as i32 {
        var = GIT_USE_COLOR_DEFAULT.load(Ordering::Relaxed);
    }
    if var == GitColorbool::Auto as i32 {
        if want_auto.load(Ordering::Relaxed) < 0 {
            want_auto.store(i32::from(check_auto_color(fd, pager_wants_color)), Ordering::Relaxed);
        }
        return want_auto.load(Ordering::Relaxed) != 0;
    }
    var == GitColorbool::Always as i32
}

/// The argument of `OPT__COLOR()`; `None` if it is not valid.
pub fn parse_color_option(arg: &[u8]) -> Option<GitColorbool> {
    let color = git_config_colorbool(None, Some(arg), crate::config::git_config_bool);
    (color != GitColorbool::Unknown).then_some(color)
}

/// Parse color config. `config_bool` is `git_config_bool()`.
pub fn git_color_config(
    var: &[u8],
    value: Option<&[u8]>,
    config_bool: impl FnOnce(&[u8], Option<&[u8]>) -> bool,
) -> i32 {
    if var == b"color.ui" {
        GIT_USE_COLOR_DEFAULT.store(git_config_colorbool(Some(var), value, config_bool) as i32, Ordering::Relaxed);
    }
    0
}

/// Prints the contents of the given buffer (BUG: but only up to its first NUL
/// character).
pub fn color_print_strbuf(fp: &mut Stream, color: &[u8], sb: &[u8]) {
    let len = sb.iter().position(|&c| c == 0).unwrap_or(sb.len());
    color_vfprintf(fp, color, format_args!("{}", b(&sb[..len])), b"");
}

fn color_vfprintf(fp: &mut Stream, color: &[u8], args: fmt::Arguments<'_>, trail: &[u8]) -> usize {
    let mut out = color.to_vec();
    addf(&mut out, args);
    if !color.is_empty() {
        out.extend_from_slice(GIT_COLOR_RESET);
    }
    out.extend_from_slice(trail);
    fp.write(&out);
    out.len()
}

/// Output the formatted string in the specified color (and then reset to
/// normal color so subsequent output is uncolored). Omits the color
/// encapsulation if `color` is empty. Returns the number of bytes written.
pub fn color_fprintf(fp: &mut Stream, color: &[u8], args: fmt::Arguments<'_>) -> usize {
    color_vfprintf(fp, color, args, b"")
}

/// Like [`color_fprintf`], and prints a new line after resetting the color.
pub fn color_fprintf_ln(fp: &mut Stream, color: &[u8], args: fmt::Arguments<'_>) -> usize {
    color_vfprintf(fp, color, args, b"\n")
}

/// Check if the given color is GIT_COLOR_NIL that means "no color selected".
/// The caller needs to replace the color with the actual desired color.
pub fn color_is_nil(color: &[u8]) -> bool {
    color == GIT_COLOR_NIL
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported from t/t4026-color.sh.
    #[test]
    fn valid_colors() {
        for (value, expect) in [
            ("reset", "[m"),
            ("", ""),
            ("bold red", "[1;31m"),
            ("brightred", "[91m"),
            ("green brightblue", "[32;104m"),
            ("red bold", "[1;31m"),
            ("ul blue red", "[4;34;41m"),
            ("blue ul red", "[4;34;41m"),
            ("blue red ul", "[4;34;41m"),
            ("blue bold dim ul blink reverse", "[1;2;4;5;7;34m"),
            ("reset blue bold dim ul blink reverse", "[;1;2;4;5;7;34m"),
            ("nobold nodim noul noblink noreverse", "[22;24;25;27m"),
            ("no-bold no-blink", "[22;25m"),
            ("254 255 bold dim ul blink reverse", "[1;2;4;5;7;38;5;254;48;5;255m"),
            (
                "#ffffff #ffffff bold nobold dim nodim italic noitalic\n\t   \
                 ul noul blink noblink reverse noreverse strike nostrike",
                "[1;2;3;4;5;7;9;22;23;24;25;27;29;38;2;255;255;255;48;2;255;255;255m",
            ),
            ("0 7", "[30;47m"),
            ("12 13", "[94;105m"),
            ("254 bold 255", "[1;38;5;254;48;5;255m"),
            ("#ff00ff #0f0", "[38;2;255;0;255;48;2;0;255;0m"),
            ("default", "[39m"),
            ("normal default", "[49m"),
            ("default default no-reverse bold", "[1;27;39;49m"),
            ("normal black", "[40m"),
            ("-1 black", "[40m"),
        ] {
            let expect = if expect.is_empty() { String::new() } else { format!("\x1b{expect}") };
            assert_eq!(color_parse_quietly(value.as_bytes()).as_deref(), Some(expect.as_bytes()), "{value}");
        }
    }

    #[test]
    fn invalid_colors() {
        for value in [
            "-2",
            "256",
            "3X",
            "redX",
            "dimX",
            "#x23456",
            "#1x3456",
            "#12x456",
            "#123x56",
            "#1234x6",
            "#12345x",
            "#x23",
            "#1x3",
            "#12x",
            "#1",
            "#23",
            "#789a",
            "#bcdef",
            "#1234567",
            "red green blue",
            "bright",
            "BOLD",
        ] {
            assert_eq!(color_parse_quietly(value.as_bytes()), None, "{value}");
        }
    }

    #[test]
    fn colorbool() {
        let parse = |var, value| git_config_colorbool(var, value, |_, v| v != Some(b"false"));
        assert_eq!(parse(None, Some(b"Always")), GitColorbool::Always);
        assert_eq!(parse(None, Some(b"true")), GitColorbool::Unknown);
        assert_eq!(parse(Some(b"color.x"), Some(b"true")), GitColorbool::Auto);
        assert_eq!(parse(Some(b"color.x"), Some(b"false")), GitColorbool::Never);
        assert!(want_color_fd(1, GitColorbool::Always, || unreachable!()));
        assert!(!want_color_fd(2, GitColorbool::Never, || unreachable!()));
    }
}
