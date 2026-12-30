use std::io::{self, BufWriter, Write};

/// Buffer a private object or pack draft. Callers must explicitly flush
/// before publication: dropping a failed draft must not retry a write.
pub struct DraftWriter<W: Write>(Option<BufWriter<W>>);

impl<W: Write> DraftWriter<W> {
    pub fn new(writer: W) -> Self {
        Self(Some(BufWriter::new(writer)))
    }

    pub(crate) fn with_capacity(capacity: usize, writer: W) -> Self {
        Self(Some(BufWriter::with_capacity(capacity, writer)))
    }

    fn buffer(&mut self) -> &mut BufWriter<W> {
        self.0.as_mut().expect("only consumed writers lose their buffer")
    }

    pub(crate) fn get_ref(&self) -> &W {
        self.0.as_ref().expect("only consumed writers lose their buffer").get_ref()
    }

    pub(crate) fn get_mut(&mut self) -> &mut W {
        self.buffer().get_mut()
    }

    pub(crate) fn discard_buffer(mut self) -> W {
        self.0.take().expect("unconsumed writer").into_parts().0
    }

    pub(crate) fn finish(mut self) -> io::Result<W> {
        self.flush()?;
        Ok(self.discard_buffer())
    }
}

impl<W: Write> Write for DraftWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buffer().write(bytes)
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.buffer().write_all(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.buffer().flush()
    }
}

impl<W: Write> Drop for DraftWriter<W> {
    fn drop(&mut self) {
        if let Some(writer) = self.0.take() {
            drop(writer.into_parts());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct ShortWrite(Vec<Vec<u8>>);

    impl Write for ShortWrite {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.push(bytes.to_vec());
            match self.0.len() {
                1 => Ok(2),
                2 => Err(io::ErrorKind::StorageFull.into()),
                _ => panic!("retried a failed draft"),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn no_retry_after_partial_flush_or_spill() {
        for spill in [false, true] {
            let mut sink = ShortWrite::default();
            let mut draft = DraftWriter::with_capacity(8, &mut sink);
            draft.write_all(b"abcdef").unwrap();
            let error = if spill {
                let error = draft.write_all(b"more").unwrap_err();
                drop(draft);
                error
            } else {
                draft.finish().err().unwrap()
            };
            assert_eq!(error.kind(), io::ErrorKind::StorageFull);
            assert_eq!(sink.0, [b"abcdef".as_slice(), b"cdef"]);
        }
    }

    #[test]
    fn only_explicit_flushes_reach_the_sink() {
        let mut bytes = Vec::new();
        let mut draft = DraftWriter::new(&mut bytes);
        draft.write_all(b"prefix").unwrap();
        draft.flush().unwrap();
        draft.write_all(b"abandoned").unwrap();
        drop(draft);
        assert_eq!(bytes, b"prefix");
        let mut draft = DraftWriter::new(bytes);
        draft.write_all(b"suffix").unwrap();
        assert_eq!(draft.finish().unwrap(), b"prefixsuffix");
    }
}
