//! A bundle is a local advertisement followed by one precomputed pack.
//! Keep the opened file attached to its header; never reopen it to receive.
use crate::bundle::Source;
use fori_core::{Format, HashKind, Id};
use fori_net::{
    protocol::Reference,
    session::{Negotiated, Session},
};
use std::{
    io::{self, Read},
    path::Path,
};

pub(crate) enum Transport<T> {
    Wire(T),
    Bundle(Source),
    Helper(Box<super::helper::Batch>),
}
pub(crate) type Peer = Transport<Negotiated>;
pub(crate) type Download<H> = Transport<Session<H>>;

pub(crate) fn is_bundle(path: &Path) -> bool {
    let mut signature = [0u8; 16];
    path.is_file()
        && std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut signature)).is_ok()
        && matches!(&signature, b"# v2 git bundle\n" | b"# v3 git bundle\n")
}

impl Peer {
    pub(crate) fn format(&self) -> Format {
        match self {
            Self::Wire(peer) => peer.format(),
            Self::Bundle(source) => source.header.format,
            Self::Helper(batch) => batch.format,
        }
    }

    /// V2 can start with fetch. Legacy peers still have an advertisement to drain.
    pub(crate) fn download_ids<H: HashKind>(self) -> io::Result<Download<H>> {
        match self {
            Self::Wire(peer) if peer.is_v2() && peer.format() == H::FORMAT => peer.by_id().map(Download::Wire),
            peer => peer.list(|_| Ok(())),
        }
    }

    pub(crate) fn list<H: HashKind>(
        self,
        mut emit: impl FnMut(Reference<'_, H>) -> io::Result<()>,
    ) -> io::Result<Download<H>> {
        match self {
            Self::Wire(peer) => peer.list(emit).map(Transport::Wire),
            Self::Helper(batch) => {
                if H::FORMAT != batch.format {
                    return Err(io::Error::other("remote helper uses a different object format"));
                }
                batch.emit(emit)?;
                Ok(Transport::Helper(batch))
            }
            Self::Bundle(source) => {
                if source.header.format != H::FORMAT {
                    return Err(io::Error::other("bundle uses a different hash algorithm"));
                }
                // transport.c:get_refs_from_bundle prepends each header row.
                for (name, hex) in source.header.refs.iter().rev() {
                    let id = Id::<H>::parse(hex).map_err(io::Error::other)?;
                    let symref = if name == b"HEAD" { source.helper_head.as_deref() } else { None };
                    emit(Reference { name, id: Some(id), symref, peeled: None })?;
                }
                Ok(Transport::Bundle(source))
            }
        }
    }
}

impl<H: HashKind> Download<H> {
    pub(crate) fn supports_depth(&self) -> bool {
        matches!(self, Self::Helper(_)) || matches!(self,Self::Wire(s) if s.supports_depth())
    }
    pub(crate) fn supports_depth_request(&self, depth: &fori_net::protocol::Depth) -> bool {
        match self {
            Self::Wire(session) => session.supports_depth_request(depth),
            Self::Helper(_) => matches!(depth, fori_net::protocol::Depth::Absolute(_)),
            Self::Bundle(_) => false,
        }
    }
    pub(crate) fn supports_filter(&self) -> bool {
        matches!(self,Self::Wire(s) if s.supports_filter())
    }
    pub(crate) fn shallow(&self) -> bool {
        matches!(self,Self::Wire(s) if !s.shallow.is_empty())
    }
    pub(crate) fn finish(self) -> io::Result<()> {
        match self {
            Self::Wire(s) => s.finish(),
            Self::Bundle(_) => Ok(()),
            Self::Helper(batch) => batch.finish(),
        }
    }
    pub(crate) fn remote_shallow(&self) -> &[Id<H>] {
        match self {
            Self::Wire(s) => &s.shallow,
            _ => &[],
        }
    }
}
