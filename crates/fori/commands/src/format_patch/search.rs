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
    pub(super) notes: Vec<Source<H>>,
    store: &'a ObjectStore<H>,
    plain: crate::pretty::Format,
    message: Vec<u8>,
    scratch: Vec<u8>,
}

impl<'a, H: HashKind> Search<'a, H> {
    pub(super) fn new(ctx: &Context<'_>, opts: &'a super::Mail<'_>, store: &'a ObjectStore<H>) -> Result<Self> {
        Ok(Self {
            filter: opts.filter.as_ref(),
            notes: opts.comparison.notes.resolve(ctx, store)?,
            store,
            plain: Default::default(),
            message: Vec::new(),
            scratch: Vec::new(),
        })
    }

    pub(super) fn matches(&mut self, id: Id<H>, raw: &[u8], message: &[u8]) -> Result<bool> {
        let Some(filter) = self.filter else { return Ok(true) };
        // Search raw note lines, never the labels or indentation added to the patch.
        let body = if self.notes.is_empty() {
            message
        } else {
            let mut budget = crate::bounded::Budget::new(super::SERIES_BYTES);
            budget.charge(message.len())?;
            self.message.clear();
            self.message.extend_from_slice(message);
            for source in &mut self.notes {
                let start = self.message.len();
                source.append(self.store, id, true, &mut self.scratch, &mut self.message)?;
                budget.charge(self.message.len().saturating_sub(start))?;
            }
            &self.message
        };
        filter.matches(raw, body, &self.plain, &mut self.scratch)
    }
}
