//! Parallelize both matching and compression. Each job writes a standalone
//! run: OFS distances are relative, so concatenation needs no backpatching.
use super::{ObjectStore, Output, PackOptions, Request, Window, families::Family, invalid, prepare};
use fori_core::{Error, HashKind, Id, Result};
use std::{
    collections::HashMap,
    io::Write,
    sync::{Mutex, mpsc},
    thread,
};

fn encode<H: HashKind>(
    store: &ObjectStore<H>,
    plan: &[Request<'_, H>],
    families: &HashMap<Id<H>, Family<H>>,
    options: &PackOptions,
    out: &mut Output<H, impl Write>,
) -> Result<()> {
    let mut window = Window::new(options);
    let mut reader = store.reader();
    for &req in plan {
        let ready = prepare(&mut reader, req, options, std::mem::take(&mut window.spare))?;
        if let Some(family) = families.get(&req.id) {
            let start = out.pos;
            let mut root = options.clone();
            root.depth = options.depth.checked_sub(family.height).ok_or_else(invalid)?;
            window.append_with(req, ready, &root, out, Some(&mut reader))?;
            family.emit(req.id, start, options, out)?;
        } else {
            window.append_with(req, ready, options, out, Some(&mut reader))?;
        }
    }
    Ok(())
}

pub(super) fn write<H: HashKind>(
    store: &ObjectStore<H>,
    plan: &[Request<'_, H>],
    names: &HashMap<Id<H>, u32>,
    families: &HashMap<Id<H>, Family<H>>,
    options: &PackOptions,
    out: &mut Output<H, impl Write>,
) -> Result<()> {
    let workers = fori_core::threads(plan.len() / 64).min(if options.threads == 0 { 4 } else { options.threads });
    // A preferred base must not land in a different window from its
    // descendants. Large single objects should never be buffered twice.
    if workers < 2 || options.preserve_order || plan.iter().any(|r| r.external || r.size > 1 << 20) {
        return encode(store, plan, families, options, out);
    }
    let mut jobs = Vec::new();
    let mut results = Vec::new();
    let mut rest = plan;
    let target = plan.len().div_ceil(workers * 4).clamp(64, 512);
    while !rest.is_empty() {
        let mut size = 0;
        let mut previous = None;
        let mut count = 0;
        for req in rest {
            let name = names.get(&req.id).filter(|&&h| h != 0);
            if size + req.size > 1 << 20 || count >= target && (name.is_none() || name != previous) {
                break;
            }
            previous = name;
            size += req.size;
            count += 1;
        }
        let (chunk, next) = rest.split_at(count);
        let (tx, rx) = mpsc::sync_channel(0);
        jobs.push((chunk, tx));
        results.push(rx);
        rest = next;
    }
    if jobs.len() == 1 {
        return encode(store, plan, families, options, out);
    }
    // Workers take the next unstarted run as they finish. Rendezvous limits
    // outstanding output to one run per worker, even if the first is slow.
    let indexed = out.rows.is_some();
    let queue = Mutex::new(jobs.into_iter());
    thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..workers.min(results.len()) {
            let worker = || -> Result<()> {
                loop {
                    let Some((chunk, tx)) = queue.lock().map_err(|_| invalid())?.next() else { break };
                    let mut part = Output::segment(indexed);
                    let result = encode(store, chunk, families, options, &mut part).map(|()| part);
                    if tx.send(result).is_err() {
                        break;
                    }
                }
                Ok(())
            };
            handles.push(
                thread::Builder::new()
                    .spawn_scoped(scope, worker)
                    .map_err(|e| Error::io("start compressor", "pack", e))?,
            );
        }
        for result in results {
            out.join(result.recv().map_err(|_| invalid())??)?;
        }
        for handle in handles {
            handle.join().map_err(|_| invalid())??;
        }
        Ok(())
    })
}
