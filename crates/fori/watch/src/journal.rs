//! A suffix of a single root's history. Positions measure bytes (including
//! separators). A gap consumes one position which no path can ever occupy.
//! The adapter supplies a fresh epoch per subscription and a fresh cookie per
//! request. It must deliver events in order, including the cookie itself.
use fori_core::watch::{Cursor, MAX_EVENTS};

#[derive(Clone)]
pub(crate) struct Journal {
    floor: Option<Cursor>,
    events: Vec<u8>,
    barrier: Barrier,
}

#[derive(Clone, Copy)]
enum Barrier {
    Idle,
    Waiting(u128),
    Delivered,
}

pub(crate) struct Answer<'a> {
    pub through: Cursor,
    pub suffix: Option<&'a [u8]>,
}

impl Journal {
    pub(crate) fn new(epoch: u128) -> Self {
        Self { floor: Some(Cursor { epoch, position: 0 }), events: Vec::new(), barrier: Barrier::Idle }
    }

    fn end(&self) -> Option<Cursor> {
        let mut end = self.floor?;
        end.position = end.position.checked_add(self.events.len() as u64)?;
        Some(end)
    }

    fn lost(&mut self) {
        // At exhaustion this journal can no longer issue tokens, even after
        // another gap. Only a new subscription can revive it.
        self.floor = self.end().and_then(|c| Some(Cursor { position: c.position.checked_add(1)?, ..c }));
        self.events.clear();
        self.barrier = Barrier::Idle;
    }

    pub(crate) fn record(&mut self, relative: &[u8]) {
        if relative.is_empty() || relative.contains(&0) || relative.len() >= MAX_EVENTS - self.events.len() {
            self.lost();
            return;
        }
        self.events.extend_from_slice(relative);
        self.events.push(0);
    }

    pub(crate) fn begin(&mut self, cookie: u128) {
        self.barrier = Barrier::Waiting(cookie);
    }

    pub(crate) fn observe(&mut self, cookie: u128) {
        if matches!(self.barrier, Barrier::Waiting(k) if k == cookie) {
            self.barrier = Barrier::Delivered;
        }
    }

    pub(crate) fn delivered(&self) -> bool {
        matches!(self.barrier, Barrier::Delivered)
    }

    /// No answer (not even a baseline) without proof of delivery. Reading
    /// consumes the proof, not the log: other readers keep their own cursors.
    pub(crate) fn finish(&mut self, since: Option<Cursor>) -> Option<Answer<'_>> {
        if !self.delivered() {
            return None;
        }
        self.barrier = Barrier::Idle;
        let through = self.end()?;
        let floor = self.floor?;
        let suffix = since.and_then(|c| {
            if c.epoch != floor.epoch {
                return None;
            }
            let offset = usize::try_from(c.position.checked_sub(floor.position)?).ok()?;
            let (prefix, suffix) = self.events.split_at_checked(offset)?;
            (prefix.is_empty() || prefix.ends_with(&[0])).then_some(suffix)
        });
        Some(Answer { through, suffix })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct State {
        journal: Journal,
        // Independent oracle: invalidate each reader on loss, otherwise
        // append changes to its private list until it reads again.
        readers: [(Option<Cursor>, Option<Vec<u8>>); 2],
    }

    fn explore(s: State, depth: u32) -> usize {
        if depth == 0 {
            return 1;
        }
        let mut count = 0;
        for step in 0..6 {
            let mut next = s.clone();
            let j = &mut next.journal;
            match step {
                0 | 1 => {
                    let path: &[u8] = if step == 0 { b"a" } else { b"dir/" };
                    j.record(path);
                    for (_, pending) in &mut next.readers {
                        if let Some(p) = pending {
                            p.extend_from_slice(path);
                            p.push(0);
                        }
                    }
                }
                2 | 3 => {
                    if step == 2 {
                        j.lost();
                    } else {
                        *j = Journal::new(u128::from(depth));
                    }
                    for (_, pending) in &mut next.readers {
                        *pending = None;
                    }
                }
                _ => {
                    let (since, expected) = &mut next.readers[step - 4];
                    let cookie = u128::from(depth);
                    j.begin(cookie);
                    j.observe(cookie + 1);
                    assert!(j.finish(*since).is_none());
                    j.observe(cookie);
                    let Some(answer) = j.finish(*since) else { panic!("missing barrier") };
                    assert_eq!(answer.suffix, expected.as_deref());
                    *since = Some(answer.through);
                    *expected = Some(Vec::new());
                    assert!(j.finish(*since).is_none());
                }
            }
            count += explore(next, depth - 1);
        }
        count
    }

    #[test]
    fn every_short_history_with_two_readers() {
        let s = State { journal: Journal::new(0), readers: Default::default() };
        assert_eq!(explore(s, 7), 279_936);
    }

    #[test]
    fn every_order_of_two_delivery_barriers() {
        // The reader histories above treat a successful request as atomic.
        // Split it here: a late cookie from the old request, loss during a
        // request, or a second finish must never manufacture a proof.
        #[derive(Clone, Copy, PartialEq)]
        enum Step {
            Ask(u128),
            See(u128),
            File,
            Gap,
            Finish,
        }
        use Step::*;
        fn orders(history: &mut [Step], pos: usize) -> usize {
            if pos < history.len() {
                let mut count = 0;
                for n in pos..history.len() {
                    history.swap(n, pos);
                    count += orders(history, pos + 1);
                    history.swap(n, pos);
                }
                return count;
            }
            let mut j = Journal::new(0);
            let first = j.end();
            for (n, step) in history.iter().enumerate() {
                match *step {
                    Ask(k) => j.begin(k),
                    See(k) => j.observe(k),
                    File => j.record(b"f"),
                    Gap => j.lost(),
                    Finish => {
                        // Compute entitlement from the prefix, not the journal state.
                        let past = &history[..n];
                        let last = past.iter().rposition(|s| matches!(s, Ask(_) | Gap));
                        let entitled = last.is_some_and(|i| {
                            let Ask(k) = past[i] else { return false };
                            let request = &past[i + 1..];
                            request.iter().position(|s| *s == See(k)).is_some_and(|p| !request[p..].contains(&Finish))
                        });
                        let answer = j.finish(first);
                        assert_eq!(answer.is_some(), entitled);
                        if let Some(answer) = answer {
                            let files: &[u8] = if past.contains(&File) { b"f\0" } else { b"" };
                            assert_eq!(answer.suffix, (!past.contains(&Gap)).then_some(files));
                        }
                    }
                }
            }
            1
        }
        assert_eq!(orders(&mut [Ask(1), See(1), Ask(2), See(2), File, Gap, Finish, Finish], 0), 40_320);
    }

    #[test]
    fn overflow_loss_and_boundaries() {
        let mut j = Journal::new(7);
        let first = j.end().unwrap();
        j.record(b"abc");
        for position in [1, 3, 5, u64::MAX] {
            j.begin(1);
            j.observe(1);
            assert!(j.finish(Some(Cursor { position, ..first })).unwrap().suffix.is_none());
        }
        j.begin(2);
        j.observe(2);
        j.record(&vec![b'a'; MAX_EVENTS - 4]);
        assert!(!j.delivered());
        j.begin(3);
        j.observe(3);
        assert!(j.finish(Some(first)).unwrap().suffix.is_none());
        j.floor = Some(Cursor { position: u64::MAX, ..first });
        j.lost();
        j.lost();
        j.begin(4);
        j.observe(4);
        assert!(j.finish(None).is_none());
    }
}
