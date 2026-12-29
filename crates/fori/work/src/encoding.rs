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
                let path = String::from_utf8_lossy(path);
                let (constraint, problem, alternative) = if bom {
                    ("prohibited", "contains", format!("UTF-{bits}"))
                } else {
                    ("required", "is missing", format!("UTF-{bits}BE or UTF-{bits}LE (depending on the byte order)"))
                };
                eprintln!(
                    "hint: The file '{path}' {problem} a byte order mark (BOM). Please use {alternative} as working-tree-encoding."
                );
                Err(Error::invalid(format!(
                    "BOM is {constraint} in '{path}' if encoded as {}",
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
    ShiftJis,
    Utf16(Order),
    Utf32(Order),
}
pub(crate) struct Encoding<'a>(Codec, &'a [u8]);
fn malformed() -> Error {
    Error::invalid("invalid working-tree-encoding data")
}

fn shift_jis(data: &[u8], path: &[u8], label: &[u8], check: bool) -> Result<String> {
    let invalid = || {
        Error::invalid(format!(
            "failed to encode '{}' from {} to UTF-8",
            String::from_utf8_lossy(path),
            String::from_utf8_lossy(label)
        ))
    };
    // The web codec also accepts CP932 extensions. Restrict lead bytes to
    // JIS X 0208 and let the strict decoder validate trails and holes.
    let mut bytes = data.iter();
    while let Some(&lead) = bytes.next() {
        match lead {
            0..=0x7f | 0xa1..=0xdf => (),
            0x81..=0x84 | 0x88..=0x9f | 0xe0..=0xea => {
                bytes.next().ok_or_else(invalid)?;
            }
            _ => return Err(invalid()),
        }
    }
    let codec = encoding_rs::SHIFT_JIS;
    let text = codec.decode_without_bom_handling_and_without_replacement(data).ok_or_else(invalid)?;
    // Check before the bijective punctuation substitutions below, since the
    // web encoder expects its own character repertoire rather than iconv's.
    if check {
        let (encoded, _, errors) = codec.encode(&text);
        fori_core::trace::encoding("roundtrip", path, label, &[]);
        fori_core::trace::encoding("reencoded source", path, label, &encoded);
        if errors || encoded.as_ref() != data {
            return Err(Error::invalid(format!(
                "encoding '{}' from {} to UTF-8 and back is not the same",
                String::from_utf8_lossy(path),
                String::from_utf8_lossy(label)
            )));
        }
    }
    Ok(text
        .chars()
        .map(|ch| match ch {
            '\\' => '¥',
            '~' => '‾',
            '～' => '〜',
            '∥' => '‖',
            '－' => '−',
            '￠' => '¢',
            '￡' => '£',
            '￢' => '¬',
            #[cfg(target_os = "macos")]
            '―' => '—',
            other => other,
        })
        .collect())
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
                b"SHIFT-JIS" | b"SHIFT_JIS" | b"SJIS" => Codec::ShiftJis,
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
        // Git convert.c validates the BOM before tracing. A comparison
        // keeps the original bytes on error; staging must fail instead.
        let unicode = match self.0 {
            Codec::Utf16(order) => Some(order.input(data, b"\xff\xfe", b"\xfe\xff", path, self.1)),
            Codec::Utf32(order) => Some(order.input(data, b"\xff\xfe\0\0", b"\0\0\xfe\xff", path, self.1)),
            _ => None,
        };
        let (little, bytes) = match unicode {
            Some(Err(error)) if write.is_none() => {
                eprintln!("error: {error}");
                return Ok(());
            }
            Some(result) => result?,
            None => (false, data.as_slice()),
        };
        if !matches!(self.0, Codec::Utf8) {
            fori_core::trace::encoding("source", path, self.1, data);
        }
        let text = match self.0 {
            Codec::Utf8 => return Ok(()),
            Codec::Ascii => {
                if !data.is_ascii() {
                    return Err(malformed());
                }
                fori_core::trace::encoding("destination", path, b"UTF-8", data);
                return Ok(());
            }
            Codec::Latin1 => data.iter().copied().map(char::from).collect::<String>(),
            Codec::ShiftJis => {
                if data.is_ascii() && memchr::memchr2(b'\\', b'~', data).is_none() {
                    fori_core::trace::encoding("destination", path, b"UTF-8", data);
                    if write.is_some_and(|c| c.check_roundtrip(self.1)) {
                        // The ASCII subset above is identical in both directions.
                        fori_core::trace::encoding("roundtrip", path, self.1, &[]);
                    }
                    return Ok(());
                }
                shift_jis(data, path, self.1, write.is_some_and(|c| c.check_roundtrip(self.1)))?
            }
            Codec::Utf16(_) => {
                let (pairs, tail) = bytes.as_chunks::<2>();
                if !tail.is_empty() {
                    return Err(malformed());
                }
                let units = pairs.iter().map(|p| if little { u16::from_le_bytes(*p) } else { u16::from_be_bytes(*p) });
                char::decode_utf16(units).collect::<std::result::Result<String, _>>().map_err(|_| malformed())?
            }
            Codec::Utf32(_) => {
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
        fori_core::trace::encoding("destination", path, b"UTF-8", text.as_bytes());
        // Fixed-order Unicode, ASCII and Latin-1 decode bijectively. For
        // BOM-selected Unicode only byte order can change on the way back.
        if matches!(self.0, Codec::Utf16(Order::Bom) | Codec::Utf32(Order::Bom))
            && write.is_some_and(|c| c.check_roundtrip(self.1))
        {
            fori_core::trace::encoding("roundtrip", path, self.1, &[]);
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
