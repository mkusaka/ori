//! Locale-independent character classes. Ported from ctype.c and
//! sane-ctype.h.

pub fn isspace(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

pub fn isdigit(c: u8) -> bool {
    c.is_ascii_digit()
}

pub fn isalpha(c: u8) -> bool {
    c.is_ascii_alphabetic()
}

pub fn isalnum(c: u8) -> bool {
    c.is_ascii_alphanumeric()
}

pub fn isprint(c: u8) -> bool {
    (0x20..=0x7e).contains(&c)
}

pub fn iscntrl(c: u8) -> bool {
    c < 0x20 || c == 0x7f
}

pub fn ispunct(c: u8) -> bool {
    c.is_ascii_punctuation()
}

/// `is_glob_special()`: characters that make a string a glob pattern.
pub fn is_glob_special(c: u8) -> bool {
    matches!(c, b'*' | b'?' | b'[' | b'\\')
}

/// `is_regex_special()`: glob specials plus the remaining regex operators.
pub fn is_regex_special(c: u8) -> bool {
    is_glob_special(c) || matches!(c, b'$' | b'(' | b')' | b'+' | b'.' | b'^' | b'{' | b'|')
}

pub fn is_pathspec_magic(c: u8) -> bool {
    matches!(
        c,
        b'!' | b'"'
            | b'#'
            | b'%'
            | b'&'
            | b'\''
            | b','
            | b'-'
            | b'/'
            | b':'
            | b';'
            | b'<'
            | b'='
            | b'>'
            | b'@'
            | b'_'
            | b'`'
            | b'~'
    )
}
