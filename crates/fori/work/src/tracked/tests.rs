use super::Parents;
use std::{fs, os::unix::fs::symlink};

#[test]
fn a_linked_parent_hides_its_files() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-parents-{}", std::process::id()));
    fs::create_dir_all(root.join("dir/sub"))?;
    fs::write(root.join("dir/sub/file"), b"x")?;
    symlink("file", root.join("dir/sub/link"))?;
    symlink("nowhere", root.join("dir/dangling"))?;
    symlink("dir", root.join("alias"))?;
    let fd = rustix::fs::open(&root, crate::scan::flags(), rustix::fs::Mode::empty())?;
    #[cfg(target_os = "macos")]
    {
        let leader = super::lead_scan(&root).ok_or("could not lead a scan in the fixture")?;
        assert!(super::lead_scan(&root).is_none());
        drop(leader);
        assert!(super::lead_scan(&root).is_some());
    }
    let mut parents = Parents::default();
    for (path, kind) in [
        ("alias", Some(0o120000)),
        ("alias/sub/file", None),
        ("dir/absent", None),
        ("dir/dangling", Some(0o120000)),
        ("dir/dangling/file", None),
        ("dir/sub", Some(0o040000)),
        ("dir/sub/file", Some(0o100000)),
        ("dir/sub/file/below", None),
        ("dir/sub/link", Some(0o120000)),
    ] {
        assert_eq!(parents.stat(&fd, path.as_bytes())?.map(|s| s.mode & 0o170000), kind, "{path}");
    }
    assert!(parents.stat(&fd, b"dir/../dir/sub/file").is_err());
    #[cfg(target_os = "macos")]
    if let Some(flags) = crate::scan::nofollow_any() {
        for replace_at in [16, 160] {
            let mut stats = [parents.stat(&fd, b"dir/sub/file")?; 161];
            let mut reads = [0; 161];
            let fresh = [b'x'; 160];
            super::probe_anchored(&fd, &mut stats, flags, |i| {
                reads[i] += 1;
                if i == replace_at && reads[i] == 1 {
                    fs::rename(root.join("dir"), root.join(format!("moved-{i}"))).expect("move parent");
                    fs::create_dir_all(root.join("dir/sub")).expect("replace parent");
                    fs::write(root.join("dir/sub/file"), &fresh[..i]).expect("replace file");
                }
                Ok((i < 160).then_some(b"dir/sub/file"))
            })?;
            assert!(stats[..160].iter().all(|stat| stat.is_some_and(|s| s.stat.size as usize == replace_at)));
            assert!(stats[160].is_none());
            let mut expected = [2; 160];
            expected[127] += 1; // The wide-parent lookahead does not make an observation.
            assert_eq!(reads[..160], expected);
            assert_eq!(reads[160], 1);
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
