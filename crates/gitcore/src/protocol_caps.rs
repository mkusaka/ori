//! The `object-info` capability of protocol version 2. Ported from
//! protocol-caps.c.

use crate::cstdlib::c_str;
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::object::ObjectType;
use crate::odb::{
    OBJECT_INFO_LOOKUP_REPLACE, OBJECT_INFO_QUICK, OBJECT_INFO_SKIP_FETCH_OBJECT, ObjectInfo, WANT_SIZE, WANT_TYPE,
};
use crate::pkt_line::{PacketReadStatus, PacketReader, PacketWriter, packet_flush};
use crate::repository::Repository;
use crate::usage::b;

#[derive(Default)]
struct RequestedInfo {
    size: bool,
    type_: bool,
}

/// Neither fetches an object that we do not have nor scans the packs again when
/// it is not found.
fn get_object_info(r: &'static Repository, oid: &ObjectId) -> Option<(ObjectType, usize)> {
    let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE);
    let flags = OBJECT_INFO_LOOKUP_REPLACE | OBJECT_INFO_SKIP_FETCH_OBJECT | OBJECT_INFO_QUICK;
    r.objects().read_object_info(oid, Some(&mut oi), flags).ok()?;
    (oi.type_ != ObjectType::None).then_some((oi.type_, oi.size))
}

/// Validates and sends the requested info back to the client. Any errors
/// detected are returned as they are detected.
fn send_info(r: &'static Repository, writer: &PacketWriter, oid_str_list: &[Vec<u8>], info: &RequestedInfo) {
    if oid_str_list.is_empty() {
        return;
    }
    if info.size {
        writer.write(format_args!("size"));
    }
    if info.type_ {
        writer.write(format_args!("type"));
    }
    for oid_str in oid_str_list {
        let Some(oid) = get_oid_hex(oid_str, r.hash_algo()) else {
            writer.error(format_args!("object-info: protocol error, expected to get oid, not '{}'", b(oid_str)));
            continue;
        };
        let mut send_buffer = oid_str.clone();
        match get_object_info(r, &oid) {
            // An object that the server does not know has just a space.
            None => send_buffer.push(b' '),
            Some((object_type, object_size)) => {
                if info.size {
                    addf!(send_buffer, " {}", object_size);
                }
                if info.type_ {
                    addf!(send_buffer, " {}", object_type.name());
                }
            }
        }
        writer.write(format_args!("{}", b(&send_buffer)));
    }
}

pub fn cap_object_info(r: &'static Repository, request: &mut PacketReader<'_>) -> i32 {
    let mut info = RequestedInfo::default();
    let writer = PacketWriter::new(1);
    let mut oid_str_list = Vec::new();

    while request.read() == PacketReadStatus::Normal {
        let line = c_str(request.line().unwrap_or_default());
        if line == b"size" {
            info.size = true;
        } else if line == b"type" {
            info.type_ = true;
        } else if let Some(arg) = line.strip_prefix(b"oid ") {
            oid_str_list.push(arg.to_vec());
        } else {
            writer.error(format_args!("object-info: unexpected line: '{}'", b(line)));
        }
    }
    if request.status != PacketReadStatus::Flush {
        writer.error(format_args!("object-info: expected flush after arguments"));
        die!("object-info: expected flush after arguments");
    }
    send_info(r, &writer, &oid_str_list, &info);
    packet_flush(1);
    0
}
