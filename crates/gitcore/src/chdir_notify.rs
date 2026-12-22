//! Callbacks for changes of the current directory. Ported from
//! chdir-notify.c.

use crate::abspath::is_absolute_path;
use crate::path::remove_leading_path;
use crate::trace::TRACE_SETUP;
use crate::usage::b;
use crate::wrapper::{chdir, getcwd};
use std::cell::RefCell;
use std::rc::Rc;

/// Receives the old and the new directory.
pub type ChdirNotifyFn = dyn Fn(&[u8], &[u8]);

thread_local! {
    static ENTRIES: RefCell<Vec<(usize, Rc<ChdirNotifyFn>)>> = const { RefCell::new(Vec::new()) };
}

/// The result identifies the entry for [`unregister`].
pub fn register(cb: impl Fn(&[u8], &[u8]) + 'static) -> usize {
    ENTRIES.with_borrow_mut(|e| {
        let id = e.last().map_or(0, |(id, _)| id + 1);
        e.push((id, Rc::new(cb)));
        id
    })
}

pub fn unregister(id: usize) {
    ENTRIES.with_borrow_mut(|e| e.retain(|(i, _)| *i != id));
}

/// Changes the directory and calls the callbacks in registration order.
/// On failure returns false with `errno` set.
pub fn chdir_notify(new_cwd: &[u8]) -> bool {
    let Some(old_cwd) = getcwd() else { return false };
    if chdir(new_cwd) < 0 {
        return false;
    }
    trace_printf_key!(&TRACE_SETUP, "setup: chdir from '{}' to '{}'", b(&old_cwd), b(new_cwd));
    let entries = ENTRIES.with_borrow(Clone::clone);
    for (_, cb) in entries {
        cb(&old_cwd, new_cwd);
    }
    true
}

pub fn reparent_relative_path(old_cwd: &[u8], new_cwd: &[u8], path: &[u8]) -> Vec<u8> {
    if is_absolute_path(path) {
        return path.to_vec();
    }
    remove_leading_path(&xstrfmt!("{}/{}", b(old_cwd), b(path)), Some(new_cwd))
}
