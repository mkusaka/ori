//! Path prefixing. Partial port of abspath.c.

pub fn is_absolute_path(path: &[u8]) -> bool {
    path.first() == Some(&b'/')
}

pub fn prefix_filename(pfx: Option<&[u8]>, arg: &[u8]) -> Vec<u8> {
    match pfx {
        Some(pfx) if !is_absolute_path(arg) => [pfx, arg].concat(),
        _ => arg.to_vec(),
    }
}

/// Like [`prefix_filename`], but keeps `-` (standard input) as it is.
pub fn prefix_filename_except_for_dash(pfx: Option<&[u8]>, arg: &[u8]) -> Vec<u8> {
    if arg == b"-" { arg.to_vec() } else { prefix_filename(pfx, arg) }
}
