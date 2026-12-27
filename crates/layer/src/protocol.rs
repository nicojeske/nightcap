// What the Vulkan layer and Nightcap say to each other, over an abstract `SOCK_SEQPACKET` socket the main
// process listens on. The layer (the client) says hello once. It has a ring of `SLOTS` shared images: Nightcap
// asks for a frame into one that it isn't reading, to be copied from the first present at or after a given
// time, and asks ahead, so the layer goes on copying while Nightcap waits on the GPU. The layer answers each
// request with that image (a dmabuf) when Nightcap doesn't have it yet, and then with the frame's sync fd.
//
// Both sides include this file, the layer being `no_std`: libc and core only. Every change to the messages
// raises `VERSION`, but a hello always starts with `magic`, `version` and `kind`: that is how Nightcap tells a
// Game still holding an older layer from a stranger.

use core::mem::{size_of, zeroed};

pub const MAGIC: u32 = u32::from_le_bytes(*b"NCLY");
pub const VERSION: u32 = 3;
/// The shared images in the ring: at 60 fps, enough for a GPU wait of over 100 ms.
pub const SLOTS: usize = 8;

/// Layer to Nightcap, once: `pid`, `device_uuid`.
pub const HELLO: u32 = 1;
/// Nightcap to layer: copy the first frame presented at or after `time_us` into image `slot`.
pub const REQUEST: u32 = 2;
/// Layer to Nightcap, with the dmabuf: the shared image that is in `slot` now.
pub const TEXTURE: u32 = 3;
/// Layer to Nightcap, with a sync fd that is signaled when the image in `slot` holds the frame presented at
/// `time_us` (without one: it already does).
pub const FRAME: u32 = 4;
/// Layer to Nightcap: `width` and `height` of the swapchain being captured, after the hello and whenever it
/// changes; 0x0 once it is destroyed.
pub const SHOWING: u32 = 5;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Msg {
    pub magic: u32,
    pub version: u32,
    pub kind: u32,
    pub pid: u32,
    pub width: u32,
    pub height: u32,
    /// DRM fourcc.
    pub fourcc: u32,
    pub stride: u32,
    pub offset: u32,
    /// The swapchain's `VkColorSpaceKHR`.
    pub color_space: u32,
    /// Which image of the ring.
    pub slot: u32,
    /// Keeps the layout the same on 32-bit, where a `u64` is only aligned to 4.
    pub reserved: u32,
    pub modifier: u64,
    /// `CLOCK_MONOTONIC` in microseconds.
    pub time_us: i64,
    /// The GPU the game renders on.
    pub device_uuid: [u8; 16],
}

const _: () = assert!(size_of::<Msg>() == 80);

impl Msg {
    pub fn new(kind: u32) -> Msg {
        // SAFETY: all zeroes is a Msg
        let mut msg: Msg = unsafe { zeroed() };
        msg.magic = MAGIC;
        msg.version = VERSION;
        msg.kind = kind;
        msg
    }
}

/// `CLOCK_MONOTONIC` in microseconds.
pub fn now_us() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: writes into the timespec
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    // the casts widen on 32-bit targets
    #[allow(clippy::unnecessary_cast)]
    let us = ts.tv_sec as i64 * 1_000_000 + ts.tv_nsec as i64 / 1000;
    us
}

/// The frames Nightcap has asked the layer for and not got yet.
#[derive(Default)]
pub struct Requests([Option<i64>; SLOTS]);

impl Requests {
    pub const fn new() -> Requests {
        Requests([None; SLOTS])
    }

    pub fn add(&mut self, slot: u32, at_us: i64) {
        if let Some(request) = self.0.get_mut(slot as usize) {
            *request = Some(at_us);
        }
    }

    /// The image the frame presented at `now_us` goes into: that of the earliest request that is due.
    pub fn due(&self, now_us: i64) -> Option<usize> {
        let due =
            self.0.iter().enumerate().filter_map(|(slot, &at)| at.filter(|&at| at <= now_us).map(|at| (at, slot)));
        due.min().map(|(_, slot)| slot)
    }

    pub fn done(&mut self, slot: usize) {
        self.0[slot] = None;
    }
}

/// The socket's address for user `uid` (abstract: it crosses into the Steam runtime's container, which shares
/// the network namespace).
pub fn address(uid: u32) -> (libc::sockaddr_un, libc::socklen_t) {
    // SAFETY: all zeroes is a sockaddr_un
    let mut addr: libc::sockaddr_un = unsafe { zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    // sun_path[0] stays 0: an abstract address
    let mut name = *b"nightcap-layer-0000000000";
    let mut n = uid;
    for digit in name.iter_mut().rev().take(10) {
        *digit = b'0' + (n % 10) as u8;
        n /= 10;
    }
    for (out, &b) in addr.sun_path[1..].iter_mut().zip(&name) {
        *out = b as libc::c_char;
    }
    let len = size_of::<libc::sa_family_t>() + 1 + name.len();
    (addr, len as libc::socklen_t)
}

/// The appid of the Game a process belongs to, from Steam's environment: `SteamAppId`, which is 0 for a
/// shortcut, whose appid is in the top half of the 64-bit `SteamGameId`. 0: unknown.
pub fn game_appid(steam_app_id: &[u8], steam_game_id: &[u8]) -> u32 {
    let number = |text: &[u8]| core::str::from_utf8(text).ok().and_then(|t| t.parse::<u64>().ok()).unwrap_or(0);
    match number(steam_app_id) as u32 {
        0 => {
            let id = number(steam_game_id);
            if id > u64::from(u32::MAX) { (id >> 32) as u32 } else { id as u32 }
        }
        appid => appid,
    }
}

/// The address Nightcap binds, for user `uid`, for as long as `appid` is a Skipped game: an abstract datagram
/// socket nobody reads, only there so that the layer can see it. Like the main socket it crosses into the
/// Steam runtime's container, and it is gone when Nightcap is.
pub fn skip_address(uid: u32, appid: u32) -> (libc::sockaddr_un, libc::socklen_t) {
    // SAFETY: all zeroes is a sockaddr_un
    let mut addr: libc::sockaddr_un = unsafe { zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let mut name = *b"nightcap-skip-0000000000-0000000000";
    let split = name.len() - 11;
    let (user, game) = name.split_at_mut(split);
    for (digits, mut n) in [(user, uid), (game, appid)] {
        for digit in digits.iter_mut().rev().take(10) {
            *digit = b'0' + (n % 10) as u8;
            n /= 10;
        }
    }
    for (out, &b) in addr.sun_path[1..].iter_mut().zip(&name) {
        *out = b as libc::c_char;
    }
    let len = size_of::<libc::sa_family_t>() + 1 + name.len();
    (addr, len as libc::socklen_t)
}

/// Whether Nightcap says `appid` is a Skipped game.
pub fn is_skipped(uid: u32, appid: u32) -> bool {
    let (addr, len) = skip_address(uid, appid);
    // SAFETY: plain socket calls with an address of the given length; connecting a datagram socket only looks
    // the address up
    unsafe {
        let socket = libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if socket < 0 {
            return false;
        }
        let there = libc::connect(socket, (&addr as *const libc::sockaddr_un).cast(), len) == 0;
        libc::close(socket);
        there
    }
}

/// Room for one fd in a control message, aligned as the kernel wants it.
#[repr(C, align(8))]
struct Control([u8; 32]);

/// Sends `msg`, with `fd` if given, without blocking. False if it couldn't.
pub fn send(socket: i32, msg: &Msg, fd: Option<i32>) -> bool {
    let mut iov = libc::iovec { iov_base: (msg as *const Msg).cast_mut().cast(), iov_len: size_of::<Msg>() };
    let mut control = Control([0; 32]);
    // SAFETY: the header points at live locals of the right sizes
    unsafe {
        let mut hdr: libc::msghdr = zeroed();
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1;
        if let Some(fd) = fd {
            hdr.msg_control = control.0.as_mut_ptr().cast();
            hdr.msg_controllen = libc::CMSG_SPACE(size_of::<i32>() as u32) as _;
            let cmsg = libc::CMSG_FIRSTHDR(&hdr);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(size_of::<i32>() as u32) as _;
            libc::CMSG_DATA(cmsg).cast::<i32>().write_unaligned(fd);
        }
        libc::sendmsg(socket, &hdr, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) == size_of::<Msg>() as isize
    }
}

pub enum Received {
    /// A message and the fd that came with it (the receiver's to close).
    Message(Msg, Option<i32>),
    /// Nothing there yet (non-blocking reads only).
    Nothing,
    /// The other side closed, or sent something else.
    Closed,
}

/// Reads one message; `flags` as for `recvmsg`.
pub fn recv(socket: i32, flags: i32) -> Received {
    let mut msg = Msg::new(0);
    let mut iov = libc::iovec { iov_base: (&mut msg as *mut Msg).cast(), iov_len: size_of::<Msg>() };
    let mut control = Control([0; 32]);
    // SAFETY: the header points at live locals of the right sizes
    unsafe {
        let mut hdr: libc::msghdr = zeroed();
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1;
        hdr.msg_control = control.0.as_mut_ptr().cast();
        hdr.msg_controllen = control.0.len() as _;
        let n = libc::recvmsg(socket, &mut hdr, flags | libc::MSG_CMSG_CLOEXEC);
        if n < 0 {
            let errno = *libc::__errno_location();
            return if errno == libc::EAGAIN || errno == libc::EINTR { Received::Nothing } else { Received::Closed };
        }
        let cmsg = libc::CMSG_FIRSTHDR(&hdr);
        let mut fd = None;
        if !cmsg.is_null() && (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
            fd = Some(libc::CMSG_DATA(cmsg).cast::<i32>().read_unaligned());
        }
        if n != size_of::<Msg>() as isize || msg.magic != MAGIC {
            if let Some(fd) = fd {
                libc::close(fd);
            }
            return Received::Closed;
        }
        Received::Message(msg, fd)
    }
}

#[cfg(test)]
mod request_tests {
    use super::*;

    #[test]
    fn a_frame_is_copied_only_once_a_request_is_due_and_the_earliest_first() {
        let mut requests = Requests::new();
        requests.add(2, 30);
        requests.add(5, 20);
        assert_eq!(requests.due(19), None);
        assert_eq!(requests.due(35), Some(5));
        requests.done(5);
        assert_eq!(requests.due(35), Some(2));
        requests.done(2);
        assert_eq!(requests.due(35), None);
    }

    #[test]
    fn a_slot_past_the_ring_is_ignored() {
        let mut requests = Requests::new();
        requests.add(SLOTS as u32, 0);
        assert_eq!(requests.due(1), None);
    }
}
