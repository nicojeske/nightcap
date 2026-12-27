//! IPC between the `nightcap` command line and the running main process, over a Unix socket or a named
//! pipe: one request line, one JSON reply line. Platform-neutral.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{ListenerOptions, Name, Stream};
use serde::{Deserialize, Serialize};

use crate::probe::Probe;
use crate::update::UpdateStatus;
use crate::warnings::Warning;

/// Where the main process listens.
#[derive(Clone, Debug)]
pub enum Endpoint {
    /// A Unix socket.
    Path(PathBuf),
    /// A named pipe's name.
    Pipe(String),
}

impl Endpoint {
    /// This user's main process.
    pub fn of_this_user() -> Result<Endpoint> {
        if cfg!(windows) {
            let user = std::env::var("USERNAME").unwrap_or_default();
            return Ok(Endpoint::Pipe(format!("nightcap-{user}")));
        }
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR isn't set")?;
        Ok(Endpoint::Path(PathBuf::from(runtime).join("nightcap.sock")))
    }

    fn name(&self) -> std::io::Result<Name<'static>> {
        use interprocess::local_socket::{GenericFilePath, GenericNamespaced, ToFsName, ToNsName};
        match self {
            Endpoint::Path(p) => p.clone().into_os_string().to_fs_name::<GenericFilePath>(),
            Endpoint::Pipe(n) => n.clone().to_ns_name::<GenericNamespaced>(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Request {
    Status,
    /// Show the settings window (a second launch).
    Open,
    /// Set a Marker (`nightcap marker`).
    Marker,
    /// Install the update that was found, as the tray menu's "Update to" does.
    #[serde(rename = "install-update")]
    InstallUpdate,
    Quit,
    /// Make the running Game a Skipped game (the tray's "Don't record <Game>").
    Skip,
}

/// The Game being recorded.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Recording {
    pub appid: u32,
    pub game: String,
    /// How long it has run.
    pub seconds: u64,
}

/// A Game.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Game {
    pub appid: u32,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Status {
    /// The running Game Nightcap would record (no Skipped game), whether it records it yet or not.
    pub game: Option<Game>,
    /// None: idle.
    pub recording: Option<Recording>,
    /// What keeps Nightcap from recording or from keeping what is set.
    pub warnings: Vec<Warning>,
    #[serde(default)]
    pub update: UpdateStatus,
    /// What this PC records with; None until the probe at start has answered.
    #[serde(default)]
    pub probe: Option<Probe>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Reply {
    Status(Status),
    Done,
    /// The Game that was made a Skipped game; None: no Game was running.
    Skipped {
        game: Option<Game>,
    },
}

/// The longest line either side reads.
const MAX_LINE: u64 = 64 * 1024;

pub struct Server {
    listener: interprocess::local_socket::Listener,
}

impl Server {
    /// Listens, unless another main process already does.
    pub fn bind(endpoint: &Endpoint) -> Result<Server> {
        if Stream::connect(endpoint.name()?).is_ok() {
            bail!("Nightcap is already running");
        }
        if let Endpoint::Path(path) = endpoint {
            // nobody answered: a socket left behind by a process that died
            let _ = std::fs::remove_file(path);
        }
        let listener = ListenerOptions::new().name(endpoint.name()?).create_sync().context("listening for commands")?;
        Ok(Server { listener })
    }

    /// Answers one request at a time, for good.
    pub fn serve(&self, mut handle: impl FnMut(Request) -> Reply) {
        for stream in self.listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if let Err(e) = answer(&mut stream, &mut handle) {
                log::warn!("a command went wrong: {e:#}");
            }
        }
    }
}

fn answer(stream: &mut Stream, handle: &mut impl FnMut(Request) -> Reply) -> Result<()> {
    let request: Request = serde_json::from_str(&read_line(stream)?)?;
    let reply = serde_json::to_string(&handle(request))?;
    writeln!(stream, "{reply}")?;
    Ok(())
}

fn read_line(stream: &mut Stream) -> Result<String> {
    let mut line = String::new();
    BufReader::new(stream.take(MAX_LINE)).read_line(&mut line)?;
    Ok(line)
}

/// Sends `request` to the running main process and waits for its reply.
pub fn send(endpoint: &Endpoint, request: Request) -> Result<Reply> {
    let mut stream = Stream::connect(endpoint.name()?).context("Nightcap isn't running")?;
    writeln!(stream, "{}", serde_json::to_string(&request)?)?;
    serde_json::from_str(&read_line(&mut stream)?).context("Nightcap didn't answer")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(dir: &tempfile::TempDir) -> Endpoint {
        #[cfg(unix)]
        return Endpoint::Path(dir.path().join("nightcap.sock"));
        #[cfg(windows)]
        return Endpoint::Pipe(format!("nightcap-test-{}", dir.path().file_name().unwrap().to_string_lossy()));
    }

    #[test]
    fn status_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::bind(&endpoint(&dir)).unwrap();
        let status = Status {
            game: Some(Game { appid: 7, name: "A".into() }),
            recording: Some(Recording { appid: 7, game: "A \"Game\"\n".into(), seconds: 3 }),
            warnings: vec![],
            update: UpdateStatus { available: Some("0.3.0".into()), ..UpdateStatus::default() },
            probe: Some(Probe { gpu: Some("RTX 4080".into()), hevc: true, av1: false }),
        };
        let reply = status.clone();
        std::thread::spawn(move || {
            server.serve(move |r| match r {
                Request::Status => Reply::Status(reply.clone()),
                Request::Open | Request::Marker | Request::InstallUpdate | Request::Quit | Request::Skip => Reply::Done,
            });
        });
        assert_eq!(send(&endpoint(&dir), Request::Status).unwrap(), Reply::Status(status));
        assert_eq!(send(&endpoint(&dir), Request::Quit).unwrap(), Reply::Done);
    }

    #[test]
    fn only_one_server_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let _server = Server::bind(&endpoint(&dir)).unwrap();
        assert!(Server::bind(&endpoint(&dir)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_left_by_a_crash_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        drop(std::os::unix::net::UnixListener::bind(dir.path().join("nightcap.sock")).unwrap());
        assert!(Server::bind(&endpoint(&dir)).is_ok());
    }

    #[test]
    fn nobody_listening_is_not_running() {
        let dir = tempfile::tempdir().unwrap();
        assert!(send(&endpoint(&dir), Request::Status).is_err());
    }
}
