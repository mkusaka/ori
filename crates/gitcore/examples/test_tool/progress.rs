//! Port of t/helper/test-progress.c.

use gitcore::progress::*;
use gitcore::repository::the_repository;
use gitcore::usage::b;
use gitcore::{die, stdio, strbuf};

/// `strtoull()` for plain decimal numbers.
fn number(s: &[u8]) -> (u64, &[u8]) {
    let n = s.iter().take_while(|c| c.is_ascii_digit()).count();
    (std::str::from_utf8(&s[..n]).unwrap().parse().unwrap_or(0), &s[n..])
}

pub fn cmd_progress(_: &mut Vec<Vec<u8>>) -> i32 {
    let mut progress: Option<Progress> = None;
    let mut line = Vec::new();
    set_progress_testing();
    while strbuf::getline(&mut line, &mut stdio::stdin()) {
        let invalid = || -> ! { die!("invalid input: '{}'", b(&line)) };
        if let Some(rest) = line.strip_prefix(b"start ") {
            let (total, title) = number(rest);
            let title = match title {
                [] => b"Working hard",
                [b' ', title @ ..] => title,
                _ => invalid(),
            };
            progress = Some(start_progress(the_repository(), std::str::from_utf8(title).unwrap(), total));
        } else if let Some(rest) = line.strip_prefix(b"progress ") {
            let (n, []) = number(rest) else { invalid() };
            if let Some(p) = &mut progress {
                p.display(n);
            }
        } else if let Some(rest) = line.strip_prefix(b"throughput ") {
            let (bytes, [b' ', rest @ ..]) = number(rest) else { invalid() };
            let (ms, []) = number(rest) else { invalid() };
            set_progress_test_ns(ms * 1_000_000);
            if let Some(p) = &mut progress {
                p.throughput(bytes);
            }
        } else if line == b"update" {
            progress_test_force_update();
        } else if line == b"stop" {
            if let Some(p) = progress.take() {
                p.stop();
            }
        } else {
            invalid();
        }
    }
    0
}
