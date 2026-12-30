use fori_core::{Error, HashKind, Id, Result};
use fori_repo::{Attribute, Resolved};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Encoding {
    Utf8,
    Latin1,
    Utf16 { little: bool, bom: bool },
    Utf32 { little: bool, bom: bool },
}

/// Conversion before the external driver. Keep the layout independent of
/// attribute storage so an attribute stack can be reused for the next path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Smudge {
    ident: bool,
    encoding: Encoding,
}

type Builtin = Option<(Smudge, crate::CheckoutEol)>;

impl Smudge {
    /// Keep the raw filter declaration: a merge cannot defer an unknown driver.
    pub fn recipe<'a>(attrs: &Resolved<'a>, config: &fori_repo::Conversion) -> Result<(Builtin, Attribute<'a>)> {
        Ok((Self::select(attrs, config)?, attrs.get(b"filter")))
    }

    pub fn select(attrs: &Resolved<'_>, config: &fori_repo::Conversion) -> Result<Builtin> {
        let eol = crate::CheckoutEol::select(config, attrs);
        let recipe = Self::preflight(attrs)?;
        Ok((eol != crate::CheckoutEol::Off || recipe.ident || !matches!(recipe.encoding, Encoding::Utf8))
            .then_some((recipe, eol)))
    }

    pub fn preflight(attrs: &Resolved<'_>) -> Result<Self> {
        let name = match attrs.get(b"working-tree-encoding") {
            Attribute::Value(value) => value,
            Attribute::Unspecified | Attribute::Unset => b"",
            Attribute::Set => return Err(Error::invalid("missing working-tree-encoding value")),
        };
        let matches = |a, b| name.eq_ignore_ascii_case(a) || name.eq_ignore_ascii_case(b);
        // Generic UTF-16/32 use the platform converter's BOM convention.
        // Darwin iconv emits big endian even on little-endian hardware.
        let native = cfg!(all(target_os = "linux", target_endian = "little"));
        let encoding = if name.is_empty() || matches(b"UTF8", b"UTF-8") {
            Encoding::Utf8
        } else if matches(b"LATIN1", b"ISO-8859-1") {
            Encoding::Latin1
        } else if matches(b"UTF-16", b"UTF16") {
            Encoding::Utf16 { little: native, bom: true }
        } else if matches(b"UTF-16LE", b"UTF16LE") {
            Encoding::Utf16 { little: true, bom: false }
        } else if matches(b"UTF-16BE", b"UTF16BE") {
            Encoding::Utf16 { little: false, bom: false }
        } else if matches(b"UTF-16LE-BOM", b"UTF16LE-BOM") {
            Encoding::Utf16 { little: true, bom: true }
        } else if matches(b"UTF-16BE-BOM", b"UTF16BE-BOM") {
            Encoding::Utf16 { little: false, bom: true }
        } else if matches(b"UTF-32", b"UTF32") {
            Encoding::Utf32 { little: native, bom: true }
        } else if matches(b"UTF-32LE", b"UTF32LE") {
            Encoding::Utf32 { little: true, bom: false }
        } else if matches(b"UTF-32BE", b"UTF32BE") {
            Encoding::Utf32 { little: false, bom: false }
        } else {
            return Err(Error::unsupported("working-tree-encoding"));
        };
        Ok(Self { ident: attrs.get(b"ident") == Attribute::Set, encoding })
    }

    pub fn apply<H: HashKind>(self, id: Id<H>, data: &mut Vec<u8>, scratch: &mut Vec<u8>, crlf: bool) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if self.ident && memchr::memmem::find(data, b"$Id").is_some() {
            scratch.clear();
            expand(id, data, scratch);
            std::mem::swap(data, scratch);
        }
        if crlf {
            scratch.clear();
            for line in data.split_inclusive(|&b| b == b'\n') {
                if let Some(text) = line.strip_suffix(b"\n")
                    && !text.ends_with(b"\r")
                {
                    scratch.extend_from_slice(text);
                    scratch.extend_from_slice(b"\r\n");
                } else {
                    scratch.extend_from_slice(line);
                }
            }
            std::mem::swap(data, scratch);
        }
        if matches!(self.encoding, Encoding::Utf8) {
            return Ok(());
        }
        let text = std::str::from_utf8(data).map_err(|_| Error::invalid("invalid UTF-8 in blob"))?;
        scratch.clear();
        match self.encoding {
            Encoding::Utf8 => return Ok(()),
            Encoding::Latin1 => {
                for c in text.chars() {
                    scratch.push(u8::try_from(c).map_err(|_| Error::invalid("character outside Latin-1"))?);
                }
            }
            Encoding::Utf32 { little, bom } => {
                for word in bom.then_some(0xfeff).into_iter().chain(text.chars().map(u32::from)) {
                    let bytes = if little { word.to_le_bytes() } else { word.to_be_bytes() };
                    scratch.extend_from_slice(&bytes);
                }
            }
            Encoding::Utf16 { little, bom } => {
                for word in bom.then_some(0xfeff).into_iter().chain(text.encode_utf16()) {
                    let bytes = if little { word.to_le_bytes() } else { word.to_be_bytes() };
                    scratch.extend_from_slice(&bytes);
                }
            }
        }
        std::mem::swap(data, scratch);
        Ok(())
    }
}

fn expand<H: HashKind>(id: Id<H>, mut input: &[u8], out: &mut Vec<u8>) {
    let hex = id.hex();
    while let Some(i) = memchr::memmem::find(input, b"$Id") {
        let (before, keyword) = input.split_at(i);
        out.extend_from_slice(before);
        let Some(after) = keyword.strip_prefix(b"$Id") else { break };
        let mut end = after.strip_prefix(b"$");
        if let Some(body) = after.strip_prefix(b":")
            && let Some(pos) = memchr::memchr2(b'$', b'\n', body)
        {
            let (value, rest) = body.split_at(pos);
            let field = value.strip_prefix(b" ").unwrap_or(value);
            let field = field.strip_suffix(b" ").unwrap_or(field);
            if !field.contains(&b' ') {
                end = rest.strip_prefix(b"$");
            }
        }
        if let Some(rest) = end {
            out.extend_from_slice(b"$Id: ");
            out.extend_from_slice(hex.as_bytes());
            out.extend_from_slice(b" $");
            input = rest;
        } else {
            out.extend_from_slice(b"$Id");
            input = after;
        }
    }
    out.extend_from_slice(input);
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::{ObjectKind, Sha1, Sha256, hash_object};
    use fori_repo::Attributes;

    #[test]
    fn expand_before_line_endings_and_encoding() {
        let mut attrs = Attributes::new(false);
        attrs.push(b"", b"*.txt ident working-tree-encoding=UTF-16BE\n");
        let transform = Smudge::preflight(&attrs.query(b"a.txt", false)).unwrap();
        let mut data = b"$Id$\n$Id: older $\r\n$Id: other system $".to_vec();
        let id = hash_object::<Sha256>(ObjectKind::Blob, &data).unwrap();
        transform.apply(id, &mut data, &mut Vec::new(), true).unwrap();
        let expected = format!("$Id: {0} $\r\n$Id: {0} $\r\n$Id: other system $", id.hex().as_str());
        assert_eq!(data, expected.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<_>>());
    }

    #[test]
    fn incomplete_keyword_and_latin1() {
        let mut attrs = Attributes::new(false);
        attrs.push(b"", b"a ident working-tree-encoding=ISO-8859-1\n");
        let transform = Smudge::preflight(&attrs.query(b"a", false)).unwrap();
        let mut data = "é$Id:\n$Id".as_bytes().to_vec();
        transform.apply(Id::<Sha1>::null(), &mut data, &mut Vec::new(), false).unwrap();
        assert_eq!(data, b"\xe9$Id:\n$Id");
    }
}
