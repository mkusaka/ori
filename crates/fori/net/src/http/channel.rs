//! A stateful service owns one byte stream. The HTTP worker instead
//! consumes complete requests and must finish each response before the next.
use crate::{
    http_frames::{Entity, Frames},
    process::{Upload, Version},
    unsupported,
};
use std::{
    env,
    io::{self, Read, Write},
    path::Path,
    process::Command,
};

pub(super) enum Channel {
    Stream(Upload),
    Stateless(io::Take<Entity<Upload>>, Option<Box<dyn crate::http_settings::Credentials>>),
}

fn start_response(
    child: &mut Upload,
    login: &mut Option<Box<dyn crate::http_settings::Credentials>>,
) -> io::Result<()> {
    crate::http_frames::start_response(&mut child.output, &mut child.input, login)
}

impl crate::http_settings::Settings {
    /// Download a single resource without service discovery or a Git preamble.
    pub fn download(self, cwd: &Path, url: &[u8], out: &mut impl Write) -> io::Result<()> {
        let mut input = Channel::start(cwd, url, Version::V0, 2, self)?.streaming_pack();
        // Limit decoded disk use, including resources sent with gzip.
        io::copy(&mut input.by_ref().take(1 << 30), out)?;
        input.finish()
    }
}

impl Read for Upload {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.output.read(out)
    }
}
impl Read for Channel {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Stream(child) => child.read(out),
            Self::Stateless(response, _) if response.limit() == 0 => Err(crate::invalid("HTTP metadata too large")),
            Self::Stateless(response, _) => response.read(out),
        }
    }
}
impl Channel {
    pub(super) fn http(
        cwd: &Path,
        url: &[u8],
        version: Version,
        push: bool,
        settings: crate::http_settings::Settings,
    ) -> io::Result<Self> {
        Self::start(cwd, url, version, u8::from(push), settings)
    }

    fn start(
        cwd: &Path,
        url: &[u8],
        version: Version,
        service: u8,
        settings: crate::http_settings::Settings,
    ) -> io::Result<Self> {
        let helper = env::current_exe()?.canonicalize()?.with_file_name("fori-http");
        if !helper.is_file() {
            return Err(unsupported("HTTP transport helper is not installed"));
        }
        let mut command = Command::new(helper);
        command.current_dir(cwd);
        let mut child = Upload::spawn(command)?;
        let protocol = match version {
            Version::V0 => 0,
            Version::V1 => 1,
            Version::V2 => 2,
        };
        child.input.write_all(&[service, protocol])?;
        settings.send(&mut child.input)?;
        let mut frame = Frames(&mut child.input);
        frame.write_all(url)?;
        frame.end()?;
        let mut login = settings.credentials;
        start_response(&mut child, &mut login)?;
        // Bound aggregate advertisements, negotiation, shallow IDs and
        // push reports. Replaying a request does not reset this allowance.
        Ok(Self::Stateless(Entity::new(child).take(64 << 20), login))
    }

    pub(super) fn streaming_pack(mut self) -> Self {
        if let Self::Stateless(input, _) = &mut self {
            input.set_limit(u64::MAX);
        }
        self
    }

    pub(super) fn request(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.send(|out| out.write_all(bytes))?;
        crate::packet::sent(bytes);
        Ok(())
    }

    pub(super) fn send(&mut self, write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
        match self {
            Self::Stream(child) => write(&mut child.input),
            Self::Stateless(response, login) => {
                let response = response.get_mut();
                response.next_response()?;
                let mut body = Frames(&mut response.inner_mut().input);
                write(&mut body)?;
                body.end()?;
                start_response(response.inner_mut(), login)
            }
        }
    }

    pub(super) fn finish(self) -> io::Result<()> {
        match self {
            Self::Stream(child) => child.finish(),
            Self::Stateless(response, _) => {
                let mut response = response.into_inner();
                response.next_response()?;
                response.into_inner().finish()
            }
        }
    }
}
