//! `--rotate-to` and `--skip-to`. Ported from diffcore-rotate.c.
//!
//! Copyright (C) 2021, Google LLC.
//! Based on diffcore-order.c, which is Copyright (C) 2005, Junio C Hamano

use crate::diff::DiffOptions;
use crate::usage::b;
use std::cmp::Ordering;

pub fn diffcore_rotate(opt: &mut DiffOptions) {
    let Some(target) = &opt.rotate_to else { return };
    if opt.queue.is_empty() {
        return;
    }
    let position = opt.queue.iter().position(|p| match target[..].cmp(&p.two.path()) {
        Ordering::Equal => true,
        Ordering::Less => !opt.rotate_to_strict, // now past the target pathname
        Ordering::Greater => false,
    });
    let Some(position) = position else {
        // we did not find the specified path
        if opt.rotate_to_strict {
            die!("No such path '{}' in the diff", b(target));
        }
        return;
    };
    if opt.skip_instead_of_rotate {
        opt.queue.drain(..position);
    } else {
        opt.queue.rotate_left(position);
    }
}
