//! Display-only signature fields. Trust decisions stay in signature::verify_status.
use crate::{Context, signature, verify_signature};
use fori_core::{Error, HashKind, Result};
use fori_history::Commit;

// One record can be rendered in several pieces separated by reflog fields.
pub(crate) struct Fields<'a, 'ctx> {
    ctx: &'a Context<'ctx>,
    raw: &'a [u8],
    details: Option<Details>,
}

impl<'a, 'ctx> Fields<'a, 'ctx> {
    pub(crate) fn new(ctx: &'a Context<'ctx>, raw: &'a [u8]) -> Self {
        Self { ctx, raw, details: None }
    }

    pub(crate) fn get<H: HashKind>(&mut self) -> Result<&Details> {
        Ok(match &mut self.details {
            Some(details) => details,
            slot => slot.insert(Details::read::<H>(self.ctx, self.raw, true)?),
        })
    }
}

#[derive(Default)]
pub(crate) struct Details {
    result: Option<u8>,
    trust: Vec<u8>,
    key: Vec<u8>,
    signer: Vec<u8>,
    fingerprint: Vec<u8>,
    primary: Vec<u8>,
    message: Vec<u8>,
}
impl Details {
    pub(crate) fn field(&self, c: u8, out: &mut Vec<u8>) -> Result<()> {
        let value: &[u8] = match c {
            b'?' => {
                out.push(self.result.unwrap_or(b'N'));
                return Ok(());
            }
            b'T' if self.trust.is_empty() => b"undefined",
            b'T' => &self.trust,
            b'K' => &self.key,
            b'S' => &self.signer,
            b'F' => &self.fingerprint,
            b'P' => &self.primary,
            b'G' => &self.message,
            _ => return Err(Error::unsupported("signature placeholder")),
        };
        out.extend_from_slice(value);
        Ok(())
    }
    fn status(&mut self, line: &[u8]) -> Option<()> {
        let Some(status) = line.strip_prefix(b"[GNUPG:] ") else { return Some(()) };
        let mut parts = status.splitn(3, |&b| b == b' ');
        let code = parts.next()?;
        if let Some(level) = code.strip_prefix(b"TRUST_") {
            signature::Trust::parse(level)?;
            self.trust = level.to_ascii_lowercase();
            return Some(());
        }
        if code == b"VALIDSIG" {
            self.fingerprint = parts.next().unwrap_or_default().to_vec();
            self.primary = parts.next().unwrap_or_default().split(|&b| b == b' ').nth(8).unwrap_or_default().to_vec();
            return Some(());
        }
        let result = match code {
            b"GOODSIG" => b'G',
            b"BADSIG" => b'B',
            b"EXPSIG" => b'X',
            b"EXPKEYSIG" => b'Y',
            b"REVKEYSIG" => b'R',
            b"ERRSIG" => b'E',
            _ => return Some(()),
        };
        // Exclusive statuses from multiple signatures cannot identify one signer.
        if self.result.replace(result).is_some() {
            return None;
        }
        self.key = parts.next().unwrap_or_default().to_vec();
        if result != b'E' {
            self.signer = parts.next().unwrap_or_default().to_vec();
        }
        Some(())
    }
    fn ssh(&mut self) {
        self.result = Some(b'B');
        self.trust = b"never".to_vec();
        let line = self.message.split(|&b| b == b'\n').next().unwrap_or_default();
        let Some(rest) = line.strip_prefix(b"Good \"git\" signature ") else { return };
        // The principal itself may contain " with ".
        let key = if let Some(principal) = rest.strip_prefix(b"for ")
            && let Some(n) = principal.windows(6).rposition(|part| part == b" with ")
        {
            self.trust = b"fully".to_vec();
            self.signer = principal[..n].to_vec();
            &principal[n..]
        } else if let Some(key) = rest.strip_prefix(b"with ") {
            self.trust.clear();
            key
        } else {
            return;
        };
        let Some(n) = key.windows(4).position(|part| part == b"key ") else { return };
        self.result = Some(if self.trust.is_empty() { b'U' } else { b'G' });
        self.fingerprint = key[n + 4..].to_vec();
        self.key.clone_from(&self.fingerprint);
    }
    pub(crate) fn read<H: HashKind>(ctx: &Context<'_>, raw: &[u8], message: bool) -> Result<Self> {
        let commit = Commit::<H>::parse(raw)?;
        let mut details = Self::default();
        if !commit.signatures().any(|(format, _)| format == H::FORMAT) {
            return Ok(details);
        }
        let mut payload = Vec::new();
        let mut armor = Vec::new();
        verify_signature::split_commit(&commit, raw, &mut payload, &mut armor)?;
        if armor.is_empty() || !super::ready(ctx, &payload, &armor)? {
            return Ok(details);
        }
        let mut status = Vec::new();
        let mut diagnostic = Vec::new();
        let result = if message {
            signature::verify_details(ctx, &payload, &armor, commit.time, &mut status, &mut diagnostic)
        } else {
            signature::verify_status(ctx, &payload, &armor, commit.time, true, &mut status).map(|_| ())
        };
        if let Err(error) = result {
            super::unavailable(error)?;
            return Ok(details);
        }
        if armor.starts_with(b"-----BEGIN SSH SIGNATURE-----") {
            details.message = status;
            details.ssh();
        } else {
            if status.split(|&b| b == b'\n').try_for_each(|line| details.status(line)).is_none() {
                details = Self { result: Some(b'E'), trust: details.trust, ..Self::default() };
            }
            if details.result == Some(b'G') && matches!(details.trust.as_slice(), b"" | b"undefined" | b"never") {
                details.result = Some(b'U');
            }
            details.message = diagnostic;
        }
        Ok(details)
    }
}
