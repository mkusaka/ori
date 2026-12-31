use super::{Helper, Snapshot, line, native, transport_error};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_net::{
    process::{Family, Upload},
    protocol::{Depth, Reference},
    session::{
        HelperPushOptions,
        push::{Reports, Status, Update},
    },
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    List,
    Clone,
    Fetch { follow_tags: bool },
    Push { thin: bool, quote_high: bool },
}

struct Listed {
    name: Vec<u8>,
    symref: Option<Vec<u8>>,
    hex: Vec<u8>,
    peeled: Option<Vec<u8>>,
}

pub(crate) struct Batch {
    helper: Helper,
    refs: Vec<Listed>,
    pub(crate) format: Format,
    operation: Operation,
    force: HashSet<Vec<u8>>,
}

impl Helper {
    // Wire mode handles progress and verbosity itself; batch mode needs explicit settings honored.
    pub(super) fn standard_options(
        &mut self,
        controls: &Controls<'_>,
        family: Option<Family>,
        thin: Option<bool>,
    ) -> Result<bool> {
        let progress = self.option(format!("progress {}", controls.show_progress()), false)?;
        let verbosity = if controls.quiet { 0 } else { u16::from(controls.verbose) + 1 };
        let verbose = self.option(format!("verbosity {verbosity}"), false)?;
        // A wire takeover cannot enforce the family after the helper has connected.
        if let Some(family) = family {
            let option = match family {
                Family::V4 => "family ipv4",
                Family::V6 => "family ipv6",
            };
            self.option(option, true)?;
        }
        if let Some(thin) = thin {
            self.option(if thin { "thin true" } else { "thin false" }, false)?;
        }
        Ok((progress || controls.progress.is_none()) && (verbose || verbosity == 1))
    }
    pub(super) fn option(&mut self, value: impl AsRef<[u8]>, required: bool) -> Result<bool> {
        if !self.option {
            return if required { Err(Error::unsupported("remote helper options")) } else { Ok(false) };
        }
        option(&mut self.upload, value.as_ref(), required)
    }

    // Like clone's initialize_repository_version, switch only after the full advertisement.
    fn select_sha256(&self) -> Result<()> {
        use crate::config::{LocalPair, Outcome, Request};
        use fori_repo::{Config, Scope, Source};
        self.dir.directory_handle()?;
        let path = self.dir.path().join("config");
        let mut expected = Config::default();
        expected.parse(Source { scope: Scope::Local, file: Some(path.clone()) }, &self.initial_config)?;
        let pairs = [
            LocalPair::Single(b"core.repositoryformatversion", Some(b"1")),
            LocalPair::Single(b"extensions.objectformat", Some(b"sha256")),
        ];
        let request = Request::Batch { path: &path, expected: &expected, pairs: &pairs, series: None };
        let result = crate::effects::config::apply_locked(&path, request, 0, &path, None, Some(&self.initial_config))?;
        if result != Outcome::Changed {
            return Err(Error::invalid("cannot set helper repository format"));
        }
        Ok(())
    }

    pub(super) fn list(mut self, operation: Operation, controls: Controls<'_>) -> Result<Box<Batch>> {
        let inspect = operation == Operation::List;
        let push = matches!(operation, Operation::Push { .. });
        let allow_unknown = inspect || (!push && !self.fetch && self.import);
        // Batch pushes negotiate atomicity after the final connect probe and leases.
        if controls.atomic && !self.push {
            self.option("atomic true", true)?;
        }
        if let Some(depth) = controls.depth {
            let Depth::Absolute(n) = depth else { return Err(Error::unsupported("relative helper depth")) };
            self.option(format!("depth {n}"), true)?;
        }
        let negotiated = self.object_format && self.option("object-format true", false)?;
        // Git requests list for-push only for the push capability. Keep the original
        // command for legacy export-only helpers without options or connect.
        let for_push = push && (self.push || self.connect.is_none() && !self.option && !self.object_format);
        self.upload.input.write_all(if for_push { b"list for-push\n" } else { b"list\n" }).map_err(transport_error)?;
        let mut input = BufReader::new(&mut self.upload.output);
        let mut refs: Vec<Listed> = Vec::new();
        let mut advertised = None;
        let mut names = HashMap::new();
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
                    if advertised.is_some() || !names.is_empty() {
                        return Err(Error::invalid("expected one initial helper format"));
                    }
                    let format = row
                        .strip_prefix(b":object-format ")
                        .and_then(Format::from_name)
                        .ok_or_else(|| Error::invalid("unknown helper object format"))?;
                    if !inspect && format == Format::Sha256 && !negotiated {
                        return Err(Error::unsupported("unnegotiated SHA-256 helper transfer"));
                    }
                    advertised = Some(format);
                }
                continue;
            }
            let name = fields.next().ok_or_else(|| Error::invalid("missing helper ref"))?;
            // Unknown attributes are optional. 'unchanged' needs the prior local mapping.
            if fields.any(|attr| attr == b"unchanged") {
                return Err(Error::unsupported("unchanged helper ref"));
            }
            let symref = value.strip_prefix(b"@");
            if let Some(target) = symref {
                if !inspect && name != b"HEAD" {
                    return Err(Error::unsupported("symbolic helper transfer ref"));
                }
                fori_refs::RefName::qualified(target)?;
            }
            // Import discovers the tip from the stream. A literal null ID is never a valid offer.
            let unknown = symref.is_some() || allow_unknown && value == b"?";
            if !unknown {
                let null = match advertised.unwrap_or(Format::Sha1) {
                    Format::Sha1 => Id::<Sha1>::parse(value)?.is_null(),
                    Format::Sha256 => Id::<Sha256>::parse(value)?.is_null(),
                };
                if null {
                    return Err(Error::invalid("null helper ref"));
                }
            }
            if let Some(tag) = name.strip_suffix(b"^{}") {
                // A peel describes the preceding tag, never a separate fetch target.
                let Some(last) = refs.last_mut().filter(|r| r.name == tag && tag.starts_with(b"refs/tags/")) else {
                    return Err(Error::invalid("unmatched peeled helper tag"));
                };
                if unknown || last.hex.is_empty() || last.peeled.is_some() {
                    return Err(Error::invalid("invalid peeled helper tag"));
                }
                last.peeled = Some(value.to_vec());
                continue;
            }
            if name != b"HEAD" {
                fori_refs::RefName::qualified(name)?;
            }
            if names.insert(name.to_vec(), refs.len()).is_some() {
                return Err(Error::invalid("duplicate helper ref"));
            }
            refs.push(Listed {
                name: name.to_vec(),
                symref: symref.map(<[u8]>::to_vec),
                hex: if unknown { Vec::new() } else { value.to_vec() },
                peeled: None,
            });
        }
        if !input.buffer().is_empty() {
            return Err(Error::invalid("trailing helper list data"));
        }
        // Git remote.c:resolve_remote_symref copies the target's current ID in advertisement order.
        for i in 0..refs.len() {
            let Some(target) = &refs[i].symref else { continue };
            if let Some(&index) = names.get(target) {
                refs[i].hex = refs[index].hex.clone();
            }
            if !allow_unknown {
                if refs[i].hex.is_empty() {
                    return Err(Error::invalid("missing helper HEAD target"));
                }
                refs[..=i].rotate_right(1);
                break;
            }
        }
        let format = advertised.unwrap_or(Format::Sha1);
        if !inspect && format == Format::Sha256 {
            self.select_sha256()?;
        }
        Ok(Box::new(Batch { helper: self, refs, format, operation, force: HashSet::new() }))
    }
}

fn option(upload: &mut Upload, value: &[u8], required: bool) -> Result<bool> {
    upload.input.write_all(&[b"option ", value, b"\n"].concat()).map_err(transport_error)?;
    let mut input = BufReader::new(&mut upload.output);
    let reply = line(&mut input)?;
    if !input.buffer().is_empty() || reply != b"ok" && (required || reply != b"unsupported") {
        return Err(Error::unsupported("remote helper declined requested option"));
    }
    Ok(reply == b"ok")
}

pub(super) fn push_options(upload: &mut Upload, quote_high: bool, options: HelperPushOptions<'_>) -> Result<()> {
    if options.force_if_includes {
        option(upload, b"force-if-includes true", true)?;
    }
    for value in options.values {
        if value.contains(&0) || value.contains(&b'\n') {
            return Err(Error::invalid("invalid push option"));
        }
        let mut command = b"push-option ".to_vec();
        fori_diff::quote_path(&mut command, value, quote_high);
        option(upload, &command, true)?;
    }
    Ok(())
}

impl Batch {
    // Git probes again before transfer. Never apply a batch plan to a different wire advertisement.
    fn confirm_batch(&mut self) -> Result<()> {
        if self.helper.try_connect(self.operation)? {
            return Err(Error::unsupported("remote helper changed mode after listing"));
        }
        Ok(())
    }

    pub(super) fn empty_export(mut self) -> Result<(Helper, Format)> {
        if !self.refs.is_empty() {
            return Err(Error::unsupported("helper export requires an empty destination"));
        }
        self.confirm_batch()?;
        Ok((self.helper, self.format))
    }

    pub(super) fn snapshot(mut self, selection: Option<Snapshot<'_>>) -> Result<crate::bundle::Source> {
        let refs = std::mem::take(&mut self.refs);
        let advertised = refs.iter().find(|r| r.name == b"HEAD");
        let head = advertised.and_then(|r| r.symref.as_deref());
        let direct = advertised.filter(|r| r.symref.is_none() && !r.hex.is_empty());
        let single = matches!(selection, Some(Snapshot::Single { .. } | Snapshot::Revision { .. }));
        if refs.len() > 2 && selection.is_none() {
            return Err(Error::unsupported("selective multi-branch import"));
        }
        if head.is_some_and(|name| !name.starts_with(b"refs/heads/")) {
            return Err(Error::invalid("invalid helper HEAD target"));
        }
        // An unlisted branch cannot supply the default, but need not block an explicit selection.
        let head = head.filter(|name| refs.iter().any(|r| r.name == *name && r.symref.is_none()));
        let selected = match selection {
            Some(Snapshot::Revision { source, .. }) => {
                // Import requests name refs, not object IDs. Never reinterpret a full ID as a branch.
                let exact = match self.format {
                    Format::Sha1 => Id::<Sha1>::from_hex(source).is_some(),
                    Format::Sha256 => Id::<Sha256>::from_hex(source).is_some(),
                };
                if exact {
                    // Preserve the existing single-branch snapshot fallback for raw IDs.
                    if self.helper.mapped || refs.len() > 2 {
                        return Err(Error::unsupported("helper import by object ID"));
                    }
                    None
                } else {
                    // Revision lookup, unlike -b, prefers tags over branches.
                    let row = crate::revision::REF_RULES
                        .iter()
                        .find_map(|&(prefix, suffix)| {
                            let name = [prefix, source, suffix].concat();
                            refs.iter().find(|r| r.name == name)
                        })
                        .ok_or_else(|| Error::invalid("requested helper revision not found"))?;
                    Some(row.symref.as_ref().unwrap_or(&row.name).clone())
                }
            }
            Some(Snapshot::Single { name: Some(short), .. }) => {
                // Like clone's find_remote_branch, prefer a branch even if the tag was listed first.
                let name = [b"refs/heads/".as_slice(), short].concat();
                Some(if refs.iter().any(|r| r.name == name) { name } else { [b"refs/tags/", short].concat() })
            }
            _ => None,
        };
        let mut private = std::mem::take(&mut self.helper.private);
        let mapped = !private.is_empty();
        let has_exact = private.iter().any(|raw| !raw.contains(&b'*'));
        let specs = private.iter().map(|raw| crate::transfer::refspec::Spec::fetch(raw)).collect::<Result<Vec<_>>>()?;
        let partial = specs.iter().any(|s| {
            s.wildcard()
                && (!matches!(s.source, b"refs/heads/*" | b"refs/tags/*")
                    || s.destination.is_some_and(|dst| !dst.ends_with(b"/*")))
        });
        // Clone can reuse partial patterns directly when no source namespace has competing rules.
        let expand_partial = partial
            && [b"refs/heads/".as_slice(), b"refs/tags/"]
                .iter()
                .any(|prefix| specs.iter().filter(|s| s.source.starts_with(prefix)).nth(1).is_some());
        let mappings: HashMap<_, _> = specs.iter().map(|s| (s.source, s)).collect();
        let maps_head = mappings.contains_key(b"HEAD".as_slice());
        let head_only = maps_head && selected.as_deref() == Some(b"HEAD");
        let follow = matches!(selection, Some(Snapshot::Single { no_tags: false, .. }));
        // Single-branch requests need a name now. A full import can resolve '?' before choosing.
        let mut deferred = None;
        let mut mapped_head = advertised.filter(|_| head_only);
        let inferred = match (&selection, direct) {
            (Some(Snapshot::All { config, .. } | Snapshot::Single { name: None, config, .. }), Some(tip)) if mapped => {
                mapped_head = direct.filter(|_| maps_head);
                if !single && refs.iter().any(|r| r.name.starts_with(b"refs/heads/") && r.hex.is_empty()) {
                    deferred = Some((*config, tip));
                    None
                } else {
                    let matching = refs.iter().filter_map(|r| {
                        (r.symref.is_none() && r.hex.eq_ignore_ascii_case(&tip.hex)).then_some(r.name.as_slice())
                    });
                    let branch = crate::transfer::guess_head(config, matching);
                    if branch.is_none()
                        && !maps_head
                        && matches!(selection, Some(Snapshot::All { skip_tags: false, .. }))
                        && refs.iter().any(|r| {
                            r.name.starts_with(b"refs/tags/")
                                && (r.hex.is_empty() || r.hex.eq_ignore_ascii_case(&tip.hex))
                        })
                    {
                        deferred = Some((*config, tip));
                    }
                    branch
                }
            }
            _ => None,
        };
        let head = head.or(inferred);
        let checkout = selected.as_deref().or(head).filter(|name| head_only || *name != b"HEAD");
        if checkout.is_none() && deferred.is_none() && mapped_head.is_none() {
            return Err(Error::unsupported("remote import HEAD"));
        }
        let mut remaining = 64 * 1024;
        let mut expected = HashMap::new();
        let mut overlap = false;
        let mut request = Vec::new();
        let guessing = inferred.is_some() || deferred.is_some();
        if guessing && !maps_head {
            request.extend_from_slice(b"import HEAD\n");
        }
        // A mapped direct HEAD needs its own verified result, even when a branch shares its ID.
        let branches = refs.iter().filter(|r| !head_only && r.name != b"HEAD");
        for branch in mapped_head.into_iter().chain(branches) {
            let skip = single && Some(branch.name.as_slice()) != checkout;
            if branch.name.starts_with(b"refs/tags/") {
                if skip || matches!(selection, Some(Snapshot::All { skip_tags: true, .. })) {
                    continue;
                }
                if !mapped || branch.peeled.is_some() {
                    return Err(Error::unsupported("remote import tag"));
                }
            } else if branch.name != b"HEAD" {
                if !branch.name.starts_with(b"refs/heads/") || branch.symref.is_some() {
                    return Err(Error::unsupported("remote import branch"));
                }
                if skip {
                    continue;
                }
            }
            let destination = if mapped {
                let spec = if partial {
                    // Partial patterns can overlap each other and literals in either order.
                    if expand_partial && expected.len() == 128 {
                        return Err(Error::unsupported("large partial helper mapping"));
                    }
                    specs.iter().find(|s| s.matches(&branch.name))
                } else {
                    let wildcard = if branch.name.starts_with(b"refs/tags/") {
                        b"refs/tags/*".as_slice()
                    } else {
                        b"refs/heads/*".as_slice()
                    };
                    let exact = mappings.get(branch.name.as_slice());
                    // Fully shadowed literals were removed while reading capabilities.
                    overlap |= exact.is_some() && branch.name != b"HEAD" && mappings.contains_key(wildcard);
                    exact.or_else(|| mappings.get(wildcard)).copied()
                }
                .ok_or_else(|| Error::unsupported("selection outside private helper mapping"))?;
                let name = spec.mapped(&branch.name)?.ok_or_else(|| Error::invalid("unmapped helper ref"))?;
                if name.len() > remaining {
                    return Err(Error::unsupported("large private helper mapping"));
                }
                remaining -= name.len();
                std::borrow::Cow::Owned(name)
            } else {
                std::borrow::Cow::Borrowed(branch.name.as_slice())
            };
            if expected.insert(destination, branch).is_some() {
                return Err(Error::invalid("conflicting private helper destinations"));
            }
            request.extend_from_slice(b"import ");
            request.extend_from_slice(&branch.name);
            request.push(b'\n');
            if request.len() + 2 > 64 * 1024 {
                return Err(Error::unsupported("large remote import batch"));
            }
        }
        if expected.is_empty() {
            return Err(Error::invalid("requested helper branch not found"));
        }
        if partial {
            // Adding or stripping a suffix can turn separate names into a file and its child.
            let mut names: Vec<_> = expected.keys().map(|dst| [dst.as_ref(), b"/"].concat()).collect();
            if !super::disjoint(&mut names) {
                return Err(Error::invalid("conflicting private helper destinations"));
            }
        }
        if expand_partial || overlap {
            // Clone applies all matching specs. Give it only the winners, with a bounded literal count.
            if expected.len() > 128 {
                return Err(Error::unsupported("large overlapping helper mapping"));
            }
            private = expected.iter().map(|(dst, row)| [row.name.as_slice(), b":", dst.as_ref()].concat()).collect();
            private.sort_unstable();
        } else if has_exact {
            // Unused exact mappings must not select extra refs. Wildcards apply to the narrowed listing.
            private.retain(|raw| {
                raw.contains(&b'*')
                    || raw.splitn(2, |&b| b == b':').nth(1).is_some_and(|dst| expected.contains_key(dst))
            });
        }
        request.extend_from_slice(b"\n\n");
        if matches!(self.operation, Operation::Fetch { follow_tags: true }) {
            self.helper.option("followtags true", false)?;
        }
        self.confirm_batch()?;
        if self.operation == Operation::Clone {
            self.helper.option("cloning true", false)?;
        }
        // Only an actual branch supplies an initial branch name for the scratch repository.
        let initial = checkout.filter(|name| name.starts_with(b"refs/heads/")).unwrap_or(b"refs/heads/main");
        let mut source = self.helper.import(initial, &request, self.format)?;
        let mismatch = || Error::invalid("imported refs do not match helper list");
        if source.header.format != self.format || source.header.refs.len() != expected.len() + usize::from(!mapped) {
            return Err(mismatch());
        }
        let mut matches = HashSet::new();
        let mut target = None;
        let mut current = None;
        for (name, id) in &mut source.header.refs {
            if name == b"HEAD" && !mapped {
                current = Some(id.clone());
                continue;
            }
            let branch = expected.remove(name.as_slice()).ok_or_else(mismatch)?;
            // A '?' offer takes its ID only from this exact ref in the isolated import.
            if !branch.hex.is_empty() && !id.eq_ignore_ascii_case(&branch.hex) {
                return Err(mismatch());
            }
            if mapped {
                name.clone_from(&branch.name);
            }
            if deferred.is_some_and(|(_, tip)| id.eq_ignore_ascii_case(&tip.hex)) {
                if name.starts_with(b"refs/heads/") {
                    matches.insert(branch.name.as_slice());
                }
                target.get_or_insert_with(|| id.clone());
            } else if Some(name.as_slice()) == checkout {
                target = Some(id.clone());
            }
        }
        if !expected.is_empty() {
            return Err(mismatch());
        }
        let head = if let Some((config, _)) = deferred {
            // The bundle is in private ref order. Break ties in the original advertisement order.
            let matching = refs.iter().map(|r| r.name.as_slice()).filter(|name| matches.contains(name));
            crate::transfer::guess_head(config, matching)
        } else {
            head
        };
        if head.is_none() && (mapped_head.is_some() || deferred.is_some()) {
            // An imported tag can supply the detached tip, never a tracking branch.
            if mapped_head.is_none() {
                source.header.refs.push((b"HEAD".to_vec(), target.ok_or_else(mismatch)?));
            }
            source.helper_refspecs = private;
        } else {
            let checkout = checkout.or(head).ok_or_else(mismatch)?;
            let target = target.ok_or_else(mismatch)?;
            if !mapped && current.as_ref() != Some(&target) {
                return Err(mismatch());
            }
            // Let clone infer the tracking HEAD from the selected branch only, never a same-tip tag.
            let matching_head =
                checkout.starts_with(b"refs/heads/") && direct.is_some_and(|r| r.hex.eq_ignore_ascii_case(&target));
            if mapped {
                if mapped_head.is_none() {
                    source.header.refs.push((b"HEAD".to_vec(), target));
                } else if single {
                    // Clone narrows the listing to this branch. Both results verified the same tip.
                    for spec in &mut private {
                        if let Some(dst) = spec.strip_prefix(b"HEAD:") {
                            *spec = [checkout, b":", dst].concat();
                        }
                    }
                }
                source.helper_refspecs = private;
            } else if matches!(selection, Some(Snapshot::Revision { .. })) && selected.is_some() {
                // Without a helper refspec Git's importer writes the requested branch itself.
                source.helper_refspecs.push(b"refs/heads/*:refs/heads/*".to_vec());
            }
            if Some(checkout) == head {
                source.helper_head = Some(checkout.to_vec());
            } else if !matching_head {
                // A symbolic HEAD naming another branch wins even when both branches share a tip.
                source.header.refs.retain(|(name, _)| name != b"HEAD");
            }
        }
        if follow {
            // Only known extra tags can be probed. Never infer a '?' sibling from a shared tip.
            source.header.refs.extend(
                refs.into_iter()
                    .filter(|r| {
                        !r.hex.is_empty() && r.name.starts_with(b"refs/tags/") && Some(&r.name) != selected.as_ref()
                    })
                    .map(|r| (r.name, r.hex)),
            );
        }
        Ok(source)
    }

    pub(crate) fn emit<H: HashKind>(&self, mut emit: impl FnMut(Reference<'_, H>) -> io::Result<()>) -> io::Result<()> {
        for Listed { name, hex, symref, peeled } in &self.refs {
            let symref = symref.as_deref();
            let peeled = peeled.as_deref().map(Id::parse).transpose().map_err(io::Error::other)?;
            let id = if hex.is_empty() && self.operation == Operation::List {
                Id::null()
            } else {
                Id::parse(hex).map_err(io::Error::other)?
            };
            emit(Reference { name, id: Some(id), symref, peeled })?;
        }
        Ok(())
    }
    pub(crate) fn finish(mut self) -> io::Result<()> {
        self.helper.upload.end_helper()?;
        self.helper.upload.finish()
    }
    pub(crate) fn fetch<H: HashKind>(mut self, wants: &[Id<H>]) -> Result<(std::fs::File, Vec<Id<H>>)> {
        if !matches!(self.operation, Operation::Clone | Operation::Fetch { .. }) {
            return Err(Error::invalid("helper not opened for fetch"));
        }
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
        self.confirm_batch()?;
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
        upload.end_helper().map_err(transport_error)?;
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
    pub(crate) fn prepare<H: HashKind>(&mut self, change: &Update<'_, H>, force: bool) -> Result<()> {
        if !matches!(self.operation, Operation::Push { .. }) {
            return Err(Error::invalid("helper not opened for push"));
        }
        super::push_name(change.name)?;
        if force {
            self.force.insert(change.name.to_vec());
        }
        Ok(())
    }
    pub(crate) fn supports_push_options(&self) -> bool {
        self.helper.option && matches!(self.operation, Operation::Push { .. })
    }

    pub(crate) fn prepare_options<'a, H: HashKind>(
        &mut self,
        leases: impl Iterator<Item = (&'a [u8], Id<H>)>,
        atomic: bool,
        options: HelperPushOptions<'_>,
    ) -> Result<()> {
        let Operation::Push { quote_high, .. } = self.operation else {
            return Err(Error::invalid("helper not opened for push"));
        };
        let mut leases = leases.peekable();
        if !atomic && !options.force_if_includes && options.values.is_empty() && leases.peek().is_none() {
            return Ok(());
        }
        if !self.helper.option {
            return Err(Error::unsupported("remote helper options"));
        }
        // Resolve the second connect before disclosing leases. Do not probe again at dispatch.
        self.confirm_batch()?;
        self.helper.connect = None;
        for (name, expected) in leases {
            // transport-helper.c quotes the entire option value, not the push command's ref name.
            let value = [name, b":", expected.hex().as_str().as_bytes()].concat();
            let mut option = b"cas ".to_vec();
            fori_diff::quote_path(&mut option, &value, quote_high);
            self.helper.option(option, true)?;
        }
        if atomic {
            self.helper.option("atomic true", true)?;
        }
        push_options(&mut self.helper.upload, quote_high, options)
    }

    pub(crate) fn push<H: HashKind>(
        mut self,
        changes: &[Update<'_, H>],
        atomic: bool,
    ) -> Result<(Reports<H>, io::Result<()>)> {
        if !matches!(self.operation, Operation::Push { .. }) {
            return Err(Error::invalid("helper not opened for push"));
        }
        let mut commands = Vec::new();
        let mut pending = HashMap::new();
        for (i, change) in changes.iter().enumerate() {
            if pending.insert(change.name, i).is_some() {
                return Err(Error::invalid("duplicate helper push destination"));
            }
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
        self.confirm_batch()?;
        self.helper.upload.input.write_all(&commands).map_err(transport_error)?;
        let statuses = push_statuses(&mut self.helper.upload, pending, false)?;
        if atomic && statuses.contains(&Status::Accepted) && statuses.iter().any(|s| *s != Status::Accepted) {
            return Err(Error::invalid("incomplete or inconsistent helper push status"));
        }
        self.finish().map_err(transport_error)?;
        Ok((Reports { statuses, unpack_failed: false, rewrites: HashMap::new() }, Ok(())))
    }
}

// Helpers can report refs in any order. Tracking decisions use the original command order.
pub(super) fn push_statuses(
    upload: &mut fori_net::process::Upload,
    mut pending: HashMap<&[u8], usize>,
    export: bool,
) -> Result<Vec<Status>> {
    let mut input = BufReader::new(&mut upload.output);
    let mut statuses: Vec<_> = (0..pending.len()).map(|_| Status::Missing).collect();
    let invalid = || Error::invalid(if export { "invalid helper export status" } else { "invalid helper push status" });
    loop {
        let row = line(&mut input)?;
        if row.is_empty() {
            break;
        }
        let mut fields = row.splitn(3, |b| *b == b' ');
        let kind = fields.next();
        let i = fields.next().and_then(|name| pending.remove(name)).ok_or_else(invalid)?;
        statuses[i] = match kind {
            Some(b"ok") if !export || fields.next().is_none() => Status::Accepted,
            Some(b"error") => Status::Rejected(b"remote helper rejected update".to_vec()),
            _ => return Err(invalid()),
        };
    }
    if !pending.is_empty() || !input.buffer().is_empty() {
        return Err(invalid());
    }
    Ok(statuses)
}
