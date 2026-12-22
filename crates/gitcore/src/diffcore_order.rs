//! `-O<orderfile>`. Ported from diffcore-order.c.
//!
//! Copyright (C) 2005 Junio C Hamano

use crate::diffcore::DiffQueue;
use crate::usage::b;
use crate::wildmatch::wildmatch;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::sync::OnceLock;

/// The patterns of the first file that was asked for.
static ORDER: OnceLock<Vec<Vec<u8>>> = OnceLock::new();

fn prepare_order(orderfile: &[u8]) -> &'static [Vec<u8>] {
    ORDER.get_or_init(|| {
        let Ok(contents) = std::fs::read(OsStr::from_bytes(orderfile)) else {
            die_errno!("failed to read orderfile '{}'", b(orderfile));
        };
        contents.split(|&c| c == b'\n').filter(|line| !line.is_empty() && line[0] != b'#').map(<[u8]>::to_vec).collect()
    })
}

/// The number of the first pattern that matches the path or a directory of it.
fn match_order(order: &[Vec<u8>], path: &[u8]) -> usize {
    let matches = |pattern: &[u8]| {
        let mut p = path;
        while !p.is_empty() {
            if wildmatch(pattern, p, 0) {
                return true;
            }
            let Some(slash) = p.iter().rposition(|&c| c == b'/') else { break };
            p = &p[..slash];
        }
        false
    };
    order.iter().position(|pattern| matches(pattern)).unwrap_or(order.len())
}

/// Sorts objects by the patterns in a file, and keeps the order otherwise.
pub fn order_objects<T, P: AsRef<[u8]>>(orderfile: &[u8], obj_path: impl Fn(&T) -> P, objs: &mut [T]) {
    if objs.is_empty() {
        return;
    }
    let order = prepare_order(orderfile);
    objs.sort_by_cached_key(|obj| match_order(order, obj_path(obj).as_ref()));
}

pub fn diffcore_order(queue: &mut DiffQueue, orderfile: &[u8]) {
    order_objects(orderfile, |pair| pair.two.path(), queue);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_match() {
        let order = [b"*.h".to_vec(), b"src".to_vec(), b"*.c".to_vec()];
        let position = |path: &[u8]| match_order(&order, path);
        assert_eq!(position(b"src/a.h"), 0);
        assert_eq!(position(b"src/deep/a.c"), 1);
        assert_eq!(position(b"lib/a.c"), 2);
        assert_eq!(position(b"README"), 3);
    }
}
