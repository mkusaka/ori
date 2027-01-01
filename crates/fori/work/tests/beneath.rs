#![forbid(unsafe_code)]
use std::{fs, os::unix::fs::symlink};

#[test]
fn a_link_in_the_name_is_never_followed() {
    let dir = std::env::temp_dir().join(format!("fori-beneath-{}", std::process::id()));
    fs::create_dir_all(dir.join("a/b")).unwrap();
    symlink("a", dir.join("link")).unwrap();
    let root = fs::File::open(&dir).unwrap();
    // `None` is always allowed: the caller then walks component by component.
    assert!(!matches!(fori_work::open_beneath(&root, b"a/b"), Some(Err(_))));
    for name in [b"link".as_slice(), b"link/b"] {
        assert!(!matches!(fori_work::open_beneath(&root, name), Some(Ok(_))));
    }
    fs::remove_dir_all(&dir).unwrap();
}
