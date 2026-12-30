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
    pub(super) fn render<'v>(&self, source: &Source, name: &[u8], input: Option<&'v [u8]>) -> Result<Row<'v>> {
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
        match convert(args.kind, input, false) {
            Ok(v) => Ok(Row::Value(Some(v))),
            Err(_) if self.list => Ok(Row::Skip),
            Err(_) => {
                let value = String::from_utf8_lossy(input.unwrap_or_default());
                if args.kind == Some(Kind::Expiry) {
                    return Err(Error::invalid(format!("'{value}' for '{key}' is not a valid timestamp")));
                }
                if args.kind == Some(Kind::Bool) {
                    return Err(Error::invalid(format!("bad boolean config value '{value}' for '{key}'")));
                }
                let file = self.path(source).map_or_else(String::new, |p| format!(" in file {}", p.display()));
                Err(Error::invalid(format!("bad numeric config value '{value}' for '{key}'{file}: invalid unit")))
            }
        }
    }
}
