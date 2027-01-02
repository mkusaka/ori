use super::{MAX_SIZE, open};
use crate::Context;
use fori_core::{HashKind, ObjectKind};
use fori_index::{Entry, StatData};
use fori_odb::{ObjectStore, Reader};
use fori_work::FileStat;
use rustix::{
    fd::OwnedFd,
    fs::{self, Mode, OFlags, ResolveFlags, Stat},
};
use std::{fs::File, io::Read, thread};

// A directory with small or oversized blobs takes the ordinary batched path.
const MIN_SIZE: u32 = 16 * 1024;
const WALK: ResolveFlags = ResolveFlags::BENEATH.union(ResolveFlags::NO_SYMLINKS).union(ResolveFlags::NO_XDEV);

struct Proof<'a, H: HashKind> {
    reader: Reader<'a, H>,
    blob: Vec<u8>,
    data: Vec<u8>,
}

impl<'a, H: HashKind> Proof<'a, H> {
    fn new(objects: &'a ObjectStore<H>) -> Self {
        Self { reader: objects.reader(), blob: Vec::new(), data: Vec::new() }
    }

    fn verify(&mut self, fd: OwnedFd, entry: Entry<'_, H>, observed: FileStat) -> Option<()> {
        // A stat match alone does not prove raw bytes; timestamps can miss
        // edits and the source checkout can have different conversion rules.
        let size = observed.stat.size;
        if size > MAX_SIZE
            || self.reader.read(&entry.id, &mut self.blob).ok()? != ObjectKind::Blob
            || self.blob.len() != size as usize
        {
            return None;
        }
        self.data.clear();
        let file = File::from(fd);
        (&file).take(u64::from(size) + 1).read_to_end(&mut self.data).ok()?;
        (self.data == self.blob && FileStat::from(fs::fstat(&file).ok()?) == observed).then_some(())
    }
}

pub(super) struct Cloner<'a, H: HashKind> {
    objects: &'a ObjectStore<H>,
    workers: usize,
    supported: Option<bool>,
}

impl<'a, H: HashKind> Cloner<'a, H> {
    pub(super) fn new(ctx: &Context<'_>, objects: &'a ObjectStore<H>, _: Stat) -> Option<Self> {
        let workers = ctx.repo.config.integer("checkout.workers", 4).ok()?.clamp(1, 16) as usize;
        Some(Self { objects, workers, supported: None })
    }

    pub(super) fn copy(
        &mut self,
        from: &OwnedFd,
        sibling: &File,
        name: &[u8],
        entries: &[Entry<'_, H>],
        written: &mut [StatData],
    ) -> Option<OwnedFd> {
        if self.supported == Some(false)
            || entries.iter().any(|entry| !(MIN_SIZE..=MAX_SIZE).contains(&entry.stat.size))
        {
            return None;
        }
        fs::mkdirat(sibling, name, Mode::from_raw_mode(0o777)).ok()?;
        let to = open(sibling, name, OFlags::DIRECTORY).ok()?;
        let skip = name.len() + 1;
        let mut previous = b"".as_slice();
        for &entry in entries {
            let path = entry.path.get(skip..)?;
            let mut start = 0;
            for slash in path.iter().enumerate().filter_map(|(i, &b)| (b == b'/').then_some(i)) {
                if !previous.starts_with(&path[..=slash]) {
                    let parent = if start == 0 {
                        None
                    } else {
                        Some(
                            fs::openat2(
                                &to,
                                &path[..start - 1],
                                OFlags::DIRECTORY | OFlags::CLOEXEC,
                                Mode::empty(),
                                WALK,
                            )
                            .ok()?,
                        )
                    };
                    fs::mkdirat(parent.as_ref().unwrap_or(&to), &path[start..slash], Mode::from_raw_mode(0o777))
                        .ok()?;
                }
                start = slash + 1;
            }
            previous = path;
        }
        let (&first, rest) = entries.split_first()?;
        let (stat, tail) = written.split_first_mut()?;
        // Probe with the actual first file, before other threads can issue ioctls.
        let mut proof = Proof::new(self.objects);
        *stat = clone_file(from, &to, first.path.get(skip..)?, first, &mut proof, |result| {
            self.supported.get_or_insert(result.is_ok());
        })?;
        let batch = rest.len().div_ceil(self.workers).max(1);
        let cloned = thread::scope(|scope| {
            let mut jobs = Vec::new();
            for (entries, stats) in rest.chunks(batch).zip(tail.chunks_mut(batch)) {
                let to = &to;
                let objects = self.objects;
                jobs.push(
                    thread::Builder::new()
                        .spawn_scoped(scope, move || {
                            let mut proof = Proof::new(objects);
                            for (&entry, stat) in entries.iter().zip(stats) {
                                fori_core::check_interrupt();
                                *stat = clone_file(from, to, entry.path.get(skip..)?, entry, &mut proof, |_| {})?;
                            }
                            Some(())
                        })
                        .ok()?,
                );
            }
            let mut ok = true;
            for job in jobs {
                ok &= job.join().ok().flatten().is_some();
            }
            ok.then_some(())
        });
        cloned.map(|()| to)
    }
}

fn clone_file<H: HashKind>(
    from: &OwnedFd,
    to: &OwnedFd,
    path: &[u8],
    entry: Entry<'_, H>,
    proof: &mut Proof<'_, H>,
    probed: impl FnOnce(&rustix::io::Result<()>),
) -> Option<StatData> {
    let src = fs::openat2(from, path, OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty(), WALK).ok()?;
    let st = fs::fstat(&src).ok()?;
    let observed = FileStat::from(st);
    if observed.stat != entry.stat
        || observed.mode & 0o170100 != entry.mode & 0o170100
        || observed.nlink != 1
        || st.st_size != i64::from(entry.stat.size)
    {
        return None;
    }
    let perms = Mode::from_raw_mode(if entry.mode == 0o100755 { 0o777 } else { 0o666 });
    let dst =
        fs::openat2(to, path, OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::CLOEXEC, perms, WALK).ok()?;
    let status = fs::ioctl_ficlone(&dst, &src);
    probed(&status);
    status.ok()?;
    if FileStat::from(fs::fstat(&src).ok()?) != observed {
        return None;
    }
    let clone = FileStat::from(fs::fstat(&dst).ok()?);
    if clone.stat.size != observed.stat.size || clone.nlink != 1 {
        return None;
    }
    proof.verify(dst, entry, clone)?;
    Some(clone.stat)
}
