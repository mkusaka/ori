use super::*;
const SAMPLE:&[u8]=b"diff --git a/dir/f b/dir/f\nindex 1234567..abcdef0 100644\n--- a/dir/f\n+++ b/dir/f\n@@ -2,3 +2,3 @@\n left\n-was\n+now\n right\n";

fn text(input: &[u8], patch: &[u8], opts: &Options) -> Result<Option<Vec<u8>>> {
    let mut img = Image::new(input);
    for p in parse::parse(patch, opts)? {
        for h in &p.hunks {
            if !img.apply(h, &opts.rules)? {
                return Ok(None);
            }
        }
    }
    Ok(Some(img.finish()))
}
#[test]
fn selected_fragments() -> Result<()> {
    let original = b"a\nb\nc\nd\ne\nf\ng\n";
    let changed = b"a\nB\nc\nd\ne\nF\ng\n";
    let fragments = b"@@ -1,4 +1,4 @@\n a\n-b\n+B\n c\n@@ -5,3 +5,3 @@\n e\n-f\n+F\n g\n";
    assert_eq!(selected(original, fragments, false, true)?.as_deref(), Some(changed.as_slice()));
    assert_eq!(selected(changed, fragments, true, true)?.as_deref(), Some(original.as_slice()));
    assert!(selected(changed, fragments, false, true)?.is_none());
    assert!(selected(original, fragments, false, false).is_err());
    Ok(())
}
#[test]
fn offset_and_context() -> Result<()> {
    let mut opts = Options { strip: 1, ..Default::default() };
    let src = b"one\ntwo\nleft\nwas\nright\nend\n";
    let dst = b"one\ntwo\nleft\nnow\nright\nend\n";
    assert_eq!(text(src, SAMPLE, &opts)?.as_deref(), Some(dst.as_slice()));
    opts.reverse = true;
    assert_eq!(text(dst, SAMPLE, &opts)?.as_deref(), Some(src.as_slice()));
    opts.reverse = false;
    let damaged = b"one\ntwo\nchanged\nwas\nright\nend\n";
    assert!(text(damaged, SAMPLE, &opts)?.is_none());
    opts.rules.context = Some(0);
    assert_eq!(text(damaged, SAMPLE, &opts)?.as_deref(), Some(b"one\ntwo\nchanged\nnow\nright\nend\n".as_slice()));
    Ok(())
}
#[test]
fn refuses_path_escape_and_symlinks() -> Result<()> {
    let opts = Options { strip: 1, ..Default::default() };
    for name in ["../sibling", "sub/../../x", ".git/config", "sub/.GIT/x", "/etc/path"] {
        let patch = format!("--- a/{name}\n+++ b/{name}\n@@ -1 +1 @@\n-a\n+b\n");
        assert!(parse::parse(patch.as_bytes(), &opts).is_err());
    }
    let dir = std::env::temp_dir().join(format!("fori-apply-nofollow-{}", std::process::id()));
    std::fs::create_dir(&dir).map_err(|e| Error::io("mkdir", &dir, e))?;
    let link = dir.join("link");
    std::os::unix::fs::symlink(".", &link).map_err(|e| Error::io("symlink", &link, e))?;
    assert!(files::write(&dir, b"link/out", None, Some((b"x", 0o100644))).is_err());
    assert!(!dir.join("out").exists());
    assert!(files::stat(&dir, b"link").is_err());
    let reject = dir.join("f.rej");
    std::os::unix::fs::symlink("absent", &reject).map_err(|e| Error::io("symlink", &reject, e))?;
    let identity = files::reject_target(&dir, b"f.rej")?;
    files::write(&dir, b"f.rej", identity, Some((b"reject", 0o100644)))?;
    assert!(!dir.join("absent").exists());
    assert!(!reject.is_symlink());
    assert_eq!(std::fs::read(&reject).map_err(|e| Error::io("read", &reject, e))?, b"reject");
    std::fs::remove_dir_all(&dir).map_err(|e| Error::io("remove", dir, e))
}
#[test]
fn damaged_patch_inputs() {
    let mut seed = 713u32;
    for n in 0..4096 {
        let mut data = SAMPLE.to_vec();
        for _ in 0..=n % 5 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            if let Some(b) = data.get_mut(seed as usize % SAMPLE.len()) {
                *b = (seed >> 24) as u8;
            }
        }
        if n % 7 == 0 {
            data.truncate(seed as usize % SAMPLE.len());
        }
        let opts = Options { strip: 1, recount: n % 2 == 0, reverse: n % 3 == 0, ..Default::default() };
        let _ = text(b"one\nleft\nwas\nright\n", &data, &opts);
    }
}
