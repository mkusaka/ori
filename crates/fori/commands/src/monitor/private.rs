use fori_core::watch::{self, Cursor, Query};
use fori_index::changes::{Changes, Coverage};
use std::{
    io::{self, BufWriter, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(super) struct Client<'a>(pub(super) &'a Path);

fn connect() -> io::Result<UnixStream> {
    let socket = watch::private_dir()?.join("socket");
    // Isolated fixtures own their watcher, including startup and teardown.
    if std::env::var_os("FORI_TEST_WATCH_ID").is_some() {
        return watch::connect(&socket);
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut started = false;
    loop {
        match watch::connect(&socket) {
            Ok(s) => return Ok(s),
            Err(e)
                if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
                    && Instant::now() < deadline => {}
            Err(e) => return Err(e),
        }
        if !started {
            // The repository does not get to select an executable. Concurrent
            // starters arbitrate with a lock before touching a stale socket.
            let program = std::env::current_exe()?.with_file_name("fori-watch");
            let _daemon = Command::new(program)
                .current_dir("/")
                .env_clear()
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            started = true;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

impl Client<'_> {
    fn query(&self, root: &Path, since: Option<Cursor>) -> io::Result<Coverage<Cursor>> {
        let _region = fori_core::trace::region("watch", "delivery_barrier");
        let stream = connect()?;
        let q = Query { root: root.canonicalize()?, git_dir: self.0.canonicalize()?, since };
        let mut request = BufWriter::new(&stream);
        q.write(&mut request)?;
        request.flush()?;
        let (through, events) = watch::response(&mut watch::reader(&stream))?;
        Ok(match (since, events) {
            (Some(old), Some(paths))
                if old.epoch == through.epoch
                    && through.position.checked_sub(old.position) == Some(paths.len() as u64) =>
            {
                Coverage::reported(through, paths)
            }
            (_, None) => Coverage::Full(Some(through)),
            _ => Coverage::Full(None),
        })
    }
}

impl Changes for Client<'_> {
    type Token = Cursor;
    fn since(self, root: &Path, from: Option<&Cursor>) -> Coverage<Cursor> {
        self.query(root, from.copied()).unwrap_or(Coverage::Full(None))
    }
}
