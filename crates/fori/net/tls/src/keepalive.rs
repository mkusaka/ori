//! Shared TCP policy for the plain HTTP and TLS workers.
use rustix::net::sockopt;
use std::{env, os::fd::AsFd, time::Duration};

pub const KEYS: [&str; 3] = ["GIT_TCP_KEEPIDLE", "GIT_TCP_KEEPINTVL", "GIT_TCP_KEEPCNT"];

pub fn configure(socket: impl AsFd) {
    let values = KEYS.map(|key| env::var(key).ok().and_then(|s| s.parse().ok()));
    apply(socket, values);
}

fn apply(socket: impl AsFd, [idle, interval, count]: [Option<u32>; 3]) {
    // Like curl, treat OS-specific limits on probe timing as best effort.
    if sockopt::set_socket_keepalive(&socket, true).is_err() {
        return;
    }
    let _ = sockopt::set_tcp_keepidle(&socket, Duration::from_secs(idle.unwrap_or(60).into()));
    let _ = sockopt::set_tcp_keepintvl(&socket, Duration::from_secs(interval.unwrap_or(60).into()));
    let _ = sockopt::set_tcp_keepcnt(socket, count.unwrap_or(9));
}

#[test]
fn tcp_probe_settings() -> std::io::Result<()> {
    use std::net::{TcpListener, TcpStream};
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let socket = TcpStream::connect(listener.local_addr()?)?;
    for (values, expected) in [([None; 3], [60, 60, 9]), ([Some(71), Some(12), Some(4)], [71, 12, 4])] {
        apply(&socket, values);
        assert!(sockopt::socket_keepalive(&socket)?);
        assert_eq!(sockopt::tcp_keepidle(&socket)?, Duration::from_secs(expected[0]));
        assert_eq!(sockopt::tcp_keepintvl(&socket)?, Duration::from_secs(expected[1]));
        assert_eq!(u64::from(sockopt::tcp_keepcnt(&socket)?), expected[2]);
    }
    Ok(())
}
