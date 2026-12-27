//! The main process: finds the Games Steam runs, takes their layers' connections, runs a worker per
//! Recording and tells the hub what it does.

use std::collections::{BTreeSet, HashSet};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};

use super::layer;
use super::procs::{Launch, Scanner, game_of};
use super::protocol::{self, Msg, Received};
use super::skips::Skips;
use super::worker::{stop_on_signals, stopping};
use crate::config::Paths;
use crate::encode::NO_NVENC_EXIT;
use crate::hub::{Hub, NO_NVENC, Section, Warning, no_nvenc};
use crate::ipc::Game;
use crate::settings;
use crate::steam::names::game_name;

/// The fd the worker finds the layer's connection at.
pub const WORKER_SOCKET: RawFd = 3;

/// The warning of a Recording that failed.
const WORKER_FAILED: &str = "worker-failed";
/// A worker that has run this long records again: the warning is over.
const WORKING_AFTER: Duration = Duration::from_secs(10);

/// A layer that said hello and isn't recorded (yet).
struct Client {
    socket: OwnedFd,
    pid: u32,
    gpu: [u8; 16],
    /// It speaks this Nightcap's protocol. One that doesn't is kept, but never recorded.
    current: bool,
}

struct Worker {
    child: Child,
    launch: Launch,
    game: String,
    stopping: bool,
    since: Instant,
}

struct Daemon<'a> {
    hub: &'a Hub,
    paths: Paths,
    listener: OwnedFd,
    scanner: Scanner,
    launches: Vec<Launch>,
    scanned: Instant,
    clients: Vec<Client>,
    worker: Option<Worker>,
    /// Launches whose recording failed: not tried again.
    failed: HashSet<(u32, u64)>,
    /// The appids warned about for their old layer.
    outdated: HashSet<u32>,
    /// The Skipped games, and the marks that keep the layers out of them.
    skipped: BTreeSet<u32>,
    skips: Skips,
    /// The running Game that would be recorded.
    game: Option<Game>,
}

/// The id of the warning about `appid`'s old layer.
fn old_layer(appid: u32) -> String {
    format!("old-layer:{appid}")
}

/// A recorder that is ready for Games, and doesn't record yet.
pub struct Recorder {
    paths: Paths,
    listener: OwnedFd,
    skipped: BTreeSet<u32>,
    skips: Skips,
}

/// Installs the layer and makes the root.
pub fn prepare(paths: Paths) -> Result<Recorder> {
    // the Skipped games are marked before a layer can connect
    let skipped = settings::load_skipped(&paths.settings).unwrap_or_else(|e| {
        log::error!("can't read the Skipped games: {e:#}");
        BTreeSet::new()
    });
    // SAFETY: getuid never fails
    let mut skips = Skips::new(unsafe { libc::getuid() });
    skips.set(&skipped);
    let listener = listen()?;
    install_layer(&paths);
    std::fs::create_dir_all(&paths.root).with_context(|| format!("creating {}", paths.root.display()))?;
    paths.write_pointer()?;
    Ok(Recorder { paths, listener, skipped, skips })
}

impl Recorder {
    /// Records until the hub is told to quit, or a signal.
    pub fn run(self, hub: &Hub) -> Result<()> {
        let Recorder { paths, listener, skipped, skips } = self;
        stop_on_signals();
        log::info!("waiting for a Game; recording into {}", paths.root.display());
        let mut daemon = Daemon {
            hub,
            paths,
            listener,
            scanner: Scanner::default(),
            launches: vec![],
            scanned: Instant::now() - Duration::from_secs(1),
            clients: vec![],
            worker: None,
            failed: HashSet::new(),
            outdated: HashSet::new(),
            skipped,
            skips,
            game: None,
        };
        while !stopping() && !hub.quitting() {
            thread::sleep(Duration::from_millis(200));
            daemon.tick();
        }
        daemon.stop();
        Ok(())
    }
}

impl Daemon<'_> {
    /// Warns about the Games that hold a layer of another version (from before Nightcap was updated): only
    /// a restart of the Game loads the new one. The warning goes with the Game's connection.
    fn warn_of_old_layers(&mut self) {
        let outdated: HashSet<u32> = self
            .clients
            .iter()
            .filter(|c| !c.current)
            .filter_map(|c| game_of(c.pid, &self.launches))
            .map(|l| l.appid)
            .filter(|appid| !self.skipped.contains(appid))
            .collect();
        for appid in self.outdated.difference(&outdated) {
            self.hub.clear(&old_layer(*appid));
        }
        for &appid in outdated.difference(&self.outdated) {
            let game = self.name_of(appid);
            let title = format!("Restart {game} to record it");
            let body = format!(
                "{game} was started before Nightcap was updated and still holds the old version of its capture \
                 layer. It is recorded again once you have restarted it."
            );
            self.hub.raise(Warning::new(&old_layer(appid), Section::Status, title, body));
        }
        self.outdated = outdated;
    }

    fn name_of(&self, appid: u32) -> String {
        let steam = self.paths.steam_root.as_deref();
        steam.and_then(|steam| game_name(steam, appid)).unwrap_or_else(|| format!("App {appid}"))
    }

    /// Follows the settings: a Game may be skipped or unskipped at any time.
    fn read_skipped(&mut self) {
        // a file that can't be read (being edited by hand) changes nothing
        let Ok(skipped) = settings::load_skipped(&self.paths.settings) else { return };
        if skipped == self.skipped {
            return;
        }
        log::info!("Skipped games: {skipped:?}");
        self.skips.set(&skipped);
        self.skipped = skipped;
        // a layer already connected in such a Game is let go; it looks before it comes back
        let launches = &self.launches;
        let skipped = &self.skipped;
        self.clients.retain(|c| !(c.current && game_of(c.pid, launches).is_some_and(|l| skipped.contains(&l.appid))));
    }

    /// Tells the hub which running Game would be recorded.
    fn show_game(&mut self, newest: Option<Launch>) {
        if newest.map(|l| l.appid) != self.game.as_ref().map(|g| g.appid) {
            self.game = newest.map(|l| Game { appid: l.appid, name: self.name_of(l.appid) });
            self.hub.game_running(self.game.as_ref());
        }
    }

    fn tick(&mut self) {
        self.read_skipped();
        let arrived = self.accept();
        if arrived || self.scanned.elapsed() >= Duration::from_millis(500) {
            self.launches = self.scanner.scan();
            self.scanned = Instant::now();
        }
        self.clients.retain(|c| !gone(c.socket.as_raw_fd()));
        self.reap();
        self.warn_of_old_layers();
        // only the newest running Game records; a Skipped game counts as none
        let games = self.launches.iter().filter(|l| !self.skipped.contains(&l.appid));
        let newest = games.max_by_key(|l| (l.started, l.pid)).copied();
        self.show_game(newest);
        if let Some(worker) = &mut self.worker {
            if worker.since.elapsed() >= WORKING_AFTER {
                self.hub.clear(WORKER_FAILED);
                self.hub.clear(NO_NVENC);
            }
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
        let presenting = |c: &Client| c.current && game_of(c.pid, &self.launches).is_some_and(|l| l.pid == launch.pid);
        let Some(at) = self.clients.iter().position(presenting) else { return };
        let client = self.clients.swap_remove(at);
        let Some(game) = self.game.as_ref().map(|g| g.name.clone()) else { return };
        match self.spawn(&client, launch, &game) {
            Ok(child) => {
                self.hub.recording_started(launch.appid, &game);
                self.worker = Some(Worker { child, launch, game, stopping: false, since: Instant::now() });
            }
            Err(e) => {
                log::error!("can't start a worker for {game}: {e:#}");
                self.give_up(launch, &game);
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
                    if client.current {
                        log::info!("a layer connected from process {}", client.pid);
                    } else {
                        log::warn!("process {} holds a layer of another version: not recording it", client.pid);
                    }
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
        let ended = match worker.child.try_wait() {
            Ok(None) => return,
            Ok(Some(status)) => Some(status),
            Err(e) => {
                log::error!("lost the worker: {e}");
                None
            }
        };
        let Some(worker) = self.worker.take() else { return };
        self.hub.recording_ended();
        match ended {
            Some(status) if status.success() => {
                self.hub.clear(WORKER_FAILED);
                self.hub.clear(NO_NVENC);
            }
            Some(status) if status.code() == Some(i32::from(NO_NVENC_EXIT)) => {
                log::error!("no NVENC: this run of {} isn't recorded", worker.game);
                self.failed.insert((worker.launch.pid, worker.launch.started));
                self.hub.raise(no_nvenc(&worker.game));
            }
            Some(status) if !worker.stopping => {
                log::error!("the worker for {} failed ({status})", worker.game);
                self.give_up(worker.launch, &worker.game);
            }
            _ => {}
        }
    }

    /// Doesn't try to record this run of the Game again, and says so.
    fn give_up(&mut self, launch: Launch, game: &str) {
        self.failed.insert((launch.pid, launch.started));
        let body = format!(
            "Nightcap's recorder stopped with an error, so this run of {game} isn't being recorded. \
             Nightcap tries again when you next start a game. The log says what went wrong."
        );
        self.hub.raise(Warning::new(WORKER_FAILED, Section::Status, format!("Recording {game} failed"), body));
    }

    /// Ends the running Recording and waits for it to be written.
    fn stop(&mut self) {
        self.show_game(None);
        let Some(mut worker) = self.worker.take() else { return };
        self.hub.recording_ended();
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

/// Puts the bundled layer (in `layer/` next to this binary) where Games load it from. Without it Nightcap
/// still runs: a layer installed before may be there.
fn install_layer(paths: &Paths) {
    let installed = std::env::current_exe()
        .context("finding Nightcap's own binary")
        .and_then(|exe| layer::install(&exe.with_file_name("layer"), &paths.data_home));
    match installed {
        Ok(wrote) => wrote.iter().for_each(|file| log::info!("installed {}", file.display())),
        Err(e) => log::error!("can't install the capture layer: {e:#}"),
    }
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

/// Reads a new connection's hello and asks the kernel who it is. A layer of another protocol version is
/// taken too, to say so: closing its connection would only make it connect again.
fn hello(socket: &OwnedFd) -> Result<Client> {
    let fd = socket.as_raw_fd();
    let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one pollfd
    if unsafe { libc::poll(&mut poll, 1, 200) } <= 0 {
        bail!("no hello");
    }
    // room for a longer message than ours: another version's may be
    let mut bytes = [0; 256];
    // SAFETY: room for the given length
    let n = unsafe { libc::recv(fd, bytes.as_mut_ptr().cast(), bytes.len(), libc::MSG_DONTWAIT) };
    // magic, version and kind: what every version's hello starts with
    let word = |i: usize| u32::from_ne_bytes([bytes[4 * i], bytes[4 * i + 1], bytes[4 * i + 2], bytes[4 * i + 3]]);
    if n < 12 || word(0) != protocol::MAGIC || word(2) != protocol::HELLO {
        bail!("no hello");
    }
    let current = word(1) == protocol::VERSION && n as usize == size_of::<Msg>();
    // SAFETY: a Msg is plain data, and the buffer holds one
    let msg: Msg = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast()) };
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
    Ok(Client { socket: socket.try_clone()?, pid: peer.pid as u32, gpu: msg.device_uuid, current })
}

/// The other end has closed.
fn gone(socket: RawFd) -> bool {
    let mut poll = libc::pollfd { fd: socket, events: libc::POLLIN, revents: 0 };
    // SAFETY: one pollfd
    let ready = unsafe { libc::poll(&mut poll, 1, 0) };
    ready > 0 && matches!(protocol::recv(socket, libc::MSG_DONTWAIT), Received::Closed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two ends of a layer's connection.
    fn connection() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        // SAFETY: room for two fds, which are then ours
        unsafe {
            let flags = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
            assert_eq!(libc::socketpair(libc::AF_UNIX, flags, 0, fds.as_mut_ptr()), 0);
            (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
        }
    }

    fn say_hello(version: u32) -> Result<Client> {
        let (nightcap, layer) = connection();
        let mut msg = Msg::new(protocol::HELLO);
        msg.version = version;
        msg.device_uuid = [7; 16];
        assert!(protocol::send(layer.as_raw_fd(), &msg, None));
        hello(&nightcap)
    }

    #[test]
    fn a_current_layer_is_known_by_its_process_and_gpu() {
        let client = say_hello(protocol::VERSION).unwrap();
        assert_eq!((client.pid, client.gpu, client.current), (std::process::id(), [7; 16], true));
    }

    #[test]
    fn an_older_layer_is_kept_as_one_that_cant_be_recorded() {
        let client = say_hello(protocol::VERSION - 1).unwrap();
        assert_eq!((client.pid, client.current), (std::process::id(), false));
    }

    #[test]
    fn an_older_layer_whose_messages_had_another_size_is_still_known() {
        let (nightcap, layer) = connection();
        let header = [protocol::MAGIC, 0, protocol::HELLO, 1234];
        // SAFETY: sends the array's bytes
        let sent = unsafe { libc::send(layer.as_raw_fd(), header.as_ptr().cast(), size_of_val(&header), 0) };
        assert_eq!(sent, 16);
        assert!(!hello(&nightcap).unwrap().current);
    }
}
