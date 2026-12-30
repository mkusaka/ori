//! Ref-filter signature sorting uses display fields, not a trust decision.
use crate::{Context, log::signatures::Details};
use fori_core::{HashKind, Result};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Signatures {
    checked: bool,
    // A tag and its synthetic ^{} row share a name start but have distinct ends.
    values: HashMap<(usize, usize, u8), Vec<u8>>,
}

impl Signatures {
    fn details<H: HashKind>(&mut self, ctx: &Context<'_>, raw: &[u8], message: bool) -> Result<Details> {
        if !self.checked {
            let commit = fori_history::Commit::<H>::parse(raw)?;
            if !commit.signatures().any(|(format, _)| format == H::FORMAT) {
                return Ok(Details::default());
            }
            crate::signature::check_verification(ctx)?;
            self.checked = true;
        }
        Details::read::<H>(ctx, raw, message)
    }

    pub(super) fn record<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        raw: &[u8],
        end: usize,
        view: usize,
        codes: &[u8],
    ) -> Result<()> {
        // One verification per row, including when both status and text are requested.
        let details = self.details::<H>(ctx, raw, codes.contains(&b'G'))?;
        for &code in codes {
            let mut value = Vec::new();
            details.field(code, &mut value)?;
            // ref-filter copies verifier output as a C string, not a raw object field.
            if let Some(n) = memchr::memchr(0, &value) {
                value.truncate(n);
            }
            self.values.insert((end, view, code), value);
        }
        Ok(())
    }

    pub(super) fn get(&self, end: usize, deref: bool, code: Option<u8>) -> &[u8] {
        code.and_then(|c| self.values.get(&(end, usize::from(deref), c))).map_or(&[], Vec::as_slice)
    }
}
