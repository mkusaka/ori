//! Overlap delta work with the next read. The queue holds only record
//! metadata. Inflated bases live in the resolver's byte-bounded cache;
//! an evicted base is read again from the private pack, never the network.
use super::{Bases, Item, Resolver, Waiting, invalid, io_error};
use fori_core::{HashKind, Id, Result};
use std::collections::HashMap;
use std::fs::File;
use std::sync::{
    Mutex,
    mpsc::{SyncSender, sync_channel},
};
use std::thread::{self, JoinHandle};

#[derive(Default)]
pub(super) struct Progress<H: HashKind> {
    pub(super) items: Vec<Item<H>>,
    pub(super) waiting: Waiting<H>,
    pub(super) offsets: HashMap<u64, usize>,
    pub(super) ids: HashMap<Id<H>, usize>,
    pub(super) cache: Mutex<Bases>,
}
impl<H: HashKind> Progress<H> {
    fn advance(&mut self, file: &File, limit: usize, workers: usize, page: Vec<Item<H>>) -> Result<()> {
        if self.items.is_empty() {
            self.items = page;
        } else {
            self.items.extend(page);
        }
        let mut resolver = Resolver {
            file,
            limit,
            offsets: std::mem::take(&mut self.offsets),
            ids: std::mem::take(&mut self.ids),
            cache: std::mem::take(&mut self.cache),
        };
        resolver.advance(&mut self.items, workers, &mut self.waiting)?;
        self.offsets = resolver.offsets;
        self.ids = resolver.ids;
        self.cache = resolver.cache;
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Pending<H: HashKind> {
    task: Option<JoinHandle<Result<Progress<H>>>>,
    inline: Option<Box<Progress<H>>>,
}
impl<H: HashKind> Pending<H> {
    pub(super) fn finish(&mut self) -> Result<Option<Progress<H>>> {
        if let Some(task) = self.task.take() {
            return task.join().map_err(|_| invalid())?.map(Some);
        }
        Ok(self.inline.take().map(|p| *p))
    }
}
impl<H: HashKind> Drop for Pending<H> {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

pub(super) struct Producer<H: HashKind> {
    file: File,
    workers: usize,
    limit: usize,
    // Disconnect before joining, including when scanning aborts early.
    sender: Option<SyncSender<Vec<Item<H>>>>,
    pending: Pending<H>,
    #[cfg(test)]
    pub(super) observed: Option<std::sync::mpsc::Sender<usize>>,
}
impl<H: HashKind> Producer<H> {
    pub(super) fn new(file: &File, workers: usize, limit: usize) -> Result<Self> {
        Ok(Self {
            file: file.try_clone().map_err(io_error)?,
            workers,
            limit,
            sender: None,
            pending: Pending::default(),
            #[cfg(test)]
            observed: None,
        })
    }
    pub(super) fn send(&mut self, page: Vec<Item<H>>, loose: &super::LooseBodies) -> Result<()> {
        if self.workers <= 1 {
            let work = self.pending.inline.get_or_insert_with(Default::default);
            work.waiting.loose = loose.clone();
            return work.advance(&self.file, self.limit, 1, page);
        }
        if self.sender.is_none() {
            let (send, recv) = sync_channel(2);
            let file = self.file.try_clone().map_err(io_error)?;
            let limit = self.limit;
            let workers = self.workers;
            let loose = loose.clone();
            #[cfg(test)]
            let observed = self.observed.take();
            self.pending.task = Some(
                thread::Builder::new()
                    .name("pack-deltas".into())
                    .spawn(move || {
                        let mut work = Progress::default();
                        work.waiting.loose = loose;
                        for page in recv {
                            work.advance(&file, limit, workers, page)?;
                            #[cfg(test)]
                            if let Some(sender) = &observed {
                                let _ = sender.send(work.ids.len());
                            }
                        }
                        fori_core::close(file).map_err(io_error)?;
                        Ok(work)
                    })
                    .map_err(io_error)?,
            );
            self.sender = Some(send);
        }
        if self.sender.as_ref().ok_or_else(invalid)?.send(page).is_err() {
            self.pending.finish()?;
            return Err(invalid());
        }
        Ok(())
    }
    pub(super) fn close(self) -> Result<Pending<H>> {
        fori_core::close(self.file).map_err(io_error)?;
        Ok(self.pending)
    }
}
