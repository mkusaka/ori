use fori_core::{Error, Result};
use std::borrow::Cow;

pub(crate) struct Encoding {
    label: Vec<u8>,
    codec: Codec,
}

#[derive(Clone, Copy)]
enum Codec {
    Utf8,
    Latin1,
    Ascii,
    Legacy(&'static encoding_rs::Encoding),
    Original,
}

impl Codec {
    fn named(label: &[u8]) -> Self {
        let is = |s: &[u8]| label.eq_ignore_ascii_case(s);
        // The web encoding standard aliases both ASCII and Latin-1 to
        // Windows-1252. Git uses the narrower character sets instead.
        if is(b"utf-8") || is(b"utf8") {
            Self::Utf8
        } else if is(b"iso-8859-1") || is(b"latin1") || is(b"iso8859-1") || is(b"iso_8859-1") {
            Self::Latin1
        } else if is(b"ascii") || is(b"us-ascii") {
            Self::Ascii
        } else if is(b"eucjp") {
            Self::Legacy(encoding_rs::EUC_JP)
        } else if let Some(codec) = encoding_rs::Encoding::for_label_no_replacement(label)
            // ISO-2022-JP shifts back to ASCII for Git's header delimiters.
            && (codec.is_ascii_compatible() || codec == encoding_rs::ISO_2022_JP)
        {
            Self::Legacy(codec)
        } else {
            Self::Original
        }
    }

    fn decode(self, raw: &[u8]) -> Option<Cow<'_, str>> {
        match self {
            Self::Original => None,
            Self::Ascii if !raw.is_ascii() => None,
            Self::Latin1 if !raw.is_ascii() => Some(Cow::Owned(raw.iter().copied().map(char::from).collect())),
            Self::Legacy(codec) => codec.decode_without_bom_handling_and_without_replacement(raw),
            _ => std::str::from_utf8(raw).ok().map(Cow::Borrowed),
        }
    }

    fn encode(self, text: &str) -> Option<Cow<'_, [u8]>> {
        match self {
            Self::Original => None,
            Self::Ascii if !text.is_ascii() => None,
            Self::Latin1 if !text.is_ascii() => {
                text.chars().map(|c| u8::try_from(c).ok()).collect::<Option<Vec<_>>>().map(Cow::Owned)
            }
            Self::Legacy(codec) => {
                let (bytes, _, errors) = codec.encode(text);
                (!errors).then_some(bytes)
            }
            _ => Some(Cow::Borrowed(text.as_bytes())),
        }
    }
}

#[test]
fn unrepresentable_commit_keeps_header_and_message() -> Result<()> {
    let raw = b"encoding ISO-8859-2\n\n\xb3\xf3d\xbc\n";
    for label in [b"ISO-8859-1".as_slice(), b"windows-1252"] {
        assert_eq!(Encoding::parse(label)?.convert(Some(b"ISO-8859-2"), raw, &mut Vec::new())?, raw);
    }
    Ok(())
}

impl Encoding {
    pub(crate) const UTF8: Self = Self { label: Vec::new(), codec: Codec::Utf8 };

    pub(crate) fn configured(config: &fori_repo::Config) -> Result<Self> {
        Self::parse(
            config.get("i18n.logoutputencoding").or_else(|| config.get("i18n.commitencoding")).unwrap_or(b"UTF-8"),
        )
    }
    pub(crate) fn parse(value: &[u8]) -> Result<Self> {
        if value.contains(&0) {
            return Err(Error::invalid("invalid encoding name"));
        }
        Ok(Self { label: value.to_vec(), codec: Codec::named(value) })
    }

    pub(super) fn note<'a>(&self, raw: &'a [u8]) -> Option<Cow<'a, [u8]>> {
        if matches!(self.codec, Codec::Original | Codec::Utf8) {
            return None;
        }
        let bytes = raw.split(|&b| b == 0).next()?;
        self.codec.encode(std::str::from_utf8(bytes).ok()?)
    }

    /// User formats measure columns in UTF-8 before converting the rendered text.
    pub(crate) fn pretty_input<'a>(
        &self,
        custom: bool,
        source: Option<&[u8]>,
        raw: &'a [u8],
        buf: &'a mut Vec<u8>,
    ) -> Result<&'a [u8]> {
        if custom { Self::UTF8.convert(source, raw, buf) } else { self.convert(source, raw, buf) }
    }

    pub(crate) fn recode_pretty(&self, out: &mut Vec<u8>, start: usize) {
        if matches!(self.codec, Codec::Original | Codec::Utf8) {
            return;
        }
        if let Some(field) = out.get(start..)
            && !field.is_ascii()
            && let Ok(text) = std::str::from_utf8(field)
            && let Some(Cow::Owned(encoded)) = self.codec.encode(text)
        {
            out.truncate(start);
            out.extend_from_slice(&encoded);
        }
    }

    pub(crate) fn convert<'a>(&self, source: Option<&[u8]>, raw: &'a [u8], buf: &'a mut Vec<u8>) -> Result<&'a [u8]> {
        if matches!(self.codec, Codec::Original) || source.is_none() && matches!(self.codec, Codec::Utf8) {
            return Ok(raw);
        }
        let from = Codec::named(source.unwrap_or(b"UTF-8"));
        // Failed conversions retain the entire original object, including its
        // declared encoding. Never introduce replacement characters or NCRs.
        let Some(text) = from.decode(raw) else { return Ok(raw) };
        let Some(bytes) = self.codec.encode(&text) else { return Ok(raw) };
        buf.clear();
        let mut rest = bytes.as_ref();
        if source.is_some() {
            for line in bytes.split_inclusive(|&b| b == b'\n') {
                if line == b"\n" {
                    break;
                }
                if line.starts_with(b"encoding ") {
                    if !matches!(self.codec, Codec::Utf8) {
                        buf.extend_from_slice(b"encoding ");
                        buf.extend_from_slice(&self.label);
                        buf.push(b'\n');
                    }
                } else {
                    buf.extend_from_slice(line);
                }
                rest = rest.get(line.len()..).ok_or_else(|| Error::corrupt("commit encoding header"))?;
            }
        }
        buf.extend_from_slice(rest);
        Ok(buf)
    }
}
