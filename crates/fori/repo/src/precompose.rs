use crate::Config;
use fori_core::Result;
use std::{borrow::Cow, ffi::OsString, os::unix::ffi::OsStrExt};

/// Convert filesystem spellings at input boundaries only. Index and tree
/// names are already repository bytes and must never be rewritten.
#[derive(Clone, Copy)]
pub struct Precompose(bool);
impl Precompose {
    pub fn new(config: &Config) -> Result<Self> {
        Ok(Self(cfg!(target_os = "macos") && config.boolean("core.precomposeunicode", false)?))
    }
    pub fn name<'a>(self, name: &'a [u8], scratch: &'a mut String) -> &'a [u8] {
        if !self.0 || name.is_ascii() {
            return name;
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = scratch;
            name
        }
        #[cfg(target_os = "macos")]
        {
            let Ok(text) = std::str::from_utf8(name) else { return name };
            // UTF-8-MAC to UTF-8 composes adjacent pairs, without the
            // decomposition and reordering stages of NFC. Keep singletons
            // (including CJK compatibility ideographs) as spelled. Apple's
            // composition table predates Balinese and supplementary pairs.
            let mut chars = text.char_indices();
            let Some((_, mut last)) = chars.next() else { return name };
            let mut changed = false;
            for (i, c) in chars {
                if let Some(combined) = unicode_normalization::char::compose(last, c)
                    && !matches!(combined,'\u{1b00}'..='\u{1b7f}'|'\u{10000}'..)
                {
                    if !changed {
                        scratch.clear();
                        scratch.push_str(&text[..i - last.len_utf8()]);
                        changed = true;
                    }
                    last = combined;
                } else {
                    if changed {
                        scratch.push(last)
                    }
                    last = c;
                }
            }
            if !changed {
                return name;
            }
            scratch.push(last);
            scratch.as_bytes()
        }
    }
}

pub fn precompose_args<'a>(config: &Config, args: &'a [OsString]) -> Result<Cow<'a, [OsString]>> {
    let policy = Precompose::new(config)?;
    let mut result = Cow::Borrowed(args);
    if policy.0 {
        let mut scratch = String::new();
        for (i, arg) in args.iter().enumerate() {
            let name = policy.name(arg.as_bytes(), &mut scratch);
            if name != arg.as_bytes() {
                result.to_mut()[i] = std::ffi::OsStr::from_bytes(name).to_owned()
            }
        }
    }
    Ok(result)
}
