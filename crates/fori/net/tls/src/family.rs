//! Filter DNS results at the TCP hop, not the HTTP or TLS identity.
use std::{
    io,
    net::{IpAddr, SocketAddr},
};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum IpFamily {
    #[default]
    All = 0,
    V4 = 1,
    V6 = 2,
}

impl TryFrom<u8> for IpFamily {
    type Error = io::Error;

    fn try_from(value: u8) -> io::Result<Self> {
        match value {
            0 => Ok(Self::All),
            1 => Ok(Self::V4),
            2 => Ok(Self::V6),
            _ => Err(io::Error::other("invalid HTTP address family")),
        }
    }
}

impl IpFamily {
    pub async fn resolve(self, host: &str, port: u16, address: Option<IpAddr>) -> io::Result<Vec<SocketAddr>> {
        // A literal host has no DNS choice. A configured DNS answer still has to match.
        let mut addresses = if let Some(ip) = address {
            vec![SocketAddr::new(ip, port)]
        } else if let Ok(ip) = host.parse() {
            return Ok(vec![SocketAddr::new(ip, port)]);
        } else {
            smol::net::resolve((host, port)).await?
        };
        match self {
            Self::All => (),
            Self::V4 => addresses.retain(SocketAddr::is_ipv4),
            Self::V6 => addresses.retain(SocketAddr::is_ipv6),
        }
        if addresses.is_empty() {
            return Err(io::Error::other("no matching HTTP address"));
        }
        Ok(addresses)
    }
}
