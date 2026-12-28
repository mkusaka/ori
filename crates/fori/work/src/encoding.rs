use fori_core::{Error, Result};
use fori_repo::{Attribute, Resolved};

#[derive(Clone, Copy)]
enum Order {
    Bom,
    Little,
    Big,
}
impl Order {
    fn input<'a>(self, bytes: &'a [u8], le: &[u8], be: &[u8], path: &[u8], label: &[u8]) -> Result<(bool, &'a [u8])> {
        let bom = bytes.starts_with(le) || bytes.starts_with(be);
        match self {
            Self::Bom if bom => Ok((bytes.starts_with(le), &bytes[le.len()..])),
            Self::Little if !bom => Ok((true, bytes)),
            Self::Big if !bom => Ok((false, bytes)),
            _ => {
                let bits = le.len() * 8;
                let (constraint, alternative) = if bom {
                    ("prohibited", format!("UTF-{bits}"))
                } else {
                    ("required", format!("UTF-{bits}BE or UTF-{bits}LE"))
                };
                Err(Error::invalid(format!(
                    "BOM is {constraint} in '{}' if encoded as {}\nhint: Please use {alternative} as working-tree-encoding.",
                    String::from_utf8_lossy(path),
                    String::from_utf8_lossy(label)
                )))
            }
        }
    }
}
#[derive(Clone, Copy)]
enum Codec {
    Utf8,
    Ascii,
    Latin1,
    Utf16(Order),
    Utf32(Order),
}
pub(crate) struct Encoding<'a>(Codec, &'a [u8]);
fn malformed() -> Error {
    Error::invalid("invalid working-tree-encoding data")
}
impl<'a> Encoding<'a> {
    pub(crate) fn select(attrs: &Resolved<'a>) -> Result<Self> {
        let name = match attrs.get(b"working-tree-encoding") {
            Attribute::Unspecified | Attribute::Unset => return Ok(Self(Codec::Utf8, b"UTF-8")),
            Attribute::Set => return Err(Error::invalid("true/false are no valid working-tree-encodings")),
            Attribute::Value(v) => v,
        };
        let unavailable = || {
            Error::unsupported(format!(
                "working-tree-encoding: failed to encode from {} to UTF-8",
                String::from_utf8_lossy(name)
            ))
        };
        let mut buf = [0; 16];
        let label = buf.get_mut(..name.len()).ok_or_else(unavailable)?;
        label.copy_from_slice(name);
        label.make_ascii_uppercase();
        Ok(Self(
            match &*label {
                b"" | b"UTF8" | b"UTF-8" => Codec::Utf8,
                b"ASCII" | b"US-ASCII" => Codec::Ascii,
                b"ISO-8859-1" | b"LATIN1" => Codec::Latin1,
                b"UTF16" | b"UTF-16" | b"UTF16LE-BOM" | b"UTF-16LE-BOM" => Codec::Utf16(Order::Bom),
                b"UTF16LE" | b"UTF-16LE" => Codec::Utf16(Order::Little),
                b"UTF16BE" | b"UTF-16BE" => Codec::Utf16(Order::Big),
                b"UTF32" | b"UTF-32" => Codec::Utf32(Order::Bom),
                b"UTF32LE" | b"UTF-32LE" => Codec::Utf32(Order::Little),
                b"UTF32BE" | b"UTF-32BE" => Codec::Utf32(Order::Big),
                _ => return Err(unavailable()),
            },
            name,
        ))
    }
    pub(crate) fn encode(self, data: &mut Vec<u8>, path: &[u8], write: Option<&fori_repo::Conversion>) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let text = match self.0 {
            Codec::Utf8 => return Ok(()),
            Codec::Ascii => return if data.is_ascii() { Ok(()) } else { Err(malformed()) },
            Codec::Latin1 => data.iter().copied().map(char::from).collect::<String>(),
            Codec::Utf16(order) => {
                let (little, bytes) = order.input(data, b"\xff\xfe", b"\xfe\xff", path, self.1)?;
                let (pairs, tail) = bytes.as_chunks::<2>();
                if !tail.is_empty() {
                    return Err(malformed());
                }
                let units = pairs.iter().map(|p| if little { u16::from_le_bytes(*p) } else { u16::from_be_bytes(*p) });
                char::decode_utf16(units).collect::<std::result::Result<String, _>>().map_err(|_| malformed())?
            }
            Codec::Utf32(order) => {
                let (little, bytes) = order.input(data, b"\xff\xfe\0\0", b"\0\0\xfe\xff", path, self.1)?;
                let (words, tail) = bytes.as_chunks::<4>();
                if !tail.is_empty() {
                    return Err(malformed());
                }
                words
                    .iter()
                    .map(|p| {
                        let n = if little { u32::from_le_bytes(*p) } else { u32::from_be_bytes(*p) };
                        char::from_u32(n).ok_or_else(malformed)
                    })
                    .collect::<Result<String>>()?
            }
        };
        // Fixed-order Unicode, ASCII and Latin-1 decode bijectively. For
        // BOM-selected Unicode only byte order can change on the way back.
        if matches!(self.0, Codec::Utf16(Order::Bom) | Codec::Utf32(Order::Bom))
            && write.is_some_and(|c| c.check_roundtrip(self.1))
        {
            let little = self.1.eq_ignore_ascii_case(b"UTF-16LE-BOM")
                || self.1.eq_ignore_ascii_case(b"UTF16LE-BOM")
                || cfg!(all(target_os = "linux", target_endian = "little"));
            if data.starts_with(b"\xff\xfe") != little {
                return Err(Error::invalid(format!(
                    "encoding '{}' from {} to UTF-8 and back is not the same",
                    String::from_utf8_lossy(path),
                    String::from_utf8_lossy(self.1)
                )));
            }
        }
        *data = text.into_bytes();
        Ok(())
    }
}
