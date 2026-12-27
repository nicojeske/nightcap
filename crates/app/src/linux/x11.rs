//! Whether a Game has a window, from XWayland. The process of a window is asked of the server (X-Resource),
//! which has it from the kernel: a window's `_NET_WM_PID` is the pid inside the Game's container, which is
//! another. Native Wayland windows aren't seen (KWin's plasma window management, which would list them, is
//! only for Plasma's own programs).

use std::collections::HashSet;

use x11rb::connection::Connection as _;
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::xproto::{ConnectionExt as _, MapState, Window};
use x11rb::rust_connection::RustConnection;

use crate::game_window::qualifies;

/// The connection to the X server, made when first asked and again after it broke.
#[derive(Default)]
pub struct X11(Option<Server>);

struct Server {
    connection: RustConnection,
    root: Window,
}

impl Server {
    fn connect() -> Option<Server> {
        let (connection, screen) = RustConnection::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        connection.res_query_version(1, 2).ok()?.reply().ok()?;
        Some(Server { connection, root })
    }

    /// Whether a window of one of `pids`, large enough to be a Game window, is mapped under `window`.
    /// Window managers put their frames around windows: the search goes `depth` levels down.
    fn search(&self, window: Window, pids: &HashSet<u32>, depth: u8) -> Option<bool> {
        let children = self.connection.query_tree(window).ok()?.reply().ok()?.children;
        for child in children {
            // a window may go away while it is looked at
            if self.is_the_games(child, pids).unwrap_or(false)
                || (depth > 0 && self.search(child, pids, depth - 1).unwrap_or(false))
            {
                return Some(true);
            }
        }
        Some(false)
    }

    fn is_the_games(&self, window: Window, pids: &HashSet<u32>) -> Option<bool> {
        let owner = ClientIdSpec { client: window, mask: ClientIdMask::LOCAL_CLIENT_PID };
        let ids = self.connection.res_query_client_ids(&[owner]).ok()?.reply().ok()?.ids;
        let pid = *ids.first()?.value.first()?;
        if !pids.contains(&pid) {
            return Some(false);
        }
        let mapped = self.connection.get_window_attributes(window).ok()?.reply().ok()?.map_state;
        let size = self.connection.get_geometry(window).ok()?.reply().ok()?;
        Some(mapped != MapState::UNMAPPED && qualifies(size.width.into(), size.height.into()))
    }
}

impl X11 {
    /// None where it can't be known (no X server).
    pub fn has_window(&mut self, pids: &HashSet<u32>) -> Option<bool> {
        if self.0.is_none() {
            self.0 = Server::connect();
        }
        let server = self.0.as_ref()?;
        let found = server.search(server.root, pids, 3);
        if found.is_none() {
            self.0 = None;
        }
        found
    }
}
