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
    Tag,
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
        } else if suffix.starts_with(b"^{blob}") {
            Self::Blob
        } else if suffix.starts_with(b"^{tag}") {
            Self::Tag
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
        match ctx.repo.config.get("core.disambiguate") {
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
            Self::Tag => kind == Some(ObjectKind::Tag),
            Self::Committish | Self::Treeish => match kind {
                Some(ObjectKind::Commit) => true,
                Some(ObjectKind::Tree) => matches!(self, Self::Treeish),
                Some(ObjectKind::Tag) => super::peel(
                    store,
                    &fori_history::Overrides::default(),
                    id,
                    if matches!(self, Self::Treeish) { b"tree" } else { b"commit" },
                    &mut Vec::new(),
                    &mut || Ok(()),
                )
                .is_ok(),
                _ => false,
            },
        }
    }
}
pub(crate) fn candidates<H: HashKind>(store: &ObjectStore<H>, prefix: &[u8]) -> Result<Vec<Id<H>>> {
    if prefix.len() < 4 || prefix.len() > 2 * H::LEN || !prefix.iter().all(u8::is_ascii_hexdigit) {
        return Ok(Vec::new());
    }
    let prefix = prefix.to_ascii_lowercase();
    let mut ids = store.all_ids()?;
    ids.retain(|id| id.hex().as_bytes().starts_with(&prefix));
    Ok(ids)
}
pub(super) fn lookup<H: HashKind>(ctx: &Context<'_>, prefix: &[u8], hint: Hint, report: bool) -> Result<Id<H>> {
    let store = ctx.objects::<H>()?;
    match store.find_prefix(prefix)? {
        Prefix::One(id) => return Ok(id),
        Prefix::None => return Err(super::missing()),
        Prefix::Ambiguous => (),
    }
    let hint = hint.configured(ctx);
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
            return Ok(*id);
        }
        matches.retain(|(_, _, yes)| *yes);
    }
    if !report {
        return Err(super::missing());
    }
    eprintln!("error: short object ID {} is ambiguous", String::from_utf8_lossy(prefix));
    if invalid_type {
        return Err(Error::invalid("invalid object type"));
    }
    if ctx.repo.config.boolean("advice.objectnamewarning", true)? {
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
        eprintln!("hint: The candidates are:");
        for (id, kind, _) in matches {
            let hex = id.hex();
            let abbr = super::abbreviated(&store, id, &hex, n)?;
            eprintln!("hint:   {} {}", String::from_utf8_lossy(abbr), kind.map_or("[bad object]", ObjectKind::name));
        }
    }
    Err(super::missing())
}
