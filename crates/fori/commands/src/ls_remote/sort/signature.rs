//! Ref-filter signature sorting uses display fields, not a trust decision.
use crate::{Context, log::signatures::Details};
use fori_core::{Error, HashKind, Result};
use fori_repo::Config;
use std::collections::HashMap;

// Git initializes the verifier at the first signed commit. An invalid
// earlier setting still prevents execution even if a later one overrides it.
fn check_config(ctx: &Context<'_>) -> Result<()> {
    for (index, (source, key, raw)) in ctx.repo.config.entries().enumerate() {
        let required = || crate::refs::required(ctx, index, source, key, raw);
        let value = match key {
            b"gpg.format" | b"gpg.mintrustlevel" => required()?,
            b"user.signingkey" | b"gpg.ssh.defaultkeycommand" => {
                required()?;
                continue;
            }
            b"gpg.program"
            | b"gpg.openpgp.program"
            | b"gpg.x509.program"
            | b"gpg.ssh.program"
            | b"gpg.ssh.allowedsignersfile"
            | b"gpg.ssh.revocationfile" => {
                let path = required()?;
                if path.starts_with(b"~") || path.starts_with(b"%(prefix)/") {
                    Config::expand_path(path)?;
                    // The verifier itself currently expands only ~/ paths.
                    if !path.starts_with(b"~/") {
                        return Err(Error::unsupported("signature verification path expansion"));
                    }
                }
                continue;
            }
            _ => continue,
        };
        let valid = if key == b"gpg.format" {
            matches!(value, b"openpgp" | b"x509" | b"ssh")
        } else {
            crate::signature::Trust::parse(value).is_some()
        };
        if !valid {
            eprintln!(
                "error: invalid value for '{}': '{}'",
                String::from_utf8_lossy(key),
                String::from_utf8_lossy(value)
            );
            return Err(crate::refs::config_error(ctx, index, source, key));
        }
    }
    Ok(())
}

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
            check_config(ctx)?;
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
