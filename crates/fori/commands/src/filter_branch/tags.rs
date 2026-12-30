use super::*;
use fori_history::Tag;
use fori_odb::ObjectStore;
use fori_refs::RefStore;
use std::collections::BTreeMap;

// The filter can choose any destination and can itself change refs.
pub(super) fn snapshot<H: HashKind>(refs: &dyn RefStore<H>) -> Result<BTreeMap<Vec<u8>, Id<H>>> {
    let mut tags = BTreeMap::new();
    ranges::ref_pages(refs, b"refs/tags/", |page| {
        for row in page.rows() {
            tags.insert(row.name.to_vec(), row.id);
        }
        Ok(())
    })?;
    Ok(tags)
}

pub(super) fn rewrite<H: HashKind>(
    ctx: &Context<'_>,
    tags: &BTreeMap<Vec<u8>, Id<H>>,
    objects: &ObjectStore<H>,
    script: &OsStr,
    mapped: &state::Map<H>,
    progress: &mut Vec<u8>,
) -> Result<BTreeMap<Vec<u8>, Id<H>>> {
    let mut updates = BTreeMap::new();
    let mut raw = Vec::new();
    for (key, &id) in tags {
        let Some(name) = key.strip_prefix(b"refs/tags/") else { continue };
        let mut target = id;
        let mut annotation = None;
        for _ in 0..128 {
            match objects.read(&target, &mut raw)? {
                ObjectKind::Tag => {
                    let tag = Tag::<H>::parse(&raw)?;
                    if annotation.is_none() {
                        let suffix = raw
                            .splitn(4, |&c| c == b'\n')
                            .nth(3)
                            .ok_or_else(|| Error::corrupt("invalid tag headers"))?;
                        let mut body = Vec::new();
                        for line in suffix.split_inclusive(|&c| c == b'\n') {
                            if line.starts_with(b"-----BEGIN PGP SIGNATURE-----") {
                                eprintln!("gpg signature stripped from tag object {target}");
                                break;
                            }
                            body.extend_from_slice(line);
                        }
                        annotation = Some(body);
                    }
                    target = tag.target;
                }
                _ => break,
            }
        }
        let Some(Some((new, _))) = mapped.get(&target) else { continue };
        let mut cmd = Command::new("/bin/sh");
        cmd.current_dir(&ctx.cwd).arg("-c").arg(script).env("GIT_COMMIT", target.to_string());
        let out = fori_core::child::capture(cmd, &[name, b"\n"].concat())?;
        std::io::stderr().write_all(&out.stderr).map_err(output_error)?;
        if !out.status.success() {
            return Err(Error::invalid("tag name filter failed"));
        }
        let renamed = out.stdout.trim_ascii_end();
        let key = [b"refs/tags/".as_slice(), renamed].concat();
        RefName::qualified(&key)?;
        progress.extend_from_slice(&[name, b" -> ", renamed].concat());
        writeln!(progress, " ({target} -> {new})").map_err(output_error)?;
        let id = if let Some(body) = annotation {
            let mut data = format!("object {new}\ntype commit\ntag ").into_bytes();
            data.extend_from_slice(renamed);
            data.push(b'\n');
            data.extend_from_slice(&body);
            objects.write(ObjectKind::Tag, &data)?
        } else {
            *new
        };
        updates.insert(key, id);
    }
    Ok(updates)
}
