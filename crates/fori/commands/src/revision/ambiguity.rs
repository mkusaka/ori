//! Resolve abbreviated object names in context. A type hint only chooses
//! between distinct objects; a unique abbreviation is still peeled normally.
use super::{Context, Error, HashKind, Id, ObjectKind, ObjectStore, Prefix, Result};

#[derive(Clone, Copy, Default)]
pub(crate) enum Hint {
    #[default]
    Any,
    Commit,
    Committish,
    Tree,
    Treeish,
    Blob,
}
impl Hint {
    pub(super) fn context(self, suffix: &[u8], path: bool) -> Self {
        if suffix.starts_with(b"^{tree}") {
            Self::Treeish
        } else if suffix.starts_with(b"^{commit}")
            || suffix.starts_with(b"^{/")
            || suffix.starts_with(b"~")
            || (suffix.starts_with(b"^") && !suffix.starts_with(b"^{"))
        {
            Self::Committish
        } else if suffix.starts_with(b"^{") {
            // Other peel operators check the resolved object, not the prefix candidates.
            Self::Any
        } else if path && suffix.is_empty() {
            Self::Treeish
        } else {
            self
        }
    }
    fn configured(self, ctx: &Context<'_>) -> Self {
        if !matches!(self, Self::Any) {
            return self;
        }
        match ctx.repo.config.get("core.disambiguate").map(<[u8]>::to_ascii_lowercase).as_deref() {
            Some(b"commit") => Self::Commit,
            Some(b"committish") => Self::Committish,
            Some(b"tree") => Self::Tree,
            Some(b"treeish") => Self::Treeish,
            Some(b"blob") => Self::Blob,
            _ => Self::Any,
        }
    }
    fn matches<H: HashKind>(self, store: &ObjectStore<H>, id: Id<H>, kind: Option<ObjectKind>) -> bool {
        match self {
            Self::Any => true,
            Self::Tree => kind == Some(ObjectKind::Tree),
            Self::Commit => kind == Some(ObjectKind::Commit),
            Self::Blob => kind == Some(ObjectKind::Blob),
            Self::Committish | Self::Treeish => match kind {
                Some(ObjectKind::Commit) => true,
                Some(ObjectKind::Tree) => matches!(self, Self::Treeish),
                Some(ObjectKind::Tag) => super::peel(
                    &mut |id, buf| store.read(id, buf),
                    &fori_history::Overrides::default(),
                    id,
                    None,
                    if matches!(self, Self::Treeish) { b"tree" } else { b"commit" },
                    &mut Vec::new(),
                    &mut |_| Ok(()),
                )
                .is_ok(),
                _ => false,
            },
        }
    }
}
pub(crate) fn candidates<H: HashKind>(store: &ObjectStore<H>, prefix: &[u8]) -> Result<Vec<Id<H>>> {
    store.prefix_ids(prefix)
}
pub(crate) fn lookup<H: HashKind>(ctx: &Context<'_>, prefix: &[u8], hint: Hint, report: bool) -> Result<Option<Id<H>>> {
    let store = ctx.objects::<H>()?;
    match store.find_prefix(prefix)? {
        Prefix::One(id) => return Ok(Some(id)),
        Prefix::None => return Ok(None),
        Prefix::Ambiguous => (),
    }
    let hint = hint.configured(ctx);
    if !report && matches!(hint, Hint::Any) {
        return Ok(None);
    }
    let mut matches = Vec::new();
    let mut invalid_type = false;
    let mut corrupt_headers = Vec::new();
    for id in candidates(&store, prefix)? {
        let kind = match store.header(&id) {
            Ok((kind, _)) => Some(kind),
            Err(e) => {
                if matches!(e.reason(),fori_core::Reason::Corrupt(msg) if msg=="invalid loose object") {
                    invalid_type = true;
                } else if let fori_core::Reason::Io { action: "read loose object", source, path } = e.reason()
                    && source.kind() == std::io::ErrorKind::InvalidData
                {
                    // Distinguish an invalid zlib wrapper from a corrupt body.
                    let mut header = [0; 2];
                    let bad_check = std::fs::File::open(path)
                        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut header))
                        .is_ok()
                        && !u16::from_be_bytes(header).is_multiple_of(31);
                    corrupt_headers.push((id, bad_check));
                } else {
                    return Err(e);
                }
                None
            }
        };
        matches.push((id, kind, hint.matches(&store, id, kind)));
    }
    let mut selected = matches.iter().filter(|(_, _, yes)| *yes);
    if let Some((id, _, _)) = selected.next() {
        if selected.next().is_none() {
            return Ok(Some(*id));
        }
        matches.retain(|(_, _, yes)| *yes);
    }
    if !report {
        return Ok(None);
    }
    eprintln!("error: short object ID {} is ambiguous", String::from_utf8_lossy(prefix).to_ascii_lowercase());
    if invalid_type {
        return Err(Error::invalid("invalid object type"));
    }
    // advice.objectNameWarning applies to a ref named like an object, not short IDs.
    matches.sort_by_key(|(_, kind, _)| match kind {
        None => 0,
        Some(ObjectKind::Tag) => 1,
        Some(ObjectKind::Commit) => 2,
        Some(ObjectKind::Tree) => 3,
        Some(ObjectKind::Blob) => 4,
    });
    // Git reports the read error both when ordering the candidates by
    // type and when describing them. Keep the header read itself shared.
    for _ in 0..2 {
        for (id, bad_check) in &corrupt_headers {
            let why = if *bad_check { " (incorrect header check)" } else { "" };
            eprintln!("error: inflate: data stream error{why}\nerror: unable to unpack {id} header");
        }
    }
    let n = super::minimum(&ctx.repo.config, &store)?;
    let ids: Vec<_> = matches.iter().map(|entry| entry.0).collect();
    let mut widths = vec![0; ids.len()];
    store.abbreviations(&ids, n, &mut widths)?;
    eprintln!("hint: The candidates are:");
    let mut raw = Vec::new();
    for ((id, kind, _), width) in matches.into_iter().zip(widths) {
        let hex = id.hex();
        let abbr = hex.as_bytes().get(..width).ok_or_else(|| Error::invalid("invalid abbreviation length"))?;
        let mut line = [b"hint:   ", abbr, b" "].concat();
        match kind {
            Some(ObjectKind::Commit) => {
                store.read(&id, &mut raw)?;
                line.extend_from_slice(b"commit ");
                crate::pretty::Person::parse(&raw, b"author ").display_date(b"short", true, &mut line)?;
                line.extend_from_slice(b" - ");
                let encoding = fori_history::Commit::<H>::parse(&raw).ok().and_then(|c| c.encoding());
                let mut buf = Vec::new();
                let converted =
                    crate::log::Encoding::configured(&ctx.repo.config)?.convert(encoding, &raw, &mut buf)?;
                if let Ok(commit) = fori_history::Commit::<H>::parse(converted) {
                    crate::pretty::commit_subject(commit.message(), &mut line);
                }
            }
            Some(ObjectKind::Tag) => {
                store.read(&id, &mut raw)?;
                if let Ok(tag) = fori_history::Tag::<H>::parse(&raw) {
                    line.extend_from_slice(b"tag ");
                    let date = format!("{} +0000", tag.time);
                    crate::for_each_ref::object::date_value(date.as_bytes(), b"short", &mut line)?;
                    line.extend_from_slice(b" - ");
                    line.extend_from_slice(tag.name);
                } else {
                    line.extend_from_slice(b"[bad tag, could not parse it]");
                }
            }
            _ => line.extend_from_slice(kind.map_or("[bad object]", ObjectKind::name).as_bytes()),
        }
        line.push(b'\n');
        std::io::Write::write_all(&mut std::io::stderr().lock(), &line).map_err(crate::output_error)?;
    }
    Ok(None)
}
