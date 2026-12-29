use super::{Helper, line, native, transport_error};
use fori_core::{Error, HashKind, Id, Result};
use fori_net::{
    protocol::{Depth, Reference},
    session::push::{Reports, Status, Update},
};
use std::{
    collections::{HashMap, HashSet},
    io::{self, BufReader, Seek, Write},
};

#[derive(Default)]
pub(crate) struct Controls<'a> {
    pub verbose: u8,
    pub quiet: bool,
    pub progress: Option<bool>,
    pub depth: Option<&'a Depth>,
    pub atomic: bool,
}

impl Controls<'_> {
    pub(crate) fn show_progress(&self) -> bool {
        self.progress.unwrap_or_else(|| !self.quiet && io::IsTerminal::is_terminal(&io::stderr()))
    }
}

struct Listed {
    name: Vec<u8>,
    hex: Vec<u8>,
    peeled: Option<Vec<u8>>,
}

pub(crate) struct Batch {
    helper: Helper,
    refs: Vec<Listed>,
    head: Option<Vec<u8>>,
    force: HashSet<Vec<u8>>,
}

impl Helper {
    pub(crate) fn batch(&self, push: bool) -> bool {
        !self.connect && if push { self.push } else { self.fetch }
    }
    fn option(&mut self, value: &str, required: bool) -> Result<()> {
        if !self.option {
            return if required { Err(Error::unsupported("remote helper options")) } else { Ok(()) };
        }
        writeln!(self.upload.input, "option {value}").map_err(transport_error)?;
        let mut input = BufReader::new(&mut self.upload.output);
        let reply = line(&mut input)?;
        if !input.buffer().is_empty() || reply != b"ok" && (required || reply != b"unsupported") {
            return Err(Error::unsupported("remote helper declined requested option"));
        }
        Ok(())
    }
    pub(crate) fn list(mut self, push: bool, controls: Controls<'_>) -> Result<Box<Batch>> {
        // transport-helper.c: standard_options sends the transport verbosity plus one.
        let progress = controls.show_progress();
        self.option(&format!("progress {progress}"), controls.progress.is_some())?;
        let verbosity = if controls.quiet { 0 } else { u16::from(controls.verbose) + 1 };
        self.option(&format!("verbosity {verbosity}"), verbosity != 1)?;
        if controls.atomic {
            self.option("atomic true", true)?;
        }
        if let Some(depth) = controls.depth {
            let Depth::Absolute(n) = depth else { return Err(Error::unsupported("relative helper depth")) };
            self.option(&format!("depth {n}"), true)?;
        }
        if self.object_format {
            self.option("object-format true", false)?;
        }
        self.upload.input.write_all(if push { b"list for-push\n" } else { b"list\n" }).map_err(transport_error)?;
        let mut input = BufReader::new(&mut self.upload.output);
        let mut refs: Vec<Listed> = Vec::new();
        let mut format_seen = false;
        let mut head = None;
        let mut names = HashSet::new();
        let mut remaining = 16 << 20;
        let mut rows = 0;
        loop {
            let row = line(&mut input)?;
            if row.is_empty() {
                break;
            }
            rows += 1;
            if row.len() > remaining || rows > 65536 {
                return Err(Error::invalid("oversized helper list"));
            }
            remaining -= row.len();
            let mut fields = row.split(|b| *b == b' ');
            let value = fields.next().unwrap_or_default();
            if value.starts_with(b":") {
                if value == b":object-format" {
                    if format_seen || !names.is_empty() || row != b":object-format sha1" {
                        return Err(Error::unsupported("expected one initial SHA-1 helper format"));
                    }
                    format_seen = true;
                }
                continue;
            }
            let name = fields.next().ok_or_else(|| Error::invalid("missing helper ref"))?;
            // Unknown attributes are optional. 'unchanged' needs the prior local mapping.
            if fields.any(|attr| attr == b"unchanged") {
                return Err(Error::unsupported("unchanged helper ref"));
            }
            if !names.insert(name.to_vec()) {
                return Err(Error::invalid("duplicate helper ref"));
            }
            if name == b"HEAD"
                && let Some(target) = value.strip_prefix(b"@")
            {
                fori_refs::RefName::qualified(target)?;
                head = Some(target.to_vec());
            } else {
                if Id::<fori_core::Sha1>::parse(value)?.is_null() {
                    return Err(Error::invalid("null helper ref"));
                }
                if let Some(tag) = name.strip_suffix(b"^{}") {
                    // A peel describes the preceding tag, never a separate fetch target.
                    let Some(last) = refs.last_mut().filter(|r| r.name == tag && tag.starts_with(b"refs/tags/")) else {
                        return Err(Error::invalid("unmatched peeled helper tag"));
                    };
                    last.peeled = Some(value.to_vec());
                    continue;
                }
                if name != b"HEAD" {
                    fori_refs::RefName::qualified(name)?;
                }
                refs.push(Listed { name: name.to_vec(), hex: value.to_vec(), peeled: None });
            }
        }
        if !input.buffer().is_empty() {
            return Err(Error::invalid("trailing helper list data"));
        }
        if let Some(target) = &head {
            let row =
                refs.iter().find(|r| &r.name == target).ok_or_else(|| Error::invalid("missing helper HEAD target"))?;
            refs.insert(0, Listed { name: b"HEAD".to_vec(), hex: row.hex.clone(), peeled: None });
        }
        Ok(Box::new(Batch { helper: self, refs, head, force: HashSet::new() }))
    }
}

impl Batch {
    pub(crate) fn emit<H: HashKind>(&self, mut emit: impl FnMut(Reference<'_, H>) -> io::Result<()>) -> io::Result<()> {
        for Listed { name, hex, peeled } in &self.refs {
            let symref = if name == b"HEAD" { self.head.as_deref() } else { None };
            let peeled = peeled.as_deref().map(Id::parse).transpose().map_err(io::Error::other)?;
            emit(Reference { name, id: Some(Id::parse(hex).map_err(io::Error::other)?), symref, peeled })?;
        }
        Ok(())
    }
    pub(crate) fn finish(mut self) -> io::Result<()> {
        self.helper.upload.input.write_all(b"\n")?;
        self.helper.upload.finish()
    }
    pub(crate) fn fetch<H: HashKind>(mut self, wants: &[Id<H>]) -> Result<(std::fs::File, Vec<Id<H>>)> {
        let mut missing: HashSet<_> = wants.iter().copied().collect();
        let mut commands = Vec::new();
        for Listed { name, hex, .. } in self.refs.iter().rev() {
            if missing.remove(&Id::parse(hex)?) {
                commands.extend_from_slice(b"fetch ");
                commands.extend(hex);
                commands.push(b' ');
                commands.extend(name);
                commands.push(b'\n');
            }
        }
        if !missing.is_empty() {
            return Err(Error::unsupported("unadvertised helper fetch"));
        }
        commands.push(b'\n');
        let upload = &mut self.helper.upload;
        upload.input.write_all(&commands).map_err(transport_error)?;
        let mut input = BufReader::new(&mut upload.output);
        // The entire private repository lives until repacking. Never unlink a helper-supplied path.
        let mut response = line(&mut input)?;
        if response.starts_with(b"lock ") {
            response = line(&mut input)?;
        }
        if !response.is_empty() || !input.buffer().is_empty() {
            return Err(Error::invalid("unexpected helper fetch response"));
        }
        upload.input.write_all(b"\n").map_err(transport_error)?;
        self.helper.upload.finish().map_err(transport_error)?;
        let dir = self.helper.dir;
        let roots = super::super::shallow::read(&dir.path().join("shallow"))?;
        let mut pack = fori_core::TempFile::new(dir.path(), fori_core::FileMode::Private)?;
        let output = pack.file().try_clone().map_err(transport_error)?;
        // Repack only the requested closure. The normal receiver checks it before any ref update.
        native(&dir, &["pack-objects", "--stdout", "--revs", "--shallow"], output.into(), |pipe| {
            for id in wants {
                writeln!(pipe, "{}", id.hex().as_str())?;
            }
            Ok(())
        })
        .map_err(transport_error)?;
        pack.file_mut().rewind().map_err(transport_error)?;
        Ok((pack.file().try_clone().map_err(transport_error)?, roots))
    }
    pub(crate) fn prepare<H: HashKind>(
        &mut self,
        change: &Update<'_, H>,
        force: bool,
        lease: Option<Id<H>>,
    ) -> Result<()> {
        fori_refs::RefName::qualified(change.name)?;
        if let Some(expected) = lease {
            let name = std::str::from_utf8(change.name).map_err(|_| Error::unsupported("non-UTF8 helper lease"))?;
            self.helper.option(&format!("cas {name}:{}", expected.hex().as_str()), true)?;
        }
        if force || lease.is_some() {
            self.force.insert(change.name.to_vec());
        }
        Ok(())
    }
    pub(crate) fn push<H: HashKind>(
        mut self,
        changes: &[Update<'_, H>],
        atomic: bool,
    ) -> Result<(Reports<H>, io::Result<()>)> {
        let mut commands = Vec::new();
        let mut pending = HashMap::new();
        for (i, change) in changes.iter().enumerate() {
            pending.insert(change.name, i);
            commands.extend_from_slice(b"push ");
            if !change.new.is_null() {
                if self.force.contains(change.name) {
                    commands.push(b'+');
                }
                commands.extend_from_slice(change.new.hex().as_bytes());
            }
            commands.push(b':');
            commands.extend_from_slice(change.name);
            commands.push(b'\n');
        }
        commands.push(b'\n');
        self.helper.upload.input.write_all(&commands).map_err(transport_error)?;
        let mut input = BufReader::new(&mut self.helper.upload.output);
        let mut statuses: Vec<_> = changes.iter().map(|_| Status::Missing).collect();
        loop {
            let row = line(&mut input)?;
            if row.is_empty() {
                break;
            }
            let mut fields = row.splitn(3, |b| *b == b' ');
            let kind = fields.next();
            let i = fields
                .next()
                .and_then(|name| pending.remove(name))
                .ok_or_else(|| Error::invalid("unknown or duplicate helper push status"))?;
            statuses[i] = match kind {
                Some(b"ok") => Status::Accepted,
                Some(b"error") => Status::Rejected(b"remote helper rejected update".to_vec()),
                _ => return Err(Error::invalid("invalid helper push status")),
            };
        }
        if !pending.is_empty()
            || !input.buffer().is_empty()
            || atomic && statuses.contains(&Status::Accepted) && statuses.iter().any(|s| *s != Status::Accepted)
        {
            return Err(Error::invalid("incomplete or inconsistent helper push status"));
        }
        self.finish().map_err(transport_error)?;
        Ok((Reports { statuses, unpack_failed: false, rewrites: HashMap::new() }, Ok(())))
    }
}
