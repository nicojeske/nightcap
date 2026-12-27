//! The layer's side of the socket to Nightcap: it tries once a second while Nightcap isn't there, and never
//! blocks the game.

use core::ffi::CStr;

use crate::protocol::{self, Msg, Received};

/// Whether this process belongs to a Skipped game.
fn skipped() -> bool {
    let var = |name: &CStr| {
        // SAFETY: getenv with a NUL-terminated name
        let value = unsafe { libc::getenv(name.as_ptr()) };
        // SAFETY: a non-null result is a NUL-terminated string
        if value.is_null() { &b""[..] } else { unsafe { CStr::from_ptr(value) }.to_bytes() }
    };
    let appid = protocol::game_appid(var(c"SteamAppId"), var(c"SteamGameId"));
    // SAFETY: getuid never fails
    appid != 0 && protocol::is_skipped(unsafe { libc::getuid() }, appid)
}

pub struct Link {
    socket: i32,
    /// When it last tried to connect, in ns of the monotonic clock.
    tried: i64,
    /// Nightcap asked for a frame and hasn't got one yet.
    pub requested: bool,
    /// Nightcap has the current shared image.
    pub texture_sent: bool,
    /// The window size Nightcap was last told.
    showing: (u32, u32),
}

impl Link {
    pub const fn new() -> Link {
        Link { socket: -1, tried: 0, requested: false, texture_sent: false, showing: (0, 0) }
    }

    /// Connects if it is time to, reads what Nightcap said; true while connected.
    pub fn poll(&mut self, device_uuid: &[u8; 16]) -> bool {
        if self.socket < 0 && !self.connect(device_uuid) {
            return false;
        }
        loop {
            match protocol::recv(self.socket, libc::MSG_DONTWAIT) {
                Received::Nothing => return true,
                Received::Message(msg, fd) => {
                    if let Some(fd) = fd {
                        // SAFETY: an fd we were just given
                        unsafe { libc::close(fd) };
                    }
                    if msg.kind == protocol::REQUEST {
                        self.requested = true;
                    }
                }
                Received::Closed => {
                    self.close();
                    return false;
                }
            }
        }
    }

    pub fn send(&mut self, msg: &Msg, fd: Option<i32>) {
        if self.socket >= 0 && !protocol::send(self.socket, msg, fd) {
            self.close();
        }
    }

    /// Tells Nightcap the size of the window being captured, if it changed.
    pub fn show(&mut self, width: u32, height: u32) {
        if self.socket >= 0 && self.showing != (width, height) {
            self.showing = (width, height);
            let mut msg = Msg::new(protocol::SHOWING);
            (msg.width, msg.height) = (width, height);
            self.send(&msg, None);
        }
    }

    fn connect(&mut self, device_uuid: &[u8; 16]) -> bool {
        let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: writes into the timespec
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
        // the casts widen on 32-bit targets
        #[allow(clippy::unnecessary_cast)]
        let now = now.tv_sec as i64 * 1_000_000_000 + now.tv_nsec as i64;
        if self.tried != 0 && now - self.tried < 1_000_000_000 {
            return false;
        }
        self.tried = now;
        // inert in a Skipped game; looked at each second, so a Game unskipped while it runs is taken up
        if skipped() {
            return false;
        }
        // SAFETY: plain socket calls with an address of the given length
        unsafe {
            let flags = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
            let socket = libc::socket(libc::AF_UNIX, flags, 0);
            if socket < 0 {
                return false;
            }
            let (addr, len) = protocol::address(libc::getuid());
            if libc::connect(socket, (&addr as *const libc::sockaddr_un).cast(), len) != 0 {
                libc::close(socket);
                return false;
            }
            self.socket = socket;
        }
        self.requested = false;
        self.texture_sent = false;
        self.showing = (0, 0);
        let mut hello = Msg::new(protocol::HELLO);
        // SAFETY: getpid never fails
        hello.pid = unsafe { libc::getpid() } as u32;
        hello.device_uuid = *device_uuid;
        // e2e's "a Game still holding an older layer" (never in a release)
        if cfg!(feature = "test-old-protocol") {
            hello.version = protocol::VERSION - 1;
        }
        self.send(&hello, None);
        self.socket >= 0
    }

    fn close(&mut self) {
        // SAFETY: our socket
        unsafe { libc::close(self.socket) };
        self.socket = -1;
        self.requested = false;
        self.texture_sent = false;
    }
}
