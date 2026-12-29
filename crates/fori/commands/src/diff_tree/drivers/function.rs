use crate::grep::pattern::{Settings, Syntax, translate};
use fori_core::{Error, Result};

pub(super) struct Function {
    key: String,
    syntax: Syntax,
    source: Vec<u8>,
}

impl Function {
    pub(super) fn new(key: &[u8], value: Option<&[u8]>) -> Result<Self> {
        let key = std::str::from_utf8(key).map_err(|_| Error::unsupported("non-UTF-8 diff driver"))?.to_owned();
        let syntax = if key.ends_with(".funcname") { Syntax::Basic } else { Syntax::Extended };
        let source = value.ok_or_else(|| Error::invalid("missing diff function pattern"))?.to_vec();
        Ok(Self { key, syntax, source })
    }

    pub(super) fn select(&self, text: &mut fori_diff::text::Workspace) -> Result<&str> {
        // The full config key cannot collide with a built-in language name.
        text.custom_driver(&self.key, || self.patterns())?;
        Ok(&self.key)
    }

    pub(super) fn patterns(&self) -> Result<Vec<String>> {
        let text = std::str::from_utf8(&self.source).map_err(|_| Error::unsupported("non-UTF-8 function pattern"))?;
        if let Some(last) = text.rsplit('\n').next().filter(|s| s.starts_with('!')) {
            return Err(Error::invalid(format!("Last expression must not be negated: {last}")));
        }
        let settings = Settings { syntax: self.syntax, ..Default::default() };
        text.split('\n')
            .map(|line| {
                let expr = line.strip_prefix('!');
                let mut translated = translate(expr.unwrap_or(line), settings)?;
                if expr.is_some() {
                    translated.insert(0, '!');
                }
                Ok(translated)
            })
            .collect()
    }
}
