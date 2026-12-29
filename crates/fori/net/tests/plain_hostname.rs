//! Exercise hostname resolution through the HTTP connector, not a numeric address.
#![forbid(unsafe_code)]
#![cfg(feature = "http")]

use std::net::{Ipv4Addr, TcpListener};

#[test]
fn resolve_localhost() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let address = listener.local_addr()?;
    let uri = format!("http://localhost:{}/", address.port()).parse()?;
    let (stream, version) = smol::block_on(fori_net::http::plain(uri))?;
    assert_eq!(version, hyper::Version::HTTP_11);
    assert_eq!(stream.peer_addr()?, address);
    Ok(())
}
