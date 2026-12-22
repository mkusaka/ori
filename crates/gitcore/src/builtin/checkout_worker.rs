//! `git checkout--worker`. Ported from builtin/checkout--worker.c.

use crate::config::repo_config;
use crate::entry::Checkout;
use crate::environment::git_default_config;
use crate::parallel_checkout::{packet_to_pc_item, report_result, write_pc_item};
use crate::parse_options::*;
use crate::pkt_line::{LARGE_PACKET_MAX, packet_flush, packet_read};
use crate::repository::{Repository, the_repository};
use std::cell::RefCell;

const USAGE: &[&str] = &["git checkout--worker [<options>]"];

fn worker_loop(state: &Checkout) {
    let mut items = Vec::new();
    let mut packet = Vec::new();
    loop {
        match packet_read(0, &mut packet, LARGE_PACKET_MAX, 0) {
            None => BUG!("packet_read() returned negative value"),
            Some(0) => break,
            Some(_) => items.push(packet_to_pc_item(&packet)),
        }
    }
    for mut item in items {
        write_pc_item(&mut item, state);
        report_result(&item);
    }
    packet_flush(1);
}

pub fn cmd_checkout_worker(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let base_dir: RefCell<OptString> = RefCell::default();
    let options = [opt_string(0, "prefix", &base_dir, "string", "when creating files, prepend <string>")];
    show_usage_with_options_if_asked(&args, USAGE, &options);

    repo_config(Some(the_repository()), &mut |var, value, kvi| git_default_config(var, value, kvi));
    if parse_options(&mut args, prefix, &options, USAGE, 0) > 0 {
        usage_with_options(USAGE, &options);
    }
    drop(options);

    worker_loop(&Checkout {
        base_dir: base_dir.into_inner().unwrap_or_default(),
        // Setting this on a worker won't actually update the index. We just need
        // to tell the checkout machinery to lstat() the written entries, so that
        // we can send this data back to the main process.
        refresh_cache: true,
        ..Checkout::default()
    });
    0
}
