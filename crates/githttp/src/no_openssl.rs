//! imap-send without OpenSSL, as upstream builds it on macOS; see openssl.rs.
//! Nothing of this is reached, because the callers check [`AVAILABLE`].

use gitcore::eprintf;

pub const AVAILABLE: bool = false;

pub enum Ssl {}

impl Ssl {
    pub fn new(_fd: [i32; 2], _host: &[u8], _verify: bool, _use_tls_only: bool) -> Option<Ssl> {
        eprintf!("SSL requested, but SSL support is not compiled in\n");
        None
    }

    pub fn connect(&mut self, _host: &[u8], _verify: bool) -> bool {
        match *self {}
    }

    pub fn perror(&self, _ret: isize) {
        match *self {}
    }

    pub fn read(&mut self, _buf: &mut [u8]) -> isize {
        match *self {}
    }

    pub fn write(&mut self, _buf: &[u8]) -> isize {
        match *self {}
    }

    pub fn shutdown(self) {
        match self {}
    }
}

pub fn base64(_raw: &[u8]) -> Vec<u8> {
    unreachable!("no authentication mechanism without OpenSSL")
}

pub fn cram(_challenge_64: &[u8], _user: &[u8], _pass: &[u8]) -> Vec<u8> {
    unreachable!("no authentication mechanism without OpenSSL")
}

pub fn connect(_host: &[u8], _port: i32, _info: impl Fn(&[u8])) -> Option<i32> {
    unreachable!("libcurl connects to servers")
}
