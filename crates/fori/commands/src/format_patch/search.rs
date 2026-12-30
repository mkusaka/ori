use super::{Context, Error, HashKind, Result};
use crate::log::{MessageFilter, MessageQuery, notes::Source};
use fori_core::Id;
use fori_odb::ObjectStore;
use std::borrow::Cow;

pub(super) fn compile(ctx: &Context<'_>, args: &[Cow<'_, [u8]>]) -> Result<Option<MessageFilter>> {
    if let [word] = args
        && let Some(pattern) = word.strip_prefix(b"--grep=")
    {
        return MessageFilter::messages(ctx, &[pattern]);
    }
    let mut query = MessageQuery::default();
    let mut invert = false;
    for word in args {
        if word.starts_with(b"--grep-reflog=") {
            return Err(Error::invalid("the option '--grep-reflog' requires '--walk-reflogs'"));
        }
        invert |= word.as_ref() == b"--invert-grep";
        if !query.option(word) {
            return Err(Error::unsupported("format-patch search option"));
        }
    }
    // Inverted grep excludes any body hit, even with --all-match.
    if invert {
        query.option(b"--no-all-match");
    }
    query.compile(ctx, false)
}

pub(super) struct Search<'a, H: HashKind> {
    pub(super) filter: Option<&'a MessageFilter>,
    notes: Vec<Source<H>>,
    recode: Option<&'a crate::log::Encoding>,
    store: &'a ObjectStore<H>,
    plain: crate::pretty::Format,
    message: Vec<u8>,
    scratch: Vec<u8>,
}

impl<'a, H: HashKind> Search<'a, H> {
    pub(super) fn new(
        ctx: &Context<'_>,
        opts: &'a super::Mail<'_>,
        store: &'a ObjectStore<H>,
        recode: Option<&'a crate::log::Encoding>,
    ) -> Result<Self> {
        Ok(Self {
            filter: opts.filter.as_ref(),
            notes: opts.comparison.notes.resolve(ctx, store)?,
            recode,
            store,
            plain: Default::default(),
            message: Vec::new(),
            scratch: Vec::new(),
        })
    }

    // Keep original bytes for matching even when a note cannot be sent in the requested charset.
    fn collect(&mut self, id: Id<H>, message: Option<&[u8]>, strict: bool) -> Result<()> {
        let mut budget = crate::bounded::Budget::new(super::SERIES_BYTES);
        self.message.clear();
        if let Some(body) = message {
            budget.charge(body.len())?;
            self.message.extend_from_slice(body);
        }
        for source in &mut self.notes {
            let start = self.message.len();
            source.append(self.store, id, message.is_some(), &mut self.scratch, &mut self.message)?;
            if let Some(encoding) = self.recode {
                let note = &self.message[start..];
                // The display heading contains a ref name, not UTF-8 note content.
                let heading =
                    if message.is_some() { 0 } else { note.windows(2).position(|w| w == b":\n").map_or(0, |i| i + 2) };
                let text = &note[heading..];
                if !text.is_ascii() {
                    if !std::ptr::eq(encoding.convert(None, text, &mut self.scratch)?, text) {
                        self.message.truncate(start + heading);
                        self.message.extend_from_slice(&self.scratch);
                    } else if strict {
                        return Err(Error::unsupported("unconvertible patch note"));
                    }
                }
            }
            budget.charge(self.message.len().saturating_sub(start))?;
        }
        Ok(())
    }

    pub(super) fn display(&mut self, id: Id<H>, strict: bool) -> Result<&[u8]> {
        if self.notes.is_empty() {
            return Ok(&[]);
        }
        self.collect(id, None, strict)?;
        Ok(&self.message)
    }

    pub(super) fn matches(&mut self, id: Id<H>, raw: &[u8], message: &[u8]) -> Result<bool> {
        let Some(filter) = self.filter else { return Ok(true) };
        let body = if self.notes.is_empty() {
            message
        } else {
            self.collect(id, Some(message), false)?;
            &self.message
        };
        filter.matches(raw, body, &self.plain, &mut self.scratch)
    }
}
