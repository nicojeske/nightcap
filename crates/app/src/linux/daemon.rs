//! The main process: finds the Games Steam runs, takes their layers' connections, runs a worker per
//! Recording and answers the command line.

use std::collections::HashSet;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};

use super::procs::{Launch, Scanner, game_of};
use super::protocol::{self, Msg, Received};
use super::worker::{stop_on_signals, stopping};
use crate::config::Paths;
use crate::ipc::{Endpoint, Recording, Reply, Request, Server, Status};
use crate::steam::names::game_name;

/// The fd the worker finds the layer's connection at.
pub const WORKER_SOCKET: RawFd = 3;

/// A layer that said hello and isn't recorded (yet).
struct Client {
    socket: OwnedFd,
    pid: u32,
    gpu: [u8; 16],
}

struct Worker {
    child: Child,
    launch: Launch,
    game: String,
    stopping: bool,
}

struct Daemon {
    paths: Paths,
    listener: OwnedFd,
    scanner: Scanner,
    launches: Vec<Launch>,
    scanned: Instant,
    clients: Vec<Client>,
    worker: Option<Worker>,
    /// Launches whose recording failed: not tried again.
    failed: HashSet<(u32, u64)>,
}

/// Runs until `nightcap quit` or a signal.
pub fn run(paths: Paths) -> Result<()> {
    let endpoint = Endpoint::of_this_user()?;
    let server = Server::bind(&endpoint)?;
    let listener = listen()?;
    std::fs::create_dir_all(&paths.root).with_context(|| format!("creating {}", paths.root.display()))?;
    paths.write_pointer()?;
    stop_on_signals();

    let (commands, inbox) = mpsc::channel::<(Request, mpsc::Sender<Reply>)>();
    let (done, finished) = mpsc::channel::<()>();
    thread::Builder::new().name("ipc".into()).spawn(move || {
        server.serve(|request| {
            let (reply, answer) = mpsc::channel();
            let answer = commands.send((request, reply)).ok().and_then(|()| answer.recv().ok());
            if request == Request::Quit {
                let _ = done.send(());
            }
            answer.unwrap_or(Reply::Done)
        })
    })?;

    log::info!("waiting for a Game; recording into {}", paths.root.display());
    let mut daemon = Daemon {
        paths,
        listener,
        scanner: Scanner::default(),
        launches: vec![],
        scanned: Instant::now() - Duration::from_secs(1),
        clients: vec![],
        worker: None,
        failed: HashSet::new(),
    };
    while !stopping() {
        match inbox.recv_timeout(Duration::from_millis(200)) {
            Ok((Request::Status, reply)) => drop(reply.send(Reply::Status(daemon.status()))),
            Ok((Request::Quit, reply)) => {
                daemon.stop();
                let _ = reply.send(Reply::Done);
                // let the answer leave before the process does
                let _ = finished.recv_timeout(Duration::from_secs(1));
                thread::sleep(Duration::from_millis(50));
                return Ok(());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the command listener ended"),
        }
        daemon.tick();
    }
    daemon.stop();
    Ok(())
}

impl Daemon {
    fn status(&self) -> Status {
        let recording = self.worker.as_ref().map(|w| Recording { appid: w.launch.appid, game: w.game.clone() });
        Status { recording, warnings: vec![] }
    }

    fn tick(&mut self) {
        let arrived = self.accept();
        if arrived || self.scanned.elapsed() >= Duration::from_millis(500) {
            self.launches = self.scanner.scan();
            self.scanned = Instant::now();
        }
        self.clients.retain(|c| !gone(c.socket.as_raw_fd()));
        self.reap();
        // only the newest running Game records
        let newest = self.launches.iter().max_by_key(|l| (l.started, l.pid)).copied();
        if let Some(worker) = &mut self.worker {
            if newest.is_none_or(|n| n.pid != worker.launch.pid) && !worker.stopping {
                log::info!("{} is no longer the Game to record", worker.game);
                terminate(&worker.child);
                worker.stopping = true;
            }
            return;
        }
        let Some(launch) = newest else { return };
        if self.failed.contains(&(launch.pid, launch.started)) {
            return;
        }
        let presenting = |c: &Client| game_of(c.pid, &self.launches).is_some_and(|l| l.pid == launch.pid);
        let Some(at) = self.clients.iter().position(presenting) else { return };
        let client = self.clients.swap_remove(at);
        let game = self
            .paths
            .steam_root
            .as_deref()
            .and_then(|steam| game_name(steam, launch.appid))
            .unwrap_or_else(|| format!("App {}", launch.appid));
        match self.spawn(&client, launch, &game) {
            Ok(child) => self.worker = Some(Worker { child, launch, game, stopping: false }),
            Err(e) => {
                log::error!("can't start a worker for {game}: {e:#}");
                self.failed.insert((launch.pid, launch.started));
            }
        }
    }

    /// Takes new layer connections.
    fn accept(&mut self) -> bool {
        let mut any = false;
        loop {
            // SAFETY: our listening socket; no address wanted
            let fd = unsafe {
                libc::accept4(self.listener.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC)
            };
            if fd < 0 {
                return any;
            }
            // SAFETY: a new fd of ours
            let socket = unsafe { OwnedFd::from_raw_fd(fd) };
            match hello(&socket) {
                Ok(client) => {
                    log::info!("a layer connected from process {}", client.pid);
                    self.clients.push(client);
                    any = true;
                }
                Err(e) => log::warn!("refused a layer: {e:#}"),
            }
        }
    }

    fn spawn(&self, client: &Client, launch: Launch, game: &str) -> Result<Child> {
        let exe = std::env::current_exe().context("finding Nightcap's own binary")?;
        let gpu: String = client.gpu.iter().map(|b| format!("{b:02x}")).collect();
        let mut command = Command::new(exe);
        command.arg("worker").arg("--root").arg(&self.paths.root);
        command.args(["--appid", &launch.appid.to_string(), "--game", game, "--gpu", &gpu]);
        command.args(["--reaper", &launch.pid.to_string()]);
        let (socket, parent) = (client.socket.as_raw_fd(), std::process::id());
        // SAFETY: only async-signal-safe calls between fork and exec
        unsafe {
            command.pre_exec(move || {
                // nothing records unsupervised: the worker dies with this process
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                if libc::getppid() as u32 != parent {
                    libc::_exit(1);
                }
                let r = if socket == WORKER_SOCKET {
                    libc::fcntl(socket, libc::F_SETFD, 0)
                } else {
                    libc::dup2(socket, WORKER_SOCKET)
                };
                if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
            });
        }
        command.spawn().context("starting the worker")
    }

    fn reap(&mut self) {
        let Some(worker) = &mut self.worker else { return };
        match worker.child.try_wait() {
            Ok(None) => {}
            Ok(Some(status)) => {
                if !status.success() && !worker.stopping {
                    log::error!("the worker for {} failed ({status}): not recording this run", worker.game);
                    self.failed.insert((worker.launch.pid, worker.launch.started));
                }
                self.worker = None;
            }
            Err(e) => {
                log::error!("lost the worker: {e}");
                self.worker = None;
            }
        }
    }

    /// Ends the running Recording and waits for it to be written.
    fn stop(&mut self) {
        let Some(mut worker) = self.worker.take() else { return };
        terminate(&worker.child);
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if !matches!(worker.child.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        log::error!("the worker didn't finish: killing it");
        let _ = worker.child.kill();
        let _ = worker.child.wait();
    }
}

fn terminate(child: &Child) {
    // SAFETY: our child, not yet reaped, so the pid is still its own
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
}

/// The socket the layers connect to.
fn listen() -> Result<OwnedFd> {
    // SAFETY: plain socket calls with an address of the given length
    unsafe {
        let flags = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
        let fd = libc::socket(libc::AF_UNIX, flags, 0);
        if fd < 0 {
            bail!("no socket: {}", std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let (address, length) = protocol::address(libc::getuid());
        let address = (&address as *const libc::sockaddr_un).cast();
        if libc::bind(fd.as_raw_fd(), address, length) < 0 || libc::listen(fd.as_raw_fd(), 16) < 0 {
            bail!("can't listen for the capture layer: {}", std::io::Error::last_os_error());
        }
        Ok(fd)
    }
}

/// Reads a new connection's hello and asks the kernel who it is.
fn hello(socket: &OwnedFd) -> Result<Client> {
    let fd = socket.as_raw_fd();
    let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one pollfd
    if unsafe { libc::poll(&mut poll, 1, 200) } <= 0 {
        bail!("no hello");
    }
    let msg: Msg = match protocol::recv(fd, libc::MSG_DONTWAIT) {
        Received::Message(msg, _) if msg.kind == protocol::HELLO => msg,
        _ => bail!("no hello"),
    };
    if msg.version != protocol::VERSION {
        bail!("it speaks protocol version {}, this Nightcap {}", msg.version, protocol::VERSION);
    }
    let mut peer = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut length = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: room for a ucred
    let r = unsafe {
        libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut peer as *mut libc::ucred).cast(), &mut length)
    };
    // SAFETY: getuid never fails
    if r != 0 || peer.uid != unsafe { libc::getuid() } {
        bail!("it belongs to another user");
    }
    // the pid as the kernel sees it: inside a container the layer's own may differ
    Ok(Client { socket: socket.try_clone()?, pid: peer.pid as u32, gpu: msg.device_uuid })
}

/// The other end has closed.
fn gone(socket: RawFd) -> bool {
    let mut poll = libc::pollfd { fd: socket, events: libc::POLLIN, revents: 0 };
    // SAFETY: one pollfd
    let ready = unsafe { libc::poll(&mut poll, 1, 0) };
    ready > 0 && matches!(protocol::recv(socket, libc::MSG_DONTWAIT), Received::Closed)
}
