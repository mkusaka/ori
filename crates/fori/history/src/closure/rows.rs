use fori_core::{Error, HashKind, Result};
use fori_diff::{TreeEntry, TreeIter};

/// Within one route, successive versions often have identical runs of entries.
/// Reuse only complete records whose exact bytes have already been visited.
#[derive(Default)]
pub(super) struct Recent {
    route: Option<u64>,
    bytes: Vec<u8>,
    offsets: Vec<usize>,
    next: Vec<usize>,
}

impl Recent {
    pub(super) fn scan<H: HashKind>(
        &mut self,
        route: u64,
        data: &[u8],
        mut visit: impl FnMut(TreeEntry<'_, H>) -> Result<()>,
    ) -> Result<()> {
        if data.len() > 64 * 1024 {
            self.route = None;
            return TreeIter::<H>::new(data).try_for_each(|row| visit(row?));
        }
        self.next.clear();
        let (mut prefix, mut suffix, mut start) = (0, 0, 0);
        if self.route == Some(route) {
            let head = equal(self.bytes.as_chunks::<16>().0.iter(), data.as_chunks::<16>().0.iter()) * 16;
            let head = head + equal(self.bytes[head..].iter(), data[head..].iter());
            let complete = self.offsets.partition_point(|&at| at <= head).saturating_sub(1);
            let replay = complete.saturating_sub(1);
            prefix = self.offsets[complete];
            start = self.offsets[replay];
            self.next.extend_from_slice(&self.offsets[..replay]);

            let tail = equal(self.bytes.rchunks_exact(16), data.rchunks_exact(16)) * 16;
            suffix = tail
                + equal(self.bytes[..self.bytes.len() - tail].iter().rev(), data[..data.len() - tail].iter().rev());
        }
        let mut rows = TreeIter::<H>::new(&data[start..]);
        while rows.remaining() != 0 {
            let remaining = rows.remaining();
            let at = data.len() - remaining;
            let row = rows.next().ok_or_else(|| Error::corrupt("tree entry"))??;
            self.next.push(at);
            // The first suffix entry still checks ordering against the last
            // changed entry. Stop only if parsing reached a known boundary.
            if remaining <= suffix
                && let Ok(i) = self.offsets.binary_search(&(self.bytes.len() - remaining))
            {
                self.next.extend(self.offsets[i + 1..].iter().map(|&old| data.len() - (self.bytes.len() - old)));
                break;
            }
            if at >= prefix {
                visit(row)?;
            }
        }
        if self.next.last() != Some(&data.len()) {
            self.next.push(data.len());
        }
        std::mem::swap(&mut self.offsets, &mut self.next);
        self.bytes.clear();
        self.bytes.extend_from_slice(data);
        self.route = Some(route);
        Ok(())
    }
}

fn equal<T: PartialEq>(a: impl Iterator<Item = T>, b: impl Iterator<Item = T>) -> usize {
    a.zip(b).take_while(|(a, b)| a == b).count()
}

#[test]
fn reuse_complete_records_but_check_the_join() -> Result<()> {
    use fori_core::{Id, Sha1};
    let id = Id::<Sha1>::null();
    let encode = |names: &[u8]| -> Result<Vec<u8>> {
        let mut tree = Vec::new();
        for name in names {
            fori_diff::append_entry(
                &mut tree,
                TreeEntry { name: std::slice::from_ref(name), item: fori_diff::Item { mode: 0o100644, id } },
            )?;
        }
        Ok(tree)
    };
    let mut recent = Recent::default();
    recent.scan::<Sha1>(0, &encode(b"ace")?, |_| Ok(()))?;
    let mut visited = Vec::new();
    recent.scan::<Sha1>(0, &encode(b"ade")?, |row| {
        visited.extend_from_slice(row.name);
        Ok(())
    })?;
    assert_eq!(visited, b"d");
    assert!(recent.scan::<Sha1>(0, &encode(b"afe")?, |_| Ok(())).is_err());
    Ok(())
}
