use super::*;

#[test]
fn probe_storage_follows_the_longest_candidate_not_ancestor_count() {
    let mut cwd = PathBuf::from("tree");
    for _ in 0..32 {
        cwd.push("subdirectory");
    }
    cwd.push(OsStr::from_bytes(b"raw-\xff"));
    let mut candidate = PathBuf::new();
    let mut scratch = PathBuf::new();
    let mut capacities = None;
    for root in cwd.ancestors() {
        child(&mut candidate, root, ".git");
        assert_eq!(candidate.as_os_str(), root.join(".git").as_os_str());
        for dir in [candidate.as_path(), root] {
            for name in ["HEAD", "commondir", "refs"] {
                let actual = child(&mut scratch, dir, name);
                assert_eq!(actual.as_os_str(), dir.join(name).as_os_str());
                let pair = (candidate.capacity(), scratch.capacity());
                assert_eq!(*capacities.get_or_insert(pair), pair);
            }
        }
    }
}

#[test]
fn fixed_layout_paths_preserve_join_spelling() {
    for base in ["", ".", "a/b/", "../common", "a//b/./c"] {
        let parent = Path::new(base);
        let names = ["objects", "index", "config", "config.worktree", ".config", "git/config", ".gitconfig"];
        for name in names {
            assert_eq!(owned_child(parent, name).as_os_str(), parent.join(name).as_os_str());
        }
    }
}

#[test]
fn absolute_overrides_keep_their_allocation_and_original_spelling() {
    let cwd = Path::new("base/subdir");
    for raw in [b"".as_slice(), b".", b"../config", b"relative//with/./dots/", b"raw-\xff"] {
        let relative = Path::new(OsStr::from_bytes(raw));
        for path in [relative.to_owned(), Path::new(std::path::MAIN_SEPARATOR_STR).join(relative)] {
            let absolute = path.is_absolute();
            let original = path.as_os_str().as_bytes().as_ptr();
            let expected = cwd.join(&path);
            let actual = anchored(cwd, path);
            assert_eq!(actual.as_os_str(), expected.as_os_str());
            if absolute {
                assert_eq!(actual.as_os_str().as_bytes().as_ptr(), original);
            }
        }
    }
}
