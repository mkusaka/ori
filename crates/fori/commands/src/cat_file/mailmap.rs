use crate::{
    Context,
    pretty::{Person, mailmap::Map},
};
use fori_core::{ObjectKind, Result};

#[derive(Default)]
pub(super) struct Mapping {
    active: bool,
    map: Option<Map>,
}

impl Mapping {
    pub(super) fn set(&mut self, ctx: &Context<'_>, active: bool) -> Result<()> {
        if active && self.map.is_none() {
            let mut map = Map::default();
            map.load(ctx)?;
            self.map = Some(map);
        }
        self.active = active;
        Ok(())
    }

    pub(super) fn active(&self) -> bool {
        self.active
    }

    pub(super) fn maps(&self, kind: ObjectKind) -> bool {
        self.active && matches!(kind, ObjectKind::Commit | ObjectKind::Tag)
    }

    // Preserve the original timestamp, timezone and all non-identity bytes.
    pub(super) fn rewrite(&self, raw: &[u8], out: &mut Vec<u8>) {
        out.clear();
        let Some(map) = &self.map else { return };
        let mut tail = raw;
        while let Some(n) = memchr::memchr(b'\n', tail) {
            if n == 0 {
                break;
            }
            let (line, rest) = tail.split_at(n.saturating_add(1));
            tail = rest;
            let key: &[u8] = if line.starts_with(b"author ") {
                b"author "
            } else if line.starts_with(b"tagger ") {
                b"tagger "
            } else {
                b"committer "
            };
            if line.starts_with(key)
                && let Some(end) = memchr::memchr(b'>', line)
            {
                let before = Person::parse(line, key);
                let after = map.apply(before);
                if before.name != after.name || before.email != after.email {
                    out.extend_from_slice(key);
                    out.extend_from_slice(after.name);
                    out.extend_from_slice(b" <");
                    out.extend_from_slice(after.email);
                    out.extend_from_slice(line.get(end..).unwrap_or_default());
                    // Git 2.98 skips the next separator when it directly
                    // follows a replaced identity (including a tagger).
                    if let Some(rest) = tail.strip_prefix(b"\n") {
                        out.push(b'\n');
                        tail = rest;
                    }
                    continue;
                }
            }
            out.extend_from_slice(line);
        }
        out.extend_from_slice(tail);
    }
}
