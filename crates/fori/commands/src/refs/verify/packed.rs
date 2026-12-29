use super::{Report, text};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::RefName;
use std::{fs, io::ErrorKind, path::Path};

// The normal reader requires a usable index. Verification must instead walk
// the physical records, reporting malformed entries without losing later ones.
pub(super) fn check<H: HashKind>(path: &Path, report: &mut Report) -> Result<()> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("inspect packed-refs", path, e)),
    };
    if !meta.is_file() {
        let suffix = if meta.is_symlink() { " but a symlink" } else { "" };
        report.error(format!("packed-refs: badRefFiletype: not a regular file{suffix}"));
        return Ok(());
    }
    let raw = fs::read(path).map_err(|e| Error::io("read", path, e))?;
    if raw.is_empty() {
        report.warn("packed-refs: emptyPackedRefsFile: file is empty");
    }
    let mut sorted = false;
    let mut previous = None;
    let mut can_peel = false;
    for (i, row) in raw.split_inclusive(|&c| c == b'\n').enumerate() {
        let n = i + 1;
        let line = row.strip_suffix(b"\n").unwrap_or_else(|| {
            report.error(format!(
                "packed-refs line {n}: packedRefEntryNotTerminated: '{}' is not terminated with a newline",
                text(row)
            ));
            row
        });
        if i == 0 && line.starts_with(b"#") {
            if let Some(traits) = line.strip_prefix(b"# pack-refs with: ") {
                sorted = traits.split(|&c| c == b' ').any(|s| s == b"sorted");
            } else {
                report.error(format!(
                    "packed-refs.header: badPackedRefHeader: '{}' does not start with '# pack-refs with: '",
                    text(line)
                ));
            }
            continue;
        }
        let peeled = can_peel && line.starts_with(b"^");
        can_peel = !peeled;
        let bytes = if peeled { line.strip_prefix(b"^").unwrap_or_default() } else { line };
        let Some((oid, rest)) = bytes.split_at_checked(H::LEN * 2).filter(|(hex, _)| Id::<H>::from_hex(hex).is_some())
        else {
            let kind = if peeled { "peeled " } else { "" };
            report.error(format!("packed-refs line {n}: badPackedRefEntry: '{}' has invalid {kind}oid", text(bytes)));
            continue;
        };
        if peeled {
            if !rest.is_empty() {
                report.error(format!(
                    "packed-refs line {n}: badPackedRefEntry: has trailing garbage after peeled oid '{}'",
                    text(rest)
                ));
            }
            continue;
        }
        let Some((_, name)) = rest.split_first().filter(|(c, _)| c.is_ascii_whitespace()) else {
            report.error(format!(
                "packed-refs line {n}: badPackedRefEntry: has no space after oid '{}' but with '{}'",
                text(oid),
                text(rest)
            ));
            continue;
        };
        if let Some(pos) = name.iter().position(|&c| c == 0) {
            report.error(format!(
                "packed-refs line {n}: badPackedRefEntry: refname '{}' contains NULL binaries",
                text(name.split_at(pos).0)
            ));
        } else if RefName::qualified(name).is_err() {
            report.bad_name(format!("packed-refs line {n}: badRefName: has bad refname '{}'", text(name)));
        }
        if sorted
            && let Some(prev) = previous.replace(name)
            && prev >= name
        {
            report.error(format!(
                "packed-refs line {n}: packedRefUnsorted: refname '{}' is less than previous refname '{}'",
                text(name),
                text(prev)
            ));
        }
    }
    Ok(())
}
