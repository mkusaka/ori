//! Verify original object bytes, not the recoded message passed to pretty.
use crate::{Context, colour::Palette, output_error, signature, verify_signature};
use fori_core::{HashKind, Id, Result};
use fori_history::{Commit, Tag};
use std::io::Write;

mod details;
pub(crate) use details::{Details, Fields};

fn ready(ctx: &Context<'_>, payload: &[u8], armor: &[u8]) -> Result<bool> {
    signature::check_verification(ctx)?;
    fori_history::check_armor(armor)?;
    if !fori_history::has_signer(payload) {
        return Ok(false);
    }
    if armor.starts_with(b"-----BEGIN SSH SIGNATURE-----")
        && ctx.repo.config.get("gpg.ssh.allowedsignersfile").is_none()
    {
        eprintln!("error: gpg.ssh.allowedSignersFile needs to be configured and exist for ssh signature verification");
        return Ok(false);
    }
    Ok(true)
}

// A verifier that could not start has no display status. Never mask other I/O failures.
fn unavailable(error: fori_core::Error) -> Result<()> {
    let fori_core::Reason::Io { action: "start", path, source } = error.reason() else { return Err(error) };
    if !matches!(source.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied) {
        return Err(error);
    }
    let message = source.to_string();
    let reason = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
    if path.components().count() > 1 {
        eprintln!("fatal: cannot exec '{}': {reason}", path.display());
    } else {
        eprintln!("error: cannot run {}: {reason}", path.display());
    }
    Ok(())
}

fn report(
    ctx: &Context<'_>,
    color: &Palette,
    payload: &[u8],
    armor: &[u8],
    time: u64,
    mut message: Vec<u8>,
    out: &mut Vec<u8>,
) -> Result<()> {
    let good = if armor.is_empty() {
        false
    } else if !ready(ctx, payload, armor)? {
        message.extend_from_slice(b"No signature\n");
        false
    } else {
        match signature::verify_to(ctx, payload, armor, time, &mut message) {
            Ok(good) => good,
            Err(error) => {
                unavailable(error)?;
                false
            }
        }
    };
    let code = if good { color.slot("frag", b"\x1b[36m") } else { color.slot("whitespace", b"\x1b[41m") };
    for line in message.split_inclusive(|&b| b == b'\n') {
        out.extend_from_slice(code);
        out.extend_from_slice(line.strip_suffix(b"\n").unwrap_or(line));
        out.extend_from_slice(color.reset());
        if line.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
    Ok(())
}

pub(super) fn show<H: HashKind>(
    ctx: &Context<'_>,
    color: &Palette,
    id: Id<H>,
    raw: &[u8],
    out: &mut Vec<u8>,
) -> Result<()> {
    let commit = Commit::<H>::parse(raw)?;
    if commit.signatures().next().is_some() {
        let mut payload = Vec::new();
        let mut armor = Vec::new();
        verify_signature::split_commit(&commit, raw, &mut payload, &mut armor)?;
        if !armor.is_empty() {
            report(ctx, color, &payload, &armor, commit.time, Vec::new(), out)?;
        }
    }
    for header in commit.headers().filter(|h| h.bytes.starts_with(b"mergetag ")) {
        let mut content = Vec::new();
        for line in header.bytes.split_inclusive(|&b| b == b'\n') {
            if let Some(s) = line.strip_prefix(b"mergetag ").or_else(|| line.strip_prefix(b" ")) {
                content.extend_from_slice(s);
            }
        }
        let tag = Tag::<H>::parse(&content)?;
        let shallow = std::fs::read(ctx.repo.layout.common_dir.join("shallow"))
            .is_ok_and(|bytes| bytes.split(|&b| b == b'\n').any(|line| line == id.hex().as_bytes()));
        let index = if shallow { None } else { commit.parents().position(|p| p == tag.target) };
        let mut message = Vec::new();
        match index {
            Some(1) if commit.parents().count() == 2 => {
                message.extend_from_slice(b"merged tag '");
                message.extend_from_slice(tag.name);
                message.extend_from_slice(b"'\n");
            }
            Some(i) => {
                write!(message, "parent #{}, tagged '", i + 1).map_err(output_error)?;
                message.extend_from_slice(tag.name);
                message.extend_from_slice(b"'\n");
            }
            None => {
                message.extend_from_slice(b"tag ");
                message.extend_from_slice(tag.name);
                writeln!(message, " names a non-parent {}", tag.target).map_err(output_error)?;
            }
        }
        let mut unsigned = Vec::new();
        let (payload, armor) = verify_signature::split_tag(&tag, &content, &mut unsigned)?;
        report(ctx, color, payload, armor, tag.time, message, out)?;
    }
    Ok(())
}
