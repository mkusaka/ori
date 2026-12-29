//! Sort only fields available from the advertisement, without opening local objects.
use super::Row;
use fori_core::{Error, HashKind, Result};
use fori_repo::Config;
use std::cmp::Ordering;

enum Field {
    Name,
    Symref,
    Object,
}

pub(super) struct Key {
    field: Field,
    reverse: bool,
    version: bool,
    right: bool,
    strip: i32,
}

impl Key {
    pub(super) fn parse(raw: &[u8], repository: bool) -> Result<Self> {
        let key = raw.strip_prefix(b"-").unwrap_or(raw);
        let version = key.strip_prefix(b"version:").or_else(|| key.strip_prefix(b"v:"));
        let field = version.unwrap_or(key);
        let mut parts = field.strip_prefix(b"*").unwrap_or(field).splitn(2, |&b| b == b':');
        let atom = parts.next().unwrap_or_default();
        let arg = parts.next().unwrap_or_default();
        let object = matches!(
            atom,
            b"objecttype"
                | b"objectsize"
                | b"objectname"
                | b"deltabase"
                | b"tree"
                | b"parent"
                | b"numparent"
                | b"object"
                | b"type"
                | b"tag"
                | b"author"
                | b"authorname"
                | b"authoremail"
                | b"authordate"
                | b"committer"
                | b"committername"
                | b"committeremail"
                | b"committerdate"
                | b"tagger"
                | b"taggername"
                | b"taggeremail"
                | b"taggerdate"
                | b"creator"
                | b"creatordate"
                | b"describe"
                | b"subject"
                | b"body"
                | b"trailers"
                | b"contents"
                | b"signature"
                | b"raw"
                | b"ahead-behind"
                | b"is-base"
        );
        if object && !repository {
            return Err(Error::invalid(format!(
                "not a git repository, but the field '{}' requires access to object data",
                String::from_utf8_lossy(field)
            )));
        }
        let kind = match atom {
            b"refname" => Field::Name,
            b"symref" => Field::Symref,
            b"objectname" => Field::Object,
            b"" if matches!(field, b"" | b"*") => {
                return Err(Error::invalid(format!("malformed field name: {}", String::from_utf8_lossy(field))));
            }
            b"upstream" | b"push" | b"flag" | b"HEAD" | b"color" | b"worktreepath" | b"align" | b"end" | b"if"
            | b"then" | b"else" | b"rest" => return Err(Error::unsupported("ls-remote sort key")),
            _ if object => return Err(Error::unsupported("ls-remote sort key")),
            _ => return Err(Error::invalid(format!("unknown field name: {}", String::from_utf8_lossy(field)))),
        };
        if matches!(kind, Field::Object)
            && let Some(n) = arg.strip_prefix(b"short=")
        {
            if !std::str::from_utf8(n.trim_ascii_start())
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|v| v > 0)
            {
                return Err(Error::invalid(format!(
                    "positive value expected '{}' in %({})",
                    String::from_utf8_lossy(n),
                    String::from_utf8_lossy(field)
                )));
            }
            return Err(Error::unsupported("ls-remote sort key"));
        }
        if field.starts_with(b"*") || arg == b"short" {
            return Err(Error::unsupported("ls-remote sort key"));
        }
        let right = arg.starts_with(b"rstrip=");
        let strip = if arg.is_empty() {
            0
        } else if !matches!(kind, Field::Object)
            && let Some(value) = arg
                .strip_prefix(b"strip=")
                .or_else(|| arg.strip_prefix(b"lstrip="))
                .or_else(|| arg.strip_prefix(b"rstrip="))
        {
            std::str::from_utf8(value.trim_ascii_start()).ok().and_then(|n| n.parse().ok()).ok_or_else(|| {
                let side = if right { "rstrip" } else { "lstrip" };
                Error::invalid(format!("Integer value expected refname:{side}={}", String::from_utf8_lossy(value)))
            })?
        } else {
            return Err(Error::invalid(format!(
                "unrecognized %({}) argument: {}",
                String::from_utf8_lossy(atom),
                String::from_utf8_lossy(arg)
            )));
        };
        Ok(Self { field: kind, reverse: raw.starts_with(b"-"), version: version.is_some(), right, strip })
    }

    fn name<'a, H: HashKind>(&self, row: &Row<H>, arena: &'a [u8]) -> &'a [u8] {
        let name = match self.field {
            Field::Symref => row.target.as_ref().map_or(&[][..], |range| &arena[range.clone()]),
            _ => &arena[row.name.clone()],
        };
        if self.strip == 0 {
            return name;
        }
        // A negative count keeps that many components on the opposite side.
        let mut separators = name.iter().enumerate().filter(|(_, b)| **b == b'/');
        let n = self.strip.unsigned_abs() as usize - 1;
        let split = if self.right == (self.strip < 0) { separators.nth(n) } else { separators.nth_back(n) };
        match split {
            Some((at, _)) if self.right => &name[..at],
            Some((at, _)) => &name[at + 1..],
            None if self.strip < 0 => name,
            None => &[],
        }
    }
}

pub(super) fn apply<H: HashKind>(config: &Config, keys: &[Key], rows: &mut [Row<H>], arena: &[u8]) {
    if keys.is_empty() || rows.len() < 2 {
        return;
    }
    let mut suffixes = None;
    let mut compare = |a: &Row<H>, b: &Row<H>| {
        // ref-filter.c: the last key is primary. Reverse only that key, not ties.
        for key in keys.iter().rev() {
            let order = if matches!(key.field, Field::Object) && !key.version {
                a.id.cmp(&b.id)
            } else {
                let ids;
                let (left, right) = if matches!(key.field, Field::Object) {
                    ids = (a.id.hex(), b.id.hex());
                    (ids.0.as_bytes(), ids.1.as_bytes())
                } else {
                    (key.name(a, arena), key.name(b, arena))
                };
                if key.version && left != right {
                    let suffixes = suffixes.get_or_insert_with(|| super::version_suffixes(config));
                    super::version_with_suffixes(left, right, suffixes)
                } else {
                    left.cmp(right)
                }
            };
            if order != Ordering::Equal {
                return if key.reverse { order.reverse() } else { order };
            }
        }
        arena[a.name.clone()].cmp(&arena[b.name.clone()])
    };
    if keys.iter().any(|key| key.version)
        && (config.raw("versionsort.suffix").is_some() || config.raw("versionsort.prereleasesuffix").is_some())
    {
        merge_versions(rows, &mut Vec::with_capacity(rows.len() / 2), &mut compare);
    } else {
        rows.sort_unstable_by(compare);
    }
}

// Suffix precedence depends on the first differing byte of each pair. Match
// Git's compat/qsort_s.c comparison order with one reusable left-half buffer.
fn merge_versions<T: Clone>(rows: &mut [T], left: &mut Vec<T>, compare: &mut impl FnMut(&T, &T) -> Ordering) {
    let mid = rows.len() / 2;
    if mid == 0 {
        return;
    }
    merge_versions(&mut rows[..mid], left, compare);
    merge_versions(&mut rows[mid..], left, compare);
    left.clear();
    left.extend_from_slice(&rows[..mid]);
    let mut right = mid;
    let mut out = 0;
    for item in left.drain(..) {
        while right < rows.len() && compare(&item, &rows[right]) == Ordering::Greater {
            rows.swap(out, right);
            right += 1;
            out += 1;
        }
        rows[out] = item;
        out += 1;
    }
}
