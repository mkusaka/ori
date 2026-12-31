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
    fs::remove_dir_all(root)?;
    Ok(())
}
