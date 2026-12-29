#[derive(Clone, Copy, PartialEq)]
pub(super) enum Quote {
    Shell,
    Perl,
    Python,
    Tcl,
}

impl Quote {
    pub(super) fn append(self, value: &[u8], out: &mut Vec<u8>) {
        let delimiter = if self == Self::Tcl { b'"' } else { b'\'' };
        out.push(delimiter);
        for &byte in value {
            match (self, byte) {
                (Self::Shell, b'\'' | b'!') => out.extend_from_slice(&[b'\'', b'\\', byte, b'\'']),
                (Self::Perl | Self::Python, b'\'' | b'\\')
                | (Self::Tcl, b'[' | b']' | b'{' | b'}' | b'$' | b'\\' | b'"') => out.extend_from_slice(&[b'\\', byte]),
                (Self::Python | Self::Tcl, b'\n') => out.extend_from_slice(b"\\n"),
                (Self::Tcl, b'\r') => out.extend_from_slice(b"\\r"),
                (Self::Tcl, b'\t') => out.extend_from_slice(b"\\t"),
                (Self::Tcl, 11) => out.extend_from_slice(b"\\v"),
                (Self::Tcl, 12) => out.extend_from_slice(b"\\f"),
                _ => out.push(byte),
            }
        }
        out.push(delimiter);
    }
}
