use crate::RefName;
use fori_core::{Error, HashKind, Id, Result};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Preparing,
    Prepared,
    Committed,
    Aborted,
}

pub trait TransactionHook {
    /// Check the destination of edit `slot` with the symbolic chain locked.
    fn check_target(&self, _slot: usize, _name: &[u8]) -> Result<()> {
        Ok(())
    }

    /// Hooks that always abort on a rejected row can use one validation barrier.
    fn allows_rejections(&self) -> bool {
        true
    }

    /// Only an explicitly partial transaction can continue past a bad row.
    fn reject(&mut self, _slot: usize, _name: &[u8], _reason: &'static str, error: Error) -> Result<()> {
        Err(error)
    }

    /// Object evidence for a direct tag update, when supplied by the caller.
    fn peeled(&self, _slot: usize) -> Option<&[u8]> {
        None
    }

    fn run(&mut self, phase: Phase, input: &[u8]) -> Result<()>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Expected<'a, H: HashKind> {
    Any,
    Missing,
    Id(Id<H>),
    /// Require the locked slot itself to be direct, not a symref to the same ID.
    Direct(Id<H>),
    /// Like Direct, but an internal observation, not a caller-supplied old ID for hooks.
    ObservedDirect(Id<H>),
    Symbolic(RefName<'a>),
}

impl<H: HashKind> Expected<'_, H> {
    pub(crate) fn matches(self, raw: Option<&crate::Target<H>>, resolved: Option<Id<H>>) -> bool {
        match self {
            Self::Any => true,
            Self::Missing => raw.is_none(),
            Self::Id(id) => resolved == Some(id),
            Self::Direct(id) | Self::ObservedDirect(id) => {
                matches!(raw, Some(crate::Target::Direct(actual, _)) if *actual == id)
            }
            Self::Symbolic(dest) => matches!(raw, Some(crate::Target::Symbolic(s)) if s == dest.as_bytes()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change<'a, H: HashKind> {
    Set(Id<H>),
    Symbolic(RefName<'a>),
    Delete,
    Verify,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Follow {
    Dereference,
    NoDeref,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogPolicy {
    Existing,
    Normal,
    Always,
}

#[derive(Clone, Copy, Debug)]
pub struct Edit<'a, H: HashKind> {
    pub name: RefName<'a>,
    pub expected: Expected<'a, H>,
    pub change: Change<'a, H>,
    pub follow: Follow,
    pub message: &'a [u8],
}

/// A proposal. Only `RefStore::prepare` can turn it into a committable value.
///
/// ```compile_fail,E0599
/// fn publish(tx: fori_refs::Transaction<'_, fori_core::Sha1>) {
///     tx.commit();
/// }
/// ```
/// A successful or failed commit consumes the prepared value.
/// ```compile_fail,E0382
/// fn twice(prepared: fori_refs::PreparedUpdate<'_>) {
///     let _ = prepared.commit();
///     let _ = prepared.commit();
/// }
/// ```
pub struct Transaction<'a, H: HashKind> {
    pub edits: &'a [Edit<'a, H>],
    /// Raw Git ident, including timestamp and zone, without newline.
    pub committer: &'a [u8],
    pub logs: LogPolicy,
    pub hook: Option<&'a mut dyn TransactionHook>,
}

/// A branch rename invokes backend copy/rename, whereas explicit transaction
/// moves replay the old log under a new name within the ordinary hook phases.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Relocation {
    Branch,
    Transaction,
}

impl<'a, H: HashKind> Transaction<'a, H> {
    pub(crate) fn relocations(&self, mode: Relocation) -> Result<&'a [[Edit<'a, H>; 2]]> {
        self.validate()?;
        let (pairs, tail) = self.edits.as_chunks::<2>();
        let invalid = || Error::invalid("invalid reference relocation");
        if !tail.is_empty()
            || pairs.is_empty()
            || (mode == Relocation::Branch && pairs.len() != 1)
            || self.edits.iter().any(|e| {
                e.follow != Follow::NoDeref
                    || !e.name.as_bytes().starts_with(b"refs/")
                    || e.name.split_scope().0 != crate::Scope::Shared
            })
        {
            return Err(invalid());
        }
        for [source, dest] in pairs {
            if source.change != Change::Delete && !(mode == Relocation::Branch && source.change == Change::Verify) {
                return Err(invalid());
            }
            match (source.expected, dest.change) {
                (Expected::Id(a), Change::Set(b)) if a == b => (),
                (Expected::Symbolic(_), Change::Symbolic(_)) if mode == Relocation::Transaction => (),
                _ => return Err(invalid()),
            }
        }
        Ok(pairs)
    }
    pub(crate) fn validate(&self) -> Result<()> {
        self.validate_names(writable)
    }

    pub(crate) fn begin_log(&mut self, name: RefName<'_>, message: &[u8]) -> Result<()> {
        self.validate()?;
        RefName::new(name.as_bytes())?;
        if !self.edits.is_empty() || message.contains(&0) || !(name.is_root() || name.as_bytes().starts_with(b"refs/"))
        {
            return Err(Error::invalid("invalid reflog transaction"));
        }
        // A log-only transaction has all the hook phases, but no reference lines.
        if let Err(e) = notify(&mut self.hook, Phase::Preparing, &[]) {
            let _ = notify(&mut self.hook, Phase::Aborted, &[]);
            return Err(e);
        }
        Ok(())
    }

    pub(crate) fn validate_table(&self) -> Result<()> {
        // A one-level table key never becomes a repository metadata path.
        // Migration has its own stricter check before materializing files.
        self.validate_names(|name| writable(name) || !name.as_bytes().contains(&b'/') && !name.is_pseudo())
    }

    pub(crate) fn validate_names(&self, allowed: impl Fn(RefName<'_>) -> bool) -> Result<()> {
        // Receive hooks can see objects that disappear on rejection. Even an
        // empty marker disables publication; never let a wrapper replay this.
        if std::env::var_os("GIT_QUARANTINE_PATH").is_some() {
            return Err(Error::invalid("ref updates forbidden inside quarantine environment"));
        }
        if self.committer.is_empty() || self.committer.iter().any(|b| matches!(b, b'\n' | b'\r' | 0)) {
            return Err(Error::invalid("invalid committer"));
        }
        let mut seen = BTreeSet::new();
        for edit in self.edits {
            if matches!(edit.expected, Expected::Direct(_) | Expected::ObservedDirect(_))
                && edit.follow != Follow::NoDeref
            {
                return Err(Error::invalid("a direct reference check requires no dereference"));
            }
            if edit.change != Change::Delete {
                RefName::new(edit.name.as_bytes())?;
            }
            if let Change::Symbolic(dest) = edit.change {
                RefName::new(dest.as_bytes())?;
            }
            if !seen.insert(edit.name) {
                return Err(Error::invalid(format!(
                    "multiple updates for ref '{}' not allowed",
                    String::from_utf8_lossy(edit.name.as_bytes())
                )));
            }
            if !allowed(edit.name) {
                return Err(Error::unsupported("updating special reference"));
            }
            if matches!(edit.change, Change::Set(id) if id.is_null()) {
                return Err(Error::invalid("null reference value"));
            }
            if edit.message.contains(&0) {
                return Err(Error::invalid("NUL in reflog message"));
            }
        }
        Ok(())
    }
}

pub(crate) fn writable(name: RefName<'_>) -> bool {
    name.is_root() || name.as_bytes().starts_with(b"refs/") || name.is_branch_slot()
}

#[test]
fn branch_slots_exclude_repository_state() -> Result<()> {
    for key in ["main", "side.2", "topic+1", "TEMP_TAG"] {
        assert!(writable(RefName::new(key.as_bytes())?));
    }
    for key in [
        "config",
        "CONFIG.worktree",
        "index",
        "sharedindex.abc",
        "packed-refs",
        "MERGE_MSG",
        "hooks",
        "objects",
        "refs",
        "reftable",
        "index.LOCK",
        "logs/tip",
    ] {
        assert!(!writable(RefName::new(key.as_bytes())?));
    }
    Ok(())
}

pub(crate) fn mismatch<H: HashKind>(
    hook: &mut Option<&mut dyn TransactionHook>,
    slot: usize,
    edit: &Edit<'_, H>,
    name: &[u8],
    old: Option<Id<H>>,
    raw: Option<&crate::Target<H>>,
) -> Result<()> {
    let error = locked_mismatch(edit, name, old, raw);
    let Some(hook) = hook else { return Err(error) };
    let reason = match edit.expected {
        Expected::Missing => "reference already exists",
        Expected::Symbolic(_) if matches!(raw, Some(crate::Target::Direct(..))) => {
            "expected symref but found regular ref"
        }
        _ if old.is_none() => "reference does not exist",
        _ => "incorrect old value provided",
    };
    hook.reject(slot, name, reason, error)
}

pub(crate) fn locked_mismatch<H: HashKind>(
    edit: &Edit<'_, H>,
    name: &[u8],
    old: Option<Id<H>>,
    raw: Option<&crate::Target<H>>,
) -> Error {
    let label = String::from_utf8_lossy(edit.name.as_bytes());
    let Expected::Symbolic(target) = edit.expected else {
        // The lock failure identifies the requested ref, while failed
        // resolution identifies the terminal name in the locked chain.
        let why = match (edit.expected, old) {
            (Expected::Missing, None) if matches!(raw, Some(crate::Target::Symbolic(_))) => {
                "dangling symref already exists".to_owned()
            }
            (Expected::Missing, _) => "reference already exists".to_owned(),
            (Expected::Direct(_) | Expected::ObservedDirect(_), _)
                if matches!(raw, Some(crate::Target::Symbolic(_))) =>
            {
                "expected a direct reference but found a symbolic reference".to_owned()
            }
            (Expected::Id(want) | Expected::Direct(want) | Expected::ObservedDirect(want), Some(actual)) => {
                format!("is at {} but expected {}", actual.hex().as_str(), want.hex().as_str())
            }
            (Expected::Id(want), None) if raw.is_some() => {
                format!("reference is missing but expected {}", want.hex().as_str())
            }
            (Expected::Id(_) | Expected::Direct(_) | Expected::ObservedDirect(_), None) => {
                format!("unable to resolve reference '{}'", String::from_utf8_lossy(name))
            }
            _ => "reference has unexpected old value".to_owned(),
        };
        return Error::invalid(format!("cannot lock ref '{label}': {why}"));
    };
    let want = String::from_utf8_lossy(target.as_bytes());
    Error::invalid(match raw {
        Some(crate::Target::Symbolic(actual)) => {
            format!("verifying symref target: '{label}': is at {} but expected {want}", String::from_utf8_lossy(actual))
        }
        Some(crate::Target::Direct(..)) => {
            format!("cannot lock ref '{label}': expected symref with target '{want}': but is a regular ref")
        }
        None => format!("cannot lock ref '{label}': unable to resolve reference '{label}'"),
    })
}

pub(crate) fn check_implicit_head<H: HashKind>(edits: &[Edit<'_, H>], referent: &[u8]) -> Result<()> {
    if edits.iter().any(|edit| edit.name.as_bytes() == b"HEAD") {
        return Err(Error::invalid(format!(
            "multiple updates for 'HEAD' (including one via its referent '{}') are not allowed",
            String::from_utf8_lossy(referent)
        )));
    }
    Ok(())
}

pub(crate) fn duplicate_via(name: &[u8], alias: &[u8]) -> Error {
    Error::invalid(format!(
        "multiple updates for '{}' (including one via symref '{}') are not allowed",
        String::from_utf8_lossy(name),
        String::from_utf8_lossy(alias)
    ))
}

// Splitting a symbolic update appends its next hop to the work queue. Hooks
// skip log-only hops, so terminal rows appear in stable order by depth.
#[derive(Default)]
pub(crate) struct HookRows(Vec<Vec<u8>>);

impl HookRows {
    pub(crate) fn push<H: HashKind>(&mut self, depth: usize, edit: &Edit<'_, H>, name: &[u8]) {
        if self.0.len() <= depth {
            self.0.resize_with(depth + 1, Vec::new);
        }
        hook_line(&mut self.0[depth], edit, name);
    }

    pub(crate) fn finish(self) -> Vec<u8> {
        let mut levels = self.0.into_iter();
        let mut lines = levels.next().unwrap_or_default();
        for level in levels {
            lines.extend(level);
        }
        lines
    }
}

pub fn hook_line<H: HashKind>(out: &mut Vec<u8>, edit: &Edit<'_, H>, name: &[u8]) {
    let zero = Id::<H>::null().hex();
    match edit.expected {
        Expected::Id(id) | Expected::Direct(id) => out.extend_from_slice(id.hex().as_bytes()),
        Expected::Symbolic(target) => {
            out.extend_from_slice(b"ref:");
            out.extend_from_slice(target.as_bytes());
        }
        Expected::Any | Expected::Missing | Expected::ObservedDirect(_) => out.extend_from_slice(zero.as_bytes()),
    }
    out.push(b' ');
    match edit.change {
        Change::Set(id) => out.extend_from_slice(id.hex().as_bytes()),
        Change::Symbolic(target) => {
            out.extend_from_slice(b"ref:");
            out.extend_from_slice(target.as_bytes());
        }
        _ => out.extend_from_slice(zero.as_bytes()),
    }
    out.push(b' ');
    out.extend_from_slice(name);
    out.push(b'\n');
}

pub(crate) fn notify(hook: &mut Option<&mut dyn TransactionHook>, phase: Phase, input: &[u8]) -> Result<()> {
    if let Some(hook) = hook {
        hook.run(phase, input)?;
    }
    Ok(())
}

pub(crate) fn log_record<H: HashKind>(old: Id<H>, new: Id<H>, who: &[u8], message: &[u8]) -> Vec<u8> {
    limited_record(old, new, who, message, usize::MAX)
}

pub(crate) fn limited_record<H: HashKind>(old: Id<H>, new: Id<H>, who: &[u8], message: &[u8], limit: usize) -> Vec<u8> {
    let mut line = Vec::new();
    line.extend_from_slice(old.hex().as_bytes());
    line.push(b' ');
    line.extend_from_slice(new.hex().as_bytes());
    line.push(b' ');
    line.extend_from_slice(who);
    let end = line.len().saturating_add(1).saturating_add(limit);
    let mut separator = b'\t';
    for word in message.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty()) {
        if line.len() >= end {
            break;
        }
        line.push(separator);
        let remaining = end.saturating_sub(line.len());
        line.extend_from_slice(word.get(..remaining).unwrap_or(word));
        separator = b' ';
    }
    line.push(b'\n');
    line
}
