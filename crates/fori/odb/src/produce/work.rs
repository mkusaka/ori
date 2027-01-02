//! Parallelize both matching and compression. Each job writes a standalone
//! run: OFS distances are relative, so concatenation needs no backpatching.
use super::{ObjectStore, Output, PackOptions, Reader, Request, Window, families::Family, invalid, prepare};
use fori_core::{Error, HashKind, Id, Result};
use std::{
    collections::HashMap,
    io::Write,
    sync::{Mutex, mpsc},
    thread,
};

fn encode<H: HashKind>(
    window: &mut Window<H>,
    reader: &mut Reader<'_, H>,
    plan: &[Request<'_, H>],
    families: &HashMap<Id<H>, Family<H>>,
    options: &PackOptions,
    out: &mut Output<H, impl Write>,
) -> Result<()> {
    for &req in plan {
        if out.rows.is_some()
            && !req.external
            && req.kind == fori_core::ObjectKind::Blob
            && req.size > 32 << 20
            && req.data.is_none()
        {
            // These blobs are too large for the delta window anyway.
            let start = out.pos;
            out.stream_entry(reader, req, options, &mut window.z)?;
            if let Some(family) = families.get(&req.id) {
                family.emit(req.id, start, options, out)?;
            }
            continue;
        }
        let ready = prepare(reader, req, options, std::mem::take(&mut window.spare))?;
        if let Some(family) = families.get(&req.id) {
            let start = out.pos;
            let mut root = options.clone();
            root.depth = options.depth.checked_sub(family.height).ok_or_else(invalid)?;
            window.append_with(req, ready, &root, out, Some(reader))?;
            family.emit(req.id, start, options, out)?;
        } else {
            window.append_with(req, ready, options, out, Some(reader))?;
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
    // descendants. Keep large unnamed objects together too: there is no
    // path boundary at which to split their delta family safely.
    let hint = |r: &Request<'_, H>| names.get(&r.id).copied().filter(|&h| h != 0);
    // Don't allocate several compression windows for less than one window's
    // worth of input, even when the tiny blobs come with trees and commits.
    let tiny = options.threads == 0
        && out.rows.is_some()
        && plan.len() <= 4096
        && plan.iter().try_fold(256u64 << 10, |left, r| left.checked_sub(r.size)).is_some();
    let mut serial = || encode(&mut Window::new(options), &mut store.reader(), plan, families, options, out);
    if workers < 2
        || tiny
        || options.preserve_order
        || plan.iter().any(|r| r.external || r.size > 1 << 20 && hint(r).is_none())
    {
        return serial();
    }
    let mut jobs = Vec::new();
    let mut rest = plan;
    let target = plan.len().div_ceil(workers * 4).clamp(64, 512);
    while !rest.is_empty() {
        let mut size = 0u64;
        let mut previous = None;
        let mut count = 0;
        for req in rest {
            let name = hint(req);
            // The first entry may itself require the streaming writer.
            if count != 0
                && (size.saturating_add(req.size) > 1 << 20 || count >= target)
                && (name.is_none() || name != previous)
            {
                break;
            }
            previous = name;
            size = size.saturating_add(req.size);
            count += 1;
        }
        let (chunk, next) = rest.split_at(count);
        // Never cut a name run at the buffer limit: every cut can
        // force a second full-size base. Stream these jobs on the writer.
        jobs.push((chunk, size > 1 << 20));
        rest = next;
    }
    let direct = jobs.iter().filter(|(_, stream)| *stream).count();
    if jobs.len() == 1 || direct == jobs.len() {
        return serial();
    }
    // Workers take the next unstarted run as they finish. Rendezvous limits
    // outstanding output to one run per worker, even if the first is slow.
    let indexed = out.rows.is_some();
    let workers = (workers - usize::from(direct != 0)).min(jobs.len() - direct);
    let queue = Mutex::new(jobs.iter().filter_map(|&(chunk, stream)| (!stream).then_some(chunk)));
    thread::scope(|scope| {
        let mut handles = Vec::new();
        let mut results = Vec::new();
        let (order, next) = mpsc::sync_channel(workers);
        for slot in 0..workers {
            let order = order.clone();
            let queue = &queue;
            let (tx, rx) = mpsc::sync_channel(0);
            results.push(rx);
            let worker = move || -> Result<()> {
                let mut window = Window::new(options);
                let mut reader = store.reader();
                loop {
                    // Announce the worker in claim order. Each worker has
                    // only one outstanding result, so this fits even when
                    // the writer is busy. No channel per planned run.
                    let mut pending = queue.lock().map_err(|_| invalid())?;
                    let Some(chunk) = pending.next() else { break };
                    if order.send(slot).is_err() {
                        break;
                    }
                    drop(pending);
                    let mut part = Output::segment(indexed);
                    let result = encode(&mut window, &mut reader, chunk, families, options, &mut part).map(|()| part);
                    // Retain the codecs and scratch space, never the bases
                    // or offsets: each run starts at a new origin.
                    window.bases.clear();
                    window.bytes = 0;
                    window.written.clear();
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
        drop(order);
        for &(chunk, stream) in &jobs {
            if stream {
                encode(&mut Window::new(options), &mut store.reader(), chunk, families, options, out)?;
                continue;
            }
            let slot = next.recv().map_err(|_| invalid())?;
            let result = results.get(slot).ok_or_else(invalid)?;
            out.join(result.recv().map_err(|_| invalid())??)?;
        }
        for handle in handles {
            handle.join().map_err(|_| invalid())??;
        }
        Ok(())
    })
}
