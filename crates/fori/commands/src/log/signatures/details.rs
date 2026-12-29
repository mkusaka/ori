//! Display-only signature fields. Trust decisions stay in signature::verify_status.
use crate::{Context, signature, verify_signature};
use fori_core::{Error, HashKind, Result};
use fori_history::Commit;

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
    fn status(&mut self, line: &[u8]) {
        let Some(status) = line.strip_prefix(b"[GNUPG:] ") else { return };
        let mut parts = status.splitn(3, |&b| b == b' ');
        let Some(code) = parts.next() else { return };
        if let Some(level) = code.strip_prefix(b"TRUST_") {
            self.trust = level.to_ascii_lowercase();
            return;
        }
        if code == b"VALIDSIG" {
            self.fingerprint = parts.next().unwrap_or_default().to_vec();
            self.primary = parts.next().unwrap_or_default().split(|&b| b == b' ').nth(8).unwrap_or_default().to_vec();
            return;
        }
        let result = match code {
            b"GOODSIG" => b'G',
            b"BADSIG" => b'B',
            b"EXPSIG" => b'X',
            b"EXPKEYSIG" => b'Y',
            b"REVKEYSIG" => b'R',
            b"ERRSIG" => b'E',
            _ => return,
        };
        self.result = Some(result);
        self.key = parts.next().unwrap_or_default().to_vec();
        if result != b'E' {
            self.signer = parts.next().unwrap_or_default().to_vec();
        }
    }
    fn ssh(&mut self, good: bool) {
        let line = self.message.split(|&b| b == b'\n').next().unwrap_or_default();
        let Some(rest) = line.strip_prefix(b"Good \"git\" signature ") else { return };
        self.result = Some(if good { b'G' } else { b'U' });
        if good {
            self.trust = b"fully".to_vec();
        }
        if let Some(principal) = rest.strip_prefix(b"for ")
            && let Some(n) = principal.windows(6).position(|pair| pair == b" with ")
        {
            self.signer = principal[..n].to_vec();
        }
        self.fingerprint = rest.rsplit(|&b| b == b' ').next().unwrap_or_default().to_vec();
        self.key.clone_from(&self.fingerprint);
    }
    pub(crate) fn read<H: HashKind>(ctx: &Context<'_>, raw: &[u8], message: bool) -> Result<Self> {
        let commit = Commit::<H>::parse(raw)?;
        let mut details = Self::default();
        let mut payload = Vec::new();
        let mut armor = Vec::new();
        verify_signature::split_commit(&commit, raw, &mut payload, &mut armor)?;
        if armor.is_empty() {
            return Ok(details);
        }
        details.result = Some(b'E');
        let mut status = Vec::new();
        let good = signature::verify_status(ctx, &payload, &armor, commit.time, true, &mut status)?;
        if armor.starts_with(b"-----BEGIN SSH SIGNATURE-----") {
            details.message = status;
            details.ssh(good);
        } else {
            for line in status.split(|&b| b == b'\n') {
                details.status(line);
            }
            if details.result == Some(b'G') && matches!(details.trust.as_slice(), b"undefined" | b"never") {
                details.result = Some(b'U');
            }
            if message {
                signature::verify_to(ctx, &payload, &armor, commit.time, &mut details.message)?;
            }
        }
        Ok(details)
    }
}
