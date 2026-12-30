use super::{Output, Source, convert};
use crate::config::args::Kind;
use fori_core::{Error, Result};
use std::borrow::Cow;

pub(super) enum Row<'v> {
    Skip,
    Value(Option<Cow<'v, [u8]>>),
}

impl Output<'_, '_> {
    // A skipped entry must contribute neither origin/scope nor a replacement for a previous match.
    pub(super) fn render<'v>(&self, source: Option<&Source>, name: &[u8], input: Option<&'v [u8]>) -> Result<Row<'v>> {
        let args = self.args;
        if args.only_names || args.kind.is_none() && !args.color {
            return Ok(Row::Value(input.map(Cow::Borrowed)));
        }
        let key = String::from_utf8_lossy(name);
        if args.kind == Some(Kind::Path) || args.color {
            let Some(raw) = input else {
                if self.list {
                    if !args.color {
                        eprintln!("error: missing value for '{key}'");
                    }
                    return Ok(Row::Skip);
                }
                return Err(Error::invalid(format!("missing value for '{key}'")));
            };
            if args.color {
                return match crate::colour::parse(raw) {
                    Ok(v) => Ok(Row::Value(Some(Cow::Owned(v)))),
                    Err(_) if self.list => Ok(Row::Skip),
                    Err(_) => Err(Error::invalid(format!("invalid color value: {}", String::from_utf8_lossy(raw)))),
                };
            }
            return Ok(match crate::config::path_value(self.cwd, raw)? {
                Some(path) => Row::Value(Some(path)),
                None => Row::Skip,
            });
        }
        if args.kind == Some(Kind::Expiry) {
            let raw = input.unwrap_or_default();
            let Some(seconds) = crate::config::expiry::parse(raw) else {
                if self.list {
                    return Ok(Row::Skip);
                }
                let value = String::from_utf8_lossy(raw);
                return Err(Error::invalid(format!("'{value}' for '{key}' is not a valid timestamp")));
            };
            return Ok(Row::Value(Some(Cow::Owned(seconds.to_string().into_bytes()))));
        }
        let origin = || {
            let Some(source) = source else { return String::new() };
            if let Some(path) = self.path(source) {
                return format!(" in file {}", path.display());
            }
            match args.location {
                crate::config::Location::File(b"-") => " in standard input".to_owned(),
                crate::config::Location::Blob(blob) => format!(" in blob {}", String::from_utf8_lossy(blob)),
                _ => String::new(),
            }
        };
        match convert(args.kind, input, name, origin) {
            Ok(v) => Ok(Row::Value(Some(v))),
            Err(_) if self.list => Ok(Row::Skip),
            Err(error) => Err(error),
        }
    }
}
