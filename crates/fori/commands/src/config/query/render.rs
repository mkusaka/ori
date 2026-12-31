use super::{Output, Source, convert};
use crate::{
    ExitStatus,
    config::args::{Kind, Location},
    output_error,
};
use fori_core::{Error, Result};
use std::borrow::Cow;

fn color(name: &[u8], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let raw = input.ok_or_else(|| Error::invalid(format!("missing value for '{}'", String::from_utf8_lossy(name))))?;
    crate::colour::parse(raw)
        .map_err(|_| Error::invalid(format!("invalid color value: {}", String::from_utf8_lossy(raw))))
}

pub(super) enum Row<'v> {
    Skip,
    Value(Option<Cow<'v, [u8]>>),
}

impl Output<'_, '_> {
    pub(super) fn conversion_error(
        &self,
        config: &fori_repo::Config,
        index: usize,
        source: &Source,
        error: Error,
    ) -> Error {
        if let Some(line) = config.entry_line(index) {
            if let Some(path) = self.path(source) {
                eprintln!("error: {error}");
                return Error::invalid(format!("bad config line {line} in file {}", path.display()));
            }
            if matches!(self.args.location, Location::File(b"-")) {
                eprintln!("error: {error}");
                return Error::invalid(format!("bad config line {line} in standard input"));
            }
        }
        if source.file.is_none() && !matches!(self.args.location, Location::Blob(_)) {
            eprintln!("error: {error}");
            return Error::invalid("unable to parse command-line config");
        }
        error
    }

    // --get-color compares the slot literally, validates each match and emits no terminator.
    pub(super) fn raw_color(self, config: &fori_repo::Config, key: &[u8]) -> Result<ExitStatus> {
        let mut last = None;
        for (index, (source, name, value)) in config.entries().enumerate() {
            if name == key {
                last = Some(color(name, value).map_err(|e| self.conversion_error(config, index, source, e))?);
            }
        }
        if last.is_none()
            && let Some(default) = self.args.default
        {
            match color(key, Some(default)) {
                Ok(value) => last = Some(value),
                Err(error) => {
                    eprintln!("error: {error}\nerror: unable to parse default color value");
                    return Ok(ExitStatus::Code(255));
                }
            }
        }
        if let Some(bytes) = last {
            self.out.write_all(&bytes).map_err(output_error)?;
        }
        Ok(ExitStatus::Success)
    }

    // A skipped entry must contribute neither origin/scope nor a replacement for a previous match.
    pub(super) fn render<'v>(&self, source: Option<&Source>, name: &[u8], input: Option<&'v [u8]>) -> Result<Row<'v>> {
        let args = self.args;
        if args.only_names || args.kind.is_none() && !args.color {
            return Ok(Row::Value(input.map(Cow::Borrowed)));
        }
        let key = String::from_utf8_lossy(name);
        if args.color {
            return match color(name, input) {
                Ok(v) => Ok(Row::Value(Some(Cow::Owned(v)))),
                Err(_) if self.list => Ok(Row::Skip),
                Err(error) => Err(error),
            };
        }
        if args.kind == Some(Kind::Path) {
            let Some(raw) = input else {
                if self.list {
                    eprintln!("error: missing value for '{key}'");
                    return Ok(Row::Skip);
                }
                return Err(Error::invalid(format!("missing value for '{key}'")));
            };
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
                if input.is_none() {
                    return Err(Error::invalid(format!("missing value for '{key}'")));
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
