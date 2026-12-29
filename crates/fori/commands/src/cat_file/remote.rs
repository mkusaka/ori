use super::{Batch, Field};
use crate::{
    Context, output_error,
    transfer::{self, source::Peer},
};
use fori_core::{Error, HashKind, Id, Result};
use std::{ffi::OsStr, io::Write, os::unix::ffi::OsStrExt};

impl Batch<'_> {
    pub(super) fn remote<H: HashKind>(&self, ctx: &mut Context<'_>, input: &[u8]) -> Result<()> {
        // Limits from Git builtin/cat-file.c, MAX_REMOTE_OBJ_INFO_LINE and MAX_ALLOWED_OBJ_LIMIT.
        if input.len() >= 8192 + 10000 * 65 {
            return Err(Error::invalid("remote-object-info command too long"));
        }
        let words = crate::alias::split(input)?;
        let Some((name, args)) = words.split_first() else {
            return Err(Error::invalid("must supply valid remote when using remote-object-info"));
        };
        if args.is_empty() {
            return Err(Error::invalid("remote-object-info requires objects"));
        }
        if args.len() > 10000 {
            return Err(Error::invalid("remote-object-info supports at most 10000 objects"));
        }
        let ids = args.iter().map(|arg| parse::<H>(arg)).collect::<Result<Vec<_>>>()?;
        let config = &ctx.repo.config;
        if matches!(config.get("protocol.version"), Some(b"0" | b"1")) {
            return Err(Error::invalid("object-info requires protocol v2"));
        }
        // The batch has already consumed its request. Transport failures are terminal
        // protocol errors, not permission to replay the input through another client.
        let remote = transfer::config::fetch_remote(config, Some(&ctx.repo.layout), Some(name.as_bytes()))
            .map_err(batch_error)?;
        let Peer::Wire(peer) = transfer::open_remote(config, &ctx.cwd, &remote).map_err(batch_error)? else {
            return Err(Error::invalid("object-info requires protocol v2"));
        };
        let rows = peer.object_info(&ids).map_err(|e| Error::invalid(e.to_string()))?;
        let mut line = Vec::new();
        for (id, row) in ids.iter().zip(rows) {
            line.clear();
            if let Some((kind, size)) = row {
                for field in &self.format {
                    match field {
                        Field::Text(text) => line.extend_from_slice(text),
                        Field::Name => line.extend_from_slice(id.hex().as_bytes()),
                        Field::Type => line.extend_from_slice(kind.name().as_bytes()),
                        Field::Size => write!(line, "{size}").map_err(output_error)?,
                        Field::Disk | Field::Base | Field::ObjectMode | Field::Rest => (),
                    }
                }
            } else {
                write!(line, "{id} missing").map_err(output_error)?;
            }
            line.push(self.output);
            ctx.out.write_all(&line).map_err(output_error)?;
        }
        Ok(())
    }
}

fn parse<H: HashKind>(arg: &OsStr) -> Result<Id<H>> {
    let bytes = arg.as_bytes();
    let width = H::LEN.saturating_mul(2);
    if (4..width).contains(&bytes.len()) && bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err(Error::invalid(format!(
            "remote-object-info does not support short oids, {width} characters required"
        )));
    }
    Id::from_hex(bytes).ok_or_else(|| Error::invalid(format!("not a valid object name '{}'", arg.to_string_lossy())))
}

fn batch_error(e: Error) -> Error {
    match e.reason() {
        fori_core::Reason::Unsupported(what) => Error::invalid(format!("cannot query remote object info: {what}")),
        _ => e,
    }
}
