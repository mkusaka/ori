use fori_core::{Error, Result};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RefName<'a>(&'a [u8]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope<'a> {
    Shared,
    Current,
    Main,
    Linked(&'a [u8]),
}

pub(crate) fn local(name: &[u8]) -> bool {
    name.iter().all(|b| b.is_ascii_uppercase() || matches!(b, b'-' | b'_'))
        || name.starts_with(b"refs/worktree/")
        || name.starts_with(b"refs/bisect/")
        || name.starts_with(b"refs/rewritten/")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    Name,
    Pattern,
    Repair,
}

impl<'a> RefName<'a> {
    /// Like REFNAME_ALLOW_ONELEVEL: callers may also address HEAD and other root names.
    pub fn new(name: &'a [u8]) -> Result<Self> {
        Self::check(name, Rule::Name)?;
        Ok(Self(name))
    }

    /// Validate a multi-component refspec pattern without making a wildcard
    /// usable as the name of a file or as an update target.
    pub fn check_pattern(name: &[u8]) -> Result<()> {
        if !name.contains(&b'/') {
            return Err(Error::invalid("expected multi-component pattern"));
        }
        Self::check(name, Rule::Pattern)
    }

    pub fn check_onelevel_pattern(name: &[u8]) -> Result<()> {
        Self::check(name, Rule::Pattern)
    }

    fn check(name: &[u8], rule: Rule) -> Result<()> {
        let invalid = || match rule {
            Rule::Repair => Error::corrupt("broken reference: unsafe stored reference name"),
            _ => Error::invalid("invalid reference name"),
        };
        // Only keys below refs/ may use legacy spelling. Component and
        // path safety checks apply even after a repairable character.
        let strict = rule != Rule::Repair || !name.starts_with(b"refs/");
        let mut wildcard = rule == Rule::Pattern;
        let mut previous = b'/';
        for (i, &byte) in name.iter().enumerate() {
            let bad = match byte {
                0..=31 | b'\\' => true,
                b'/' => previous == b'/' || name[..i].ends_with(b".lock"),
                b'.' => previous == b'/' || (strict && previous == b'.'),
                b'{' => strict && previous == b'@',
                b'*' => strict && !std::mem::take(&mut wildcard),
                b' ' | 127 | b'~' | b'^' | b':' | b'?' | b'[' => strict,
                _ => false,
            };
            if bad {
                return Err(invalid());
            }
            previous = byte;
        }
        if previous == b'/' || name.ends_with(b".lock") || (strict && (previous == b'.' || name == b"@")) {
            return Err(invalid());
        }
        Ok(())
    }

    /// Legacy table keys may be malformed but must never introduce a path
    /// escape. Keep such keys as raw bytes for enumeration, not as RefName.
    pub(crate) fn stored(name: &[u8]) -> Result<&[u8]> {
        Self::check(name, Rule::Repair)?;
        Ok(name)
    }

    /// Permit repair of legacy names without allowing path traversal. A
    /// transaction revalidates every non-deletion destination strictly.
    pub fn for_deletion(name: &'a [u8]) -> Result<Self> {
        Self::stored(name).map(Self)
    }

    pub fn qualified(name: &'a [u8]) -> Result<Self> {
        if !name.contains(&b'/') {
            return Err(Error::invalid("expected multi-component reference"));
        }
        Self::new(name)
    }

    pub fn as_bytes(self) -> &'a [u8] {
        self.0
    }

    pub fn is_pseudo(self) -> bool {
        matches!(self.0, b"FETCH_HEAD" | b"MERGE_HEAD")
    }

    /// One-level names share the filesystem namespace with repository state.
    /// Restrict their alphabet and reserve metadata even on case-folding hosts.
    pub fn is_branch_slot(self) -> bool {
        if self.0.contains(&b'/') || !self.0.is_ascii() {
            return false;
        }
        let lower = self.0.to_ascii_lowercase();
        if lower.ends_with(b".lock") || lower.starts_with(b"fast_import_crash_") {
            return false;
        }
        let stem = lower.split(|&c| c == b'.').next().unwrap_or_default();
        !matches!(
            stem,
            b"head"
                | b"config"
                | b"description"
                | b"index"
                | b"sharedindex"
                | b"sparse-checkout"
                | b"gitk"
                | b"fetch_head"
                | b"merge_head"
                | b"orig_head"
                | b"rebase_head"
                | b"cherry_pick_head"
                | b"revert_head"
                | b"shallow"
                | b"packed-refs"
                | b"refs"
                | b"reftable"
                | b"objects"
                | b"logs"
                | b"info"
                | b"hooks"
                | b"branches"
                | b"remotes"
                | b"modules"
                | b"worktrees"
                | b"worktree"
                | b"commondir"
                | b"gitdir"
                | b"config-worktree"
                | b"rr-cache"
                | b"sequencer"
                | b"rebase-apply"
                | b"rebase-merge"
                | b"auto_merge"
                | b"merge_rerere"
                | b"merge_rr"
                | b"merge_msg"
                | b"merge_mode"
                | b"merge_autostash"
                | b"merge_labels"
                | b"commit_editmsg"
                | b"squash_msg"
                | b"tag_editmsg"
                | b"edit_description"
                | b"notes_merge_partial"
                | b"notes_merge_ref"
                | b"notes_merge_worktree"
                | b"gc"
                | b"maintenance"
                | b"lost-found"
                | b"svn"
                | b"patch-ids"
                | b"rewrite"
        ) && !lower.ends_with(b"_head")
            && !lower.starts_with(b"bisect_")
    }

    pub fn is_root(self) -> bool {
        // Irregular root names from Git refs.c:is_root_ref.
        matches!(
            self.0,
            b"HEAD"
                | b"AUTO_MERGE"
                | b"BISECT_EXPECTED_REV"
                | b"NOTES_MERGE_PARTIAL"
                | b"NOTES_MERGE_REF"
                | b"MERGE_AUTOSTASH"
        ) || (self.0.ends_with(b"_HEAD") && !self.0.contains(&b'/') && local(self.0) && !self.is_pseudo())
    }

    pub fn split_scope(self) -> (Scope<'a>, Self) {
        if let Some(rest) = self.0.strip_prefix(b"main-worktree/")
            && local(rest)
        {
            return (Scope::Main, Self(rest));
        }
        if let Some(rest) = self.0.strip_prefix(b"worktrees/") {
            let mut parts = rest.splitn(2, |b| *b == b'/');
            if let (Some(id), Some(name)) = (parts.next(), parts.next())
                && local(name)
            {
                return (Scope::Linked(id), Self(name));
            }
        }
        (if local(self.0) { Scope::Current } else { Scope::Shared }, self)
    }
}
