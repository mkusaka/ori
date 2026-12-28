use fori_core::{Error, Result};
use fori_repo::{Attribute, Resolved};

#[derive(Clone, Copy)]
enum Order {
    Bom,
    Little,
    Big,
}
impl Order {
    fn input<'a>(self, bytes: &'a [u8], le: &[u8], be: &[u8]) -> Result<(bool, &'a [u8])> {
        let bom = bytes.starts_with(le) || bytes.starts_with(be);
        match self {
            Self::Bom if bom => Ok((bytes.starts_with(le), &bytes[le.len()..])),
            Self::Little if !bom => Ok((true, bytes)),
            Self::Big if !bom => Ok((false, bytes)),
            _ => Err(Error::invalid("missing or prohibited byte order mark")),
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
pub(crate) struct Encoding(Codec);
fn malformed() -> Error {
    Error::invalid("invalid working-tree-encoding data")
}
impl Encoding {
    pub(crate) fn select(attrs: &Resolved<'_>) -> Result<Self> {
        let name = match attrs.get(b"working-tree-encoding") {
            Attribute::Unspecified | Attribute::Unset => return Ok(Self(Codec::Utf8)),
            Attribute::Set => return Err(Error::invalid("missing working-tree-encoding value")),
            Attribute::Value(v) => v,
        };
        let mut buf = [0; 16];
        let label = buf.get_mut(..name.len()).ok_or_else(|| Error::unsupported("working-tree-encoding"))?;
        label.copy_from_slice(name);
        label.make_ascii_uppercase();
        Ok(Self(match &*label {
            b"" | b"UTF8" | b"UTF-8" => Codec::Utf8,
            b"ASCII" | b"US-ASCII" => Codec::Ascii,
            b"ISO-8859-1" | b"LATIN1" => Codec::Latin1,
            b"UTF16" | b"UTF-16" | b"UTF16LE-BOM" | b"UTF-16LE-BOM" => Codec::Utf16(Order::Bom),
            b"UTF16LE" | b"UTF-16LE" => Codec::Utf16(Order::Little),
            b"UTF16BE" | b"UTF-16BE" => Codec::Utf16(Order::Big),
            b"UTF32" | b"UTF-32" => Codec::Utf32(Order::Bom),
            b"UTF32LE" | b"UTF-32LE" => Codec::Utf32(Order::Little),
            b"UTF32BE" | b"UTF-32BE" => Codec::Utf32(Order::Big),
            _ => return Err(Error::unsupported("working-tree-encoding")),
        }))
    }
    pub(crate) fn encode(self, data: &mut Vec<u8>) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let text = match self.0 {
            Codec::Utf8 => return Ok(()),
            Codec::Ascii => return if data.is_ascii() { Ok(()) } else { Err(malformed()) },
            Codec::Latin1 => data.iter().copied().map(char::from).collect::<String>(),
            Codec::Utf16(order) => {
                let (little, bytes) = order.input(data, b"\xff\xfe", b"\xfe\xff")?;
                let (pairs, tail) = bytes.as_chunks::<2>();
                if !tail.is_empty() {
                    return Err(malformed());
                }
                let units = pairs.iter().map(|p| if little { u16::from_le_bytes(*p) } else { u16::from_be_bytes(*p) });
                char::decode_utf16(units).collect::<std::result::Result<String, _>>().map_err(|_| malformed())?
            }
            Codec::Utf32(order) => {
                let (little, bytes) = order.input(data, b"\xff\xfe\0\0", b"\0\0\xfe\xff")?;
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
        *data = text.into_bytes();
        Ok(())
    }
}
