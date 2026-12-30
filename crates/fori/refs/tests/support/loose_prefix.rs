use super::{Files, HashKind, RefName, RefStore, Sha1, Sha256, Test, fixture, fs, listing};
use fori_refs::{Query, RefPage};
use std::{collections::BTreeSet, os::unix::fs::symlink};

fn compare<H: HashKind>(algo: &str) -> Test {
    let repo = fixture(algo, false, "prefix")?;
    let git = repo.0.join(".git/./");
    let first = String::from_utf8(repo.git(&["rev-parse", "side"]))?;
    let second = String::from_utf8(repo.git(&["rev-parse", "main"]))?;
    let replacement = format!("refs/replace/{}", second.trim());
    repo.git(&["update-ref", &replacement, first.trim()]);
    repo.git(&["update-ref", "refs/replacements/topic", first.trim()]);
    repo.git(&["branch", "topic/sub/first"]);
    repo.git(&["branch", "topic-2"]);
    repo.git(&["branch", "topic.more"]);
    repo.git(&["pack-refs", "--all"]);
    repo.git(&["branch", "topic/sub/second", "side"]);
    repo.git(&["branch", "topic/short"]);
    repo.git(&["branch", "topic-20/longer/name"]);
    repo.git(&["symbolic-ref", "refs/heads/topic/alias", "refs/heads/side"]);
    let third = String::from_utf8(repo.git(&["commit-tree", "HEAD^{tree}", "-m", "third"]))?;
    repo.git(&["update-ref", &replacement, third.trim(), first.trim()]);
    // Avoid resolving the synthetic replacement while obtaining the name oracle.
    let all = repo.git(&["--no-replace-objects", "for-each-ref", "--format=%(refname) %(objectname)"]);
    let strict = Files::<H>::new(&git, &git);
    let display = Files::<H>::new(&git, &git).for_display();
    for prefix in [
        "r",
        "refs",
        "refs/",
        "refs/h",
        "refs/heads",
        "refs/heads/",
        "refs/heads/topic",
        "refs/heads/topic/",
        "refs/heads/topic/s",
        "refs/heads/topic/sub/",
        "refs/heads/topic-2",
        "refs/heads/topic-20/longer/name",
        "refs/heads/topic.more/x",
        "refs/heads//",
        "refs/rep",
        "refs/replace",
        "refs/replace/",
        "refs/replacements/",
        "refs/replace//",
        &replacement,
    ] {
        let expected: Vec<u8> = all
            .split_inclusive(|&b| b == b'\n')
            .filter(|line| line.starts_with(prefix.as_bytes()))
            .flatten()
            .copied()
            .collect();
        for store in [&strict as &dyn RefStore<H>, &display] {
            assert_eq!(listing(store, prefix.as_bytes(), true)?, expected, "{algo} {prefix}");
        }
    }
    let mut page = RefPage::default();
    strict.read_batch(
        Query::Prefix { prefix: b"refs/heads/topic/", after: Some(b"refs/heads/topic/short") },
        &mut page,
    )?;
    assert_eq!(
        page.rows().map(|r| (r.name, r.packed)).collect::<Vec<_>>(),
        [(b"refs/heads/topic/sub/first".as_slice(), true), (b"refs/heads/topic/sub/second".as_slice(), false),]
    );
    Ok(())
}

#[test]
fn partial_prefixes_merge_loose_aliases_replacements_and_packed_siblings() -> Test {
    compare::<Sha1>("sha1")?;
    compare::<Sha256>("sha256")
}

#[test]
fn replacement_prefix_reopens_after_a_miss_and_directory_rotation() -> Test {
    let repo = fixture("sha1", false, "prefix-rotation")?;
    let git = repo.0.join(".git");
    let store = Files::<Sha1>::new(&git, &git).for_display();
    let old = String::from_utf8(repo.git(&["rev-parse", "side"]))?;
    let tip = String::from_utf8(repo.git(&["rev-parse", "main"]))?;
    let read = || listing(&store, b"refs/replace/", true);
    let dir = git.join("refs/replace");
    assert!(read()?.is_empty());
    fs::create_dir(&dir)?;
    fs::write(dir.join(tip.trim()), &old)?;
    assert_eq!(read()?, format!("refs/replace/{} {old}", tip.trim()).as_bytes());
    fs::rename(&dir, git.join("refs/replace-previous"))?;
    assert!(read()?.is_empty());
    fs::create_dir(&dir)?;
    fs::write(dir.join(old.trim()), &tip)?;
    assert_eq!(read()?, format!("refs/replace/{} {tip}", old.trim()).as_bytes());
    Ok(())
}

#[test]
fn directory_filtering_preserves_private_names_and_raw_descendants() -> Test {
    let repo = fixture("sha1", false, "prefix-linked")?;
    repo.git(&["worktree", "add", "-q", "--detach", "linked"]);
    let common = repo.0.join(".git");
    let git = common.join("worktrees/linked");
    let store = Files::<Sha1>::new(&git, &common);
    let id = repo.git(&["rev-parse", "main"]);
    for (dir, name) in [(&git, "private"), (&common, "main")] {
        fs::create_dir_all(dir.join("refs/worktree/topic"))?;
        fs::write(dir.join("refs/worktree/topic").join(name), &id)?;
    }
    fs::create_dir_all(git.join("refs/heads/topic"))?;
    fs::write(git.join("refs/heads/topic/hidden"), &id)?;
    let topic = common.join("refs/heads/topic");
    fs::create_dir_all(&topic)?;
    fs::write(topic.join(".hidden"), &id)?;
    fs::write(topic.join("held.lock"), &id)?;
    fs::write(topic.join("valid"), &id)?;
    symlink("refs/heads/missing", topic.join("dangling"))?;
    symlink(common.join("refs/worktree"), topic.join("directory"))?;
    assert_eq!(listing(&store, b"refs/worktree/top", false)?, b"refs/worktree/topic/private\n");
    assert_eq!(listing(&store, b"refs/heads/topic/", false)?, b"refs/heads/topic/valid\n");
    let names = [RefName::new(b"refs/heads/topic")?];
    let mut removed = BTreeSet::new();
    for key in [b"refs/heads/topic/dangling".as_slice(), b"refs/heads/topic/directory", b"refs/heads/topic/valid"] {
        assert_eq!(store.first_descendant(&names, &removed)?.as_deref(), Some(key));
        removed.insert(key);
    }
    assert_eq!(store.first_descendant(&names, &removed)?, None);
    Ok(())
}
