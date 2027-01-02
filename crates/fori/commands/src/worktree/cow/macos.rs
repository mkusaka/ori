use super::{Targets, indexed, move_candidate, open, top};
use crate::{Context, stage::Snapshot};
use fori_core::{HashKind, trace};
use fori_index::{Entry, StatData, Timestamp};
use fori_work::FileStat;
use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{self, AtFlags, CloneFlags, Dir, FileType, Mode, OFlags, Stat},
    io::Errno,
};
use std::{collections::VecDeque, fs::File, ops::Range, sync::mpsc, thread};

pub(super) struct Cloner {
    parent: Stat,
}

struct Candidate {
    _pin: OwnedFd,
    root: Stat,
    written: Vec<StatData>,
}

impl Cloner {
    pub(super) fn new(ctx: &Context<'_>, parent: Stat) -> Option<Self> {
        if parent.st_mode & 0o7700 != 0o0700 || parent.st_flags != 0 {
            return None;
        }
        // A directory clone does not propagate inherited ACLs past its root.
        // Inspect only the staging directory using a fixed executable, because
        // the filesystem bindings offer no safe ACL query.
        let acl = std::process::Command::new("/bin/ls")
            .args(["-dle", "."])
            .env("LC_ALL", "C")
            .current_dir(ctx.root().ok()?)
            .output()
            .ok()?;
        if !acl.status.success()
            || acl.stdout.get(..1) != Some(b"d")
            || !matches!(acl.stdout.get(10), Some(b' ' | b'@'))
            || acl.stdout.split(|&b| b == b'\n').count() != 2
            || !acl.stderr.is_empty()
        {
            return None;
        }
        Some(Self { parent })
    }

    pub(super) fn populate<H: HashKind>(
        &self,
        (source, destination, sibling): (&OwnedFd, &OwnedFd, &File),
        (index, time): (&Snapshot<H>, Timestamp),
        files: &Targets<'_, H>,
        stats: &mut [StatData],
    ) {
        let mut queue = VecDeque::new();
        children(0..files.len(), 0, files, &mut queue);
        let workers = if files.len() >= 512 { 8 } else { 1 };
        let mut serial = 0;
        while !queue.is_empty() {
            let mut batch = Vec::new();
            while batch.len() < workers {
                let Some((name, range)) = queue.pop_front() else { break };
                if let Some(entries) = indexed(index, time, name, &files[range.clone()]) {
                    serial += 1;
                    batch.push((name, range, entries, format!("candidate-{serial}")));
                } else {
                    children(range, name.len() + 1, files, &mut queue);
                }
            }
            let mut finish = |name: &[u8], range: Range<usize>, temporary: &str, outcome: Option<Candidate>| {
                let published = (|| {
                    let candidate = outcome?;
                    let _phase = trace::region("worktree", "cow_install");
                    let leaf = name.rsplit(|&b| b == b'/').next()?;
                    let parent = if leaf == name {
                        None
                    } else {
                        Some(directory(destination, &name[..name.len() - leaf.len() - 1], true)?)
                    };
                    // The captured entry binds the source stat to the already
                    // selected target; later staging cannot change that proof.
                    move_candidate(
                        sibling,
                        temporary.as_bytes(),
                        &candidate.root,
                        parent.as_ref().unwrap_or(destination),
                        leaf,
                    )?;
                    stats.get_mut(range.clone())?.copy_from_slice(&candidate.written);
                    Some(())
                })();
                if published.is_none() {
                    children(range, name.len() + 1, files, &mut queue);
                }
            };
            if batch.len() <= 1 {
                for (name, range, entries, temporary) in batch {
                    let cloned = self.copy(source, sibling, name, temporary.as_bytes(), &entries);
                    finish(name, range, &temporary, cloned);
                }
            } else {
                thread::scope(|scope| {
                    let (send, receive) = mpsc::sync_channel(0);
                    for (name, range, entries, temporary) in batch {
                        let send = send.clone();
                        let _ = thread::Builder::new().spawn_scoped(scope, move || {
                            let cloned = self.copy(source, sibling, name, temporary.as_bytes(), &entries);
                            let _ = send.send((name, range, temporary, cloned));
                        });
                    }
                    drop(send);
                    for (name, range, temporary, cloned) in receive {
                        finish(name, range, &temporary, cloned);
                    }
                });
            }
        }
    }

    fn copy<H: HashKind>(
        &self,
        source: &OwnedFd,
        sibling: &File,
        name: &[u8],
        temporary: &[u8],
        entries: &[Entry<'_, H>],
    ) -> Option<Candidate> {
        let from = directory(source, name, false)?;
        let mut prefix = [name, b"/"].concat();
        let mode = self.parent.st_mode & 0o777;
        let mut identities = vec![None; entries.len()];
        let observed = |st: Stat, i: usize| {
            let entry = entries[i];
            (regular(&st, &self.parent, mode, entry.mode)
                && st.st_size == i64::from(entry.stat.size)
                && FileStat::from(st).stat == entry.stat)
                .then_some((st.st_dev, st.st_ino))
        };
        {
            let _phase = trace::region("worktree", "cow_source_before");
            inspect(
                &from,
                &mut prefix,
                entries,
                (&self.parent, false),
                &mut |st, i| {
                    identities[i] = Some(observed(st, i)?);
                    Some(())
                },
                0,
            )?;
        }
        {
            let _phase = trace::region("worktree", "cow_clone");
            fs::fclonefileat(&from, sibling, temporary, CloneFlags::NOOWNERCOPY).ok()?;
        }
        {
            let _phase = trace::region("worktree", "cow_source_after");
            // The candidate listing will catch extra names. Recheck just the
            // indexed source paths, sharing one descriptor among siblings.
            let mut parent = None;
            for (i, entry) in entries.iter().enumerate() {
                fori_core::check_interrupt();
                let relative = &entry.path[name.len() + 1..];
                let (fd, leaf) = if let Some(slash) = relative.iter().rposition(|&b| b == b'/') {
                    let (dir, leaf) = relative.split_at(slash);
                    if parent.as_ref().is_none_or(|(cached, _)| *cached != dir) {
                        parent = Some((dir, directory(&from, dir, false)?));
                    }
                    (&parent.as_ref()?.1, &leaf[1..])
                } else {
                    (&from, relative)
                };
                let st = fs::statat(fd, leaf, AtFlags::SYMLINK_NOFOLLOW).ok()?;
                if observed(st, i)? != identities[i]? {
                    return None;
                }
            }
        }
        let _phase = trace::region("worktree", "cow_clone_listing");
        let clone = open(sibling, temporary, OFlags::DIRECTORY).ok()?;
        let mut written = vec![StatData::default(); entries.len()];
        let root = inspect(
            &clone,
            &mut prefix,
            entries,
            (&self.parent, true),
            &mut |st, i| {
                let entry = entries[i];
                let stat = FileStat::from(st).stat;
                if !regular(&st, &self.parent, mode, entry.mode)
                    || stat.mtime != entry.stat.mtime
                    || st.st_size != i64::from(entry.stat.size)
                {
                    return None;
                }
                written[i] = stat;
                Some(())
            },
            0,
        )?;
        Some(Candidate { _pin: clone, root, written })
    }
}

fn children<'a, H: HashKind>(
    range: Range<usize>,
    offset: usize,
    files: &'a Targets<'_, H>,
    queue: &mut VecDeque<(&'a [u8], Range<usize>)>,
) {
    let mut start = range.start;
    for run in files[range].chunk_by(|(a, _), (b, _)| top(&a.as_bytes()[offset..]) == top(&b.as_bytes()[offset..])) {
        let path = run[0].0.as_bytes();
        let end = start + run.len();
        if let Some(slash) = path[offset..].iter().position(|&b| b == b'/') {
            queue.push_back((&path[..offset + slash], start..end));
        }
        start = end;
    }
}

fn directory(root: &OwnedFd, path: &[u8], create: bool) -> Option<OwnedFd> {
    if !create && let Some(fd) = fori_work::open_beneath(root, path) {
        return fd.ok();
    }
    let mut parent = None;
    for component in path.split(|&b| b == b'/') {
        let fd = parent.as_ref().unwrap_or(root);
        if create {
            match fs::mkdirat(fd, component, Mode::from_raw_mode(0o777)) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(_) => return None,
            }
        }
        parent = Some(open(fd, component, OFlags::DIRECTORY).ok()?);
    }
    parent
}

fn plain_attrs(fd: impl AsFd) -> bool {
    let mut names = [0; 256];
    fs::flistxattr(fd, &mut names[..]).is_ok_and(|len| {
        names[..len]
            .split(|&b| b == 0)
            .all(|tag| matches!(tag, b"" | b"com.apple.provenance" | b"com.apple.quarantine"))
    })
}

fn owned(st: &Stat, parent: &Stat, mode: u16) -> bool {
    st.st_uid == parent.st_uid && st.st_gid == parent.st_gid && st.st_mode == mode && st.st_flags == 0
}

fn regular(st: &Stat, parent: &Stat, mode: u16, entry_mode: u32) -> bool {
    let permissions = if entry_mode == 0o100755 { 0o777 } else { 0o666 };
    owned(st, parent, 0o100000 | (permissions & mode)) && st.st_nlink == 1
}

/// Compare actual names rather than lookups through a case-folding filesystem.
fn inspect<H: HashKind>(
    fd: &OwnedFd,
    prefix: &mut Vec<u8>,
    entries: &[Entry<'_, H>],
    (parent, check_attrs): (&Stat, bool),
    file: &mut dyn FnMut(Stat, usize) -> Option<()>,
    depth: u8,
) -> Option<Stat> {
    let dir = fs::fstat(fd).ok()?;
    if depth >= 64 || !owned(&dir, parent, 0o040000 | (parent.st_mode & 0o777)) || check_attrs && !plain_attrs(fd) {
        return None;
    }
    let len = prefix.len();
    let mut count = 0;
    for row in Dir::read_from(fd).ok()? {
        fori_core::check_interrupt();
        let row = row.ok()?;
        let name = row.file_name().to_bytes();
        if matches!(name, b"." | b"..") {
            continue;
        }
        prefix.truncate(len);
        prefix.extend_from_slice(name);
        match row.file_type() {
            FileType::Directory => {
                prefix.push(b'/');
                let start = entries.partition_point(|entry| entry.path < prefix.as_slice());
                let children = entries.get(start..)?;
                let end = children.partition_point(|entry| entry.path.starts_with(prefix));
                if end == 0 {
                    return None;
                }
                let child = open(fd, name, OFlags::DIRECTORY).ok()?;
                inspect(
                    &child,
                    prefix,
                    &children[..end],
                    (parent, check_attrs),
                    &mut |st, i| file(st, start + i),
                    depth + 1,
                )?;
                count += end;
            }
            FileType::RegularFile => {
                let slot = entries.binary_search_by_key(&prefix.as_slice(), |entry| entry.path).ok()?;
                file(fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW).ok()?, slot)?;
                count += 1;
            }
            _ => return None,
        }
    }
    prefix.truncate(len);
    (count == entries.len()).then_some(dir)
}
