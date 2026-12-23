//! Placeholders for the server side of fetching.
//!
//! Waits for upload-pack.c.

use crate::pkt_line::PacketReader;
use crate::repository::Repository;

pub(super) fn upload_pack_advertise(_r: &'static Repository) -> Vec<u8> {
    die!("not ported: upload-pack.c")
}

pub(super) fn upload_pack_v2(_r: &'static Repository, _request: &mut PacketReader<'_>) -> i32 {
    die!("not ported: upload-pack.c")
}
