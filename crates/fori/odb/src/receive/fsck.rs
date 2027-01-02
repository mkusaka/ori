mod inspect;
pub use inspect::Inspection;
mod names;
mod outgoing;
mod settings;
mod special;
use super::{Connectivity, Item, ReceiveOptions, Resolver, invalid};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
pub use settings::FsckScope;
use special::Special;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Write, stderr};
type CheckModules = fn(&[u8], &Fsck) -> Result<()>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Error,
    Warn,
    Ignore,
}

#[derive(Clone, Default, Debug)]
pub struct Fsck {
    levels: HashMap<String, Level>,
    max_path: Option<usize>,
    skip: HashSet<Vec<u8>>,
    suppress: bool,
    allow_legacy_mode: bool,
    // Only a local inspection checking a special file sets this. Its
    // parser calls back through Fsck::issue rather than Report::issue.
    inspected_blob: Option<String>,
    pub modules: Option<CheckModules>,
}

impl Fsck {
    pub fn set(&mut self, name: &str, value: &str) -> Result<()> {
        let name = name.to_ascii_lowercase();
        if !MESSAGES.contains(&name.as_str()) {
            return Err(Error::invalid(format!("Unhandled message id: {name}")));
        }
        let value = if name == "largepathname"
            && let Some((level, size)) = value.split_once(':')
        {
            let (size, shift) = match size.as_bytes().last() {
                Some(b'k' | b'K') => (&size[..size.len() - 1], 10),
                Some(b'm' | b'M') => (&size[..size.len() - 1], 20),
                Some(b'g' | b'G') => (&size[..size.len() - 1], 30),
                _ => (size, 0),
            };
            self.max_path = Some(
                size.parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_mul(1usize << shift))
                    .ok_or_else(|| Error::invalid("invalid fsck pathname limit"))?,
            );
            level
        } else {
            value
        };
        if matches!(name.as_str(), "nulinheader" | "unterminatedheader") && value != "error" {
            return Err(Error::invalid(format!("Cannot demote {name} to {value}")));
        }
        let severity = match value {
            "error" => Level::Error,
            "warn" => Level::Warn,
            "ignore" => Level::Ignore,
            _ => return Err(Error::invalid(format!("Unknown fsck message type: '{value}'"))),
        };
        self.levels.insert(name, severity);
        Ok(())
    }
    fn level(&self, name: &'static str) -> Level {
        if self.suppress {
            return Level::Ignore;
        }
        self.levels.get(name).copied().unwrap_or(match name {
            // index-pack selects FSCK_OPTIONS_MISSING_GITMODULES: warnings
            // become errors, informational diagnostics remain warnings.
            "extraheaderentry" => Level::Ignore,
            "badfilemode"
            | "missingtaggerentry"
            | "badtagname"
            | "gitattributessymlink"
            | "gitignoresymlink"
            | "gitmodulesparse"
            | "mailmapsymlink" => Level::Warn,
            _ => Level::Error,
        })
    }
    pub fn issue(&self, name: &'static str) -> Result<()> {
        match self.level(name) {
            Level::Error => Err(Error::corrupt(match name {
                "gitmodulesurl" => "gitmodulesUrl: disallowed submodule URL",
                "gitmodulesname" => "gitmodulesName: disallowed submodule name",
                "gitmodulespath" => "gitmodulesPath: disallowed submodule path",
                "gitmodulesupdate" => "gitmodulesUpdate: disallowed submodule update setting",
                _ => name,
            })),
            Level::Warn => {
                let mut stderr = stderr().lock();
                if let Some(id) = &self.inspected_blob {
                    let _ = writeln!(stderr, "warning in blob {id}: {}", inspect::special_description(name));
                } else {
                    let _ = writeln!(stderr, "warning: {}", inspect::description(name));
                }
                Ok(())
            }
            Level::Ignore => Ok(()),
        }
    }
}
// Object messages from Git fsck.h, FOREACH_FSCK_MSG_ID.
const MESSAGES: &[&str] = &[
    // The shared Git setting parser recognizes reference messages even on packs.
    "badheadtarget",
    "badpackedrefentry",
    "badpackedrefheader",
    "badreferentname",
    "badrefcontent",
    "badreffiletype",
    "badrefname",
    "badrefoid",
    "packedrefentrynotterminated",
    "packedrefunsorted",
    "badreftabletablename",
    "emptypackedrefsfile",
    "refmissingnewline",
    "symlinkref",
    "symreftargetisnotaref",
    "trailingrefcontent",
    "largepathname",
    "nulinheader",
    "unterminatedheader",
    "badheadercontinuation",
    "badgpgsig",
    "badobjectsha1",
    "badparentsha1",
    "badtree",
    "badtreesha1",
    "badtype",
    "gitattributesblob",
    "gitattributesmissing",
    "gitmodulesblob",
    "gitmoduleslarge",
    "gitmodulesmissing",
    "missingobject",
    "missingtag",
    "missingtagentry",
    "missingtree",
    "missingtype",
    "missingtypeentry",
    "unknowntype",
    "emptyname",
    "fullpathname",
    "hasdot",
    "hasdotdot",
    "hasdotgit",
    "nullsha1",
    "nulincommit",
    "zeropaddedfilemode",
    "badfilemode",
    "missingtaggerentry",
    "extraheaderentry",
    "badtagname",
    "gitattributessymlink",
    "gitignoresymlink",
    "mailmapsymlink",
    "badname",
    "missingnamebeforeemail",
    "missingemail",
    "bademail",
    "missingspacebeforeemail",
    "missingspacebeforedate",
    "baddate",
    "baddateoverflow",
    "zeropaddeddate",
    "badtimezone",
    "missingauthor",
    "multipleauthors",
    "missingcommitter",
    "duplicateentries",
    "treenotsorted",
    "gitmodulessymlink",
    "gitmodulesname",
    "gitmodulespath",
    "gitmodulesurl",
    "gitmodulesupdate",
    "gitmodulesparse",
    "gitattributeslarge",
    "gitattributeslinelength",
];

// Pack diagnostics identify the incoming object; local fsck also names its kind.
struct Report<'a, H: HashKind> {
    policy: &'a Fsck,
    object: Option<(&'a Id<H>, ObjectKind)>,
    received: bool,
}
impl<H: HashKind> Report<'_, H> {
    fn issue(&self, name: &'static str) -> Result<()> {
        let Some((id, kind)) = self.object else { return self.policy.issue(name) };
        match self.policy.level(name) {
            Level::Ignore => (),
            Level::Warn if self.received => {
                let _ = writeln!(stderr().lock(), "warning: object {id}: {}", inspect::special_description(name));
            }
            Level::Warn if id.is_null() && kind == ObjectKind::Tag => {
                let _ =
                    writeln!(stderr().lock(), "warning: tag input does not pass fsck: {}", inspect::description(name));
            }
            Level::Warn => {
                let _ = writeln!(
                    stderr().lock(),
                    "warning in {} {id}: {}",
                    kind.name(),
                    inspect::special_description(name)
                );
            }
            Level::Error => return Err(Error::corrupt(name)),
        }
        Ok(())
    }
}

fn ident<H: HashKind>(line: &[u8], policy: &Report<'_, H>) -> Result<()> {
    let Some(open) = memchr::memchr2(b'<', b'>', line) else {
        return policy.issue("missingemail");
    };
    let (name, tail) = line.split_at(open);
    let Some(tail) = tail.strip_prefix(b"<") else {
        return policy.issue("badname");
    };
    if name.is_empty() {
        return policy.issue("missingnamebeforeemail");
    }
    if !name.ends_with(b" ") {
        return policy.issue("missingspacebeforeemail");
    }
    let Some(close) = memchr::memchr2(b'>', b'<', tail) else {
        return policy.issue("bademail");
    };
    let Some(rest) = tail.split_at(close).1.strip_prefix(b">") else {
        return policy.issue("bademail");
    };
    let Some(rest) = rest.strip_prefix(b" ") else {
        return policy.issue("missingspacebeforedate");
    };
    let mut fields = rest.trim_ascii_start().splitn(2, |&b| b == b' ');
    let date = fields.next().unwrap_or_default();
    if date.is_empty() || !date.iter().all(u8::is_ascii_digit) {
        return policy.issue("baddate");
    }
    if date.starts_with(b"0") && date.len() > 1 {
        return policy.issue("zeropaddeddate");
    }
    if std::str::from_utf8(date).ok().and_then(|v| v.parse::<i64>().ok()).is_none() {
        return policy.issue("baddateoverflow");
    }
    let Some(zone) = fields.next() else { return policy.issue("baddate") };
    if !matches!(zone, [b'+' | b'-', digits @ ..] if digits.len()==4 && digits.iter().all(u8::is_ascii_digit)) {
        return policy.issue("badtimezone");
    }
    Ok(())
}

fn headers(data: &[u8]) -> Result<impl Iterator<Item = &[u8]>> {
    let bytes = match memchr::memmem::find(data, b"\n\n") {
        Some(n) => data.split_at(n).0,
        None => data.strip_suffix(b"\n").ok_or_else(|| Error::corrupt("unterminatedHeader"))?,
    };
    if bytes.contains(&0) {
        return Err(Error::corrupt("nulInHeader"));
    }
    Ok(bytes.split(|&b| b == b'\n'))
}
fn field<'a>(line: Option<&'a [u8]>, key: &[u8]) -> Result<&'a [u8]> {
    line.and_then(|l| l.strip_prefix(key)).ok_or_else(invalid)
}
fn commit<H: HashKind>(
    data: &[u8],
    policy: &Report<'_, H>,
    mut link: impl FnMut(Id<H>, ObjectKind) -> Result<()>,
) -> Result<()> {
    let mut lines = headers(data)?.peekable();
    let tree = field(lines.next(), b"tree ").map_err(|_| Error::corrupt("missingtree"))?;
    link(Id::parse(tree).map_err(|_| Error::corrupt("badtreesha1"))?, ObjectKind::Tree)?;
    while let Some(parent) = lines.next_if(|l| l.starts_with(b"parent ")) {
        let id = Id::parse(field(Some(parent), b"parent ")?).map_err(|_| Error::corrupt("badparentsha1"))?;
        link(id, ObjectKind::Commit)?;
    }
    let mut authors = 0;
    while let Some(author) = lines.next_if(|l| l.starts_with(b"author ")) {
        ident(field(Some(author), b"author ")?, policy)?;
        authors += 1usize;
    }
    match authors {
        0 => policy.issue("missingauthor")?,
        1 => (),
        _ => policy.issue("multipleauthors")?,
    }
    if let Ok(who) = field(lines.next(), b"committer ") {
        ident(who, policy)?;
    } else {
        policy.issue("missingcommitter")?;
    }
    if data.contains(&0) {
        policy.issue("nulincommit")?;
    }
    Ok(())
}
fn tag<H: HashKind>(
    data: &[u8],
    policy: &Report<'_, H>,
    mut link: impl FnMut(Id<H>, ObjectKind) -> Result<()>,
) -> Result<()> {
    let mut lines = headers(data)?.peekable();
    let object = field(lines.next(), b"object ").map_err(|_| Error::corrupt("missingobject"))?;
    let id = Id::parse(object).map_err(|_| Error::corrupt("badobjectsha1"))?;
    let ty = field(lines.next(), b"type ").map_err(|_| Error::corrupt("missingtypeentry"))?;
    let kind = ObjectKind::from_name(ty).ok_or_else(|| Error::corrupt("badtype"))?;
    let name = field(lines.next(), b"tag ").map_err(|_| Error::corrupt("missingtagentry"))?;
    if name.ends_with(b".")
        || name.split(|&c| c == b'/').any(|part| part.is_empty() || part.starts_with(b".") || part.ends_with(b".lock"))
        || name.windows(2).any(|p| matches!(p, b".." | b"@{"))
        || name.iter().any(|&b| b <= 32 || b == 127 || b"~^:?*[\\".contains(&b))
    {
        policy.issue("badtagname")?;
    }
    let identity = if let Some(tagger) = lines.next_if(|line| line.starts_with(b"tagger ")) {
        ident(field(Some(tagger), b"tagger ")?, policy)
    } else {
        policy.issue("missingtaggerentry")?;
        Ok(())
    };
    if lines.next_if(|line| line.starts_with(b"gpgsig ") || line.starts_with(b"gpgsig-sha256 ")).is_some() {
        while lines.next_if(|line| line.starts_with(b" ")).is_some() {}
    }
    let extra = lines.next().is_some();
    if let Err(error) = identity {
        // Local inspection reports both findings and takes the final header status.
        let Some((inspected, _)) = policy.object.filter(|_| !policy.received && extra) else {
            return Err(error);
        };
        let diagnostic = inspect::Inspection::<H>::diagnostic(&error, data);
        if inspected.is_null() {
            // Only mktag sets an explicit extra-header policy for new input.
            if !policy.policy.levels.contains_key("extraheaderentry") {
                return Err(error);
            }
            let _ = writeln!(stderr().lock(), "error: tag input does not pass fsck: {diagnostic}");
        } else {
            let _ = writeln!(stderr().lock(), "error in tag {inspected}: {diagnostic}");
        }
    }
    if extra {
        policy.issue("extraheaderentry")?;
    }
    link(id, kind)
}

fn tree<H: HashKind>(
    mut data: &[u8],
    policy: &Report<'_, H>,
    mut special: impl FnMut(Id<H>, Special),
    mut link: impl FnMut(Id<H>, ObjectKind) -> Result<()>,
) -> Result<()> {
    let mut previous: Option<(&[u8], bool)> = None;
    // Connectivity-only reads still parse and check every link, but this
    // table diagnoses duplicate names only when fsck messages are enabled.
    let mut names = (!policy.policy.suppress).then(HashSet::new);
    while !data.is_empty() {
        let end = memchr::memchr(0, data).ok_or_else(invalid)?;
        let (entry, rest) = data.split_at(end);
        let (raw, name) = entry.split_at(memchr::memchr(b' ', entry).ok_or_else(invalid)?);
        let name = name.strip_prefix(b" ").ok_or_else(invalid)?;
        if !raw.iter().all(|b| matches!(b, b'0'..=b'7')) {
            return Err(invalid());
        }
        let mode = std::str::from_utf8(raw).ok().and_then(|s| u32::from_str_radix(s, 8).ok()).ok_or_else(invalid)?;
        let (bytes, rest) =
            rest.strip_prefix(&[0]).and_then(|tail| tail.split_at_checked(H::LEN)).ok_or_else(invalid)?;
        let id = Id::from_bytes(bytes).ok_or_else(invalid)?;
        data = rest;
        if raw.starts_with(b"0") {
            policy.issue("zeropaddedfilemode")?;
        }
        if !(matches!(mode, 0o100644 | 0o100755 | 0o120000 | 0o160000 | 0o40000)
            || policy.policy.allow_legacy_mode && mode == 0o100664)
        {
            policy.issue("badfilemode")?;
        }
        if id.is_null() {
            policy.issue("nullsha1")?;
        }
        if name.len() > policy.policy.max_path.unwrap_or(4096) {
            policy.issue("largepathname")?;
        }
        if name.contains(&b'/') {
            policy.issue("fullpathname")?;
        }
        match name {
            b"" => policy.issue("emptyname")?,
            b"." => policy.issue("hasdot")?,
            b".." => policy.issue("hasdotdot")?,
            _ => (),
        }
        if let Some(file) = names::classify(name, mode & 0o170000 == 0o120000, policy)? {
            special(id, file);
        }
        let dir = mode & 0o170000 == 0o40000;
        if let Some(names) = &mut names {
            if !names.insert(name) {
                policy.issue("duplicateentries")?;
            }
            if let Some((old, old_dir)) = previous {
                let before = old.iter().copied().chain(old_dir.then_some(b'/'));
                let after = name.iter().copied().chain(dir.then_some(b'/'));
                if before.cmp(after) == Ordering::Greater {
                    policy.issue("treenotsorted")?;
                }
            }
            previous = Some((name, dir));
        }
        if mode & 0o170000 != 0o160000 {
            link(id, if dir { ObjectKind::Tree } else { ObjectKind::Blob })?;
        }
    }
    Ok(())
}

#[test]
fn connectivity_only_tree_keeps_link_and_frame_checks() -> Result<()> {
    use fori_core::Sha1;
    let mut entry = b"100644 name\0".to_vec();
    entry.extend_from_slice(&[1; 20]);
    let mut data = entry.repeat(2);
    let disabled = Fsck { suppress: true, ..Default::default() };
    let report = |policy| Report::<Sha1> { policy, object: None, received: true };
    let mut count = 0;
    tree(
        &data,
        &report(&disabled),
        |_, _| {},
        |_, kind| {
            assert_eq!(kind, ObjectKind::Blob);
            count += 1;
            Ok(())
        },
    )?;
    assert_eq!(count, 2);
    let strict = Fsck::default();
    assert!(tree(&data, &report(&strict), |_, _| {}, |_, _| Ok(())).is_err());
    data.pop();
    assert!(tree(&data, &report(&disabled), |_, _| {}, |_, _| Ok(())).is_err());
    Ok(())
}

pub(super) struct Checks<'a, H: HashKind> {
    pub(super) store: &'a crate::ObjectStore<H>,
    pub(super) inspection: Option<&'a crate::pack::Catalog<H>>,
    pub(super) loose_inventory: Option<&'a crate::LooseInventory>,
    pub(super) index_pack_promisor: Option<&'a dyn Fn() -> Result<bool>>,
    pub(super) missing_modules: Vec<Id<H>>,
    pub(super) queued: Result<()>,
    pub(super) promisor_tips: bool,
}

impl<'a, H: HashKind> Checks<'a, H> {
    pub(super) fn new(store: &'a crate::ObjectStore<H>) -> Self {
        Self {
            store,
            inspection: None,
            loose_inventory: None,
            index_pack_promisor: None,
            missing_modules: Vec::new(),
            queued: Ok(()),
            promisor_tips: false,
        }
    }
}

impl<H: HashKind> Resolver<'_, H> {
    pub(super) fn strict<C: Connectivity<H>>(
        &self,
        items: &[Item<H>],
        links: &mut C,
        options: &ReceiveOptions,
        checks: &mut Checks<'_, H>,
        fetch: bool,
        local: &mut [super::existing::CopyState],
    ) -> Result<()> {
        use super::existing::CopyState;
        let fsck = options.strict || options.fsck_objects;
        let promisor_tips = checks.promisor_tips;
        let store = checks.store;
        let report = checks.index_pack_promisor.is_some() || (checks.inspection.is_some() && !fetch);
        let mut special = special::Files::new(report && fsck && !options.strict);
        let suppressed = Fsck { suppress: true, ..Default::default() };
        // Even when all incoming objects exist, an external target can be missing.
        let mut external = BTreeMap::new();
        let mut order = local.iter().any(|s| matches!(s, CopyState::Local)).then(outgoing::Order::default);
        let mut all_local = !local.is_empty();
        let mut virtual_tree = false;
        // Blobs a promisor owes: trees name the same ones over and over.
        let mut owed = std::collections::HashSet::new();
        let mut check = |links: &mut C, kind, source: &Id<H>, delta, id, expected| {
            if !options.strict && !fetch {
                return Ok(());
            }
            let parent = kind == ObjectKind::Commit && expected == ObjectKind::Commit;
            let outgoing =
                (kind == ObjectKind::Tag || expected != ObjectKind::Blob) && !(parent && links.shallow_cut(source));
            let index = self.ids.get(&id).copied();
            if outgoing && let Some(table) = &mut order {
                // Give repeated external edges one slot beyond the incoming
                // rows. Their normal connectivity callbacks still run below.
                let row = match index {
                    Some(row) => row,
                    None => {
                        let next = items.len().checked_add(external.len()).ok_or_else(invalid)?;
                        *external.entry(id).or_insert(next)
                    }
                };
                if table.record(row, id.as_bytes(), delta, items.len()).is_none() {
                    order = None;
                }
            }
            if let Some(index) = index {
                if items.get(index).and_then(|item| item.resolved).ok_or_else(invalid)?.1 != expected {
                    return Err(Error::corrupt("object link type mismatch"));
                }
                // A missing target can refresh Git's pack list. A tag's blob
                // is an explicit lookup, unlike a tree's direct blob entry.
                if expected == ObjectKind::Tree && id == store.empty_tree {
                    // Git's in-memory tree is available even in an empty store
                    // and survives a refresh caused by another missing edge.
                    virtual_tree |= options.promisor.is_some();
                } else if outgoing && (all_local || order.is_some()) {
                    let copy = local.get_mut(index).ok_or_else(invalid)?;
                    if matches!(copy, CopyState::Absent) {
                        all_local = false;
                    } else {
                        // A local tree starts dependency packing even when the
                        // child walk later excludes it and emits no objects.
                        *copy = CopyState::Protect;
                    }
                }
                Ok(())
            } else if promisor_tips {
                Ok(())
            } else if parent {
                links.check_parent(source, &id)
            } else if expected == ObjectKind::Blob && owed.contains(&id) {
                Ok(())
            } else {
                match links.check(&id, expected) {
                    Err(e)
                        if options.promisor.is_some()
                            && expected == ObjectKind::Blob
                            && matches!(e.reason(), fori_core::Reason::Missing(_)) =>
                    {
                        owed.insert(id);
                        Ok(())
                    }
                    result => result,
                }
            }
        };
        for (key, item) in items.iter().enumerate() {
            let (id, kind) = item.resolved.ok_or_else(invalid)?;
            let policy = if !fsck || options.fsck.skipped(&id) { &suppressed } else { &options.fsck };
            // With no local objects to protect, an outgoing tree scan
            // cannot affect a tip-only promisor connectivity check.
            if kind == ObjectKind::Blob || (promisor_tips && kind == ObjectKind::Tree) {
                links.received(id, kind, None);
                continue;
            }
            let data = self.reconstruct(items, key)?;
            links.received(id, kind, Some(&data));
            let delta = (!matches!(item.entry, super::Entry::Whole(_))).then_some(key);
            let mut link = |target, expected| check(links, kind, &id, delta, target, expected);
            let policy = &Report { policy, object: Some((&id, kind)), received: true };
            match kind {
                ObjectKind::Tree => {
                    tree(&data, policy, |id, file| special.insert(id, file, delta, items.len()), &mut link)
                }
                ObjectKind::Commit => commit(&data, policy, &mut link),
                ObjectKind::Tag => tag(&data, policy, &mut link),
                ObjectKind::Blob => Ok(()),
            }
            .inspect_err(|error| {
                if fsck && matches!(error.reason(), fori_core::Reason::Corrupt(_)) {
                    let _ =
                        writeln!(stderr().lock(), "error: object {id}: {}", Inspection::<H>::diagnostic(error, &data));
                }
            })?;
        }
        if fsck {
            self.check_special(checks, items, special, &options.fsck, options.promisor.is_some())?;
        }
        if let Some(table) = &mut order
            && table.finish(self, items).is_none()
        {
            order = None;
        }
        // A successful callback may also mean the peer promised a missing
        // object. Only stored copies can be found without a pack refresh.
        let mut missing = HashSet::new();
        if order.is_some() && !external.is_empty() && local.iter().any(|s| matches!(s, CopyState::Protect)) {
            let mut reader = store.reader();
            for (id, row) in external {
                match reader.stored_header(&id) {
                    Ok(_) => (),
                    Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                        missing.insert(row);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        if virtual_tree {
            links.local_link(&store.empty_tree);
        }
        if all_local && missing.is_empty() {
            for (item, copy) in items.iter().zip(local) {
                if matches!(copy, CopyState::Protect) {
                    links.local_link(&item.resolved.ok_or_else(invalid)?.0);
                }
            }
        } else if let Some(order) = order {
            for row in order.rows() {
                if row >= items.len() {
                    if missing.contains(&row) {
                        break;
                    }
                    continue;
                }
                let id = items.get(row).and_then(|item| item.resolved).ok_or_else(invalid)?.0;
                match local.get(row).ok_or_else(invalid)? {
                    CopyState::Absent if id != store.empty_tree => break,
                    CopyState::Protect => links.local_link(&id),
                    _ => (),
                }
            }
        }
        Ok(())
    }
}
