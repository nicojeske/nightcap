//! Steam's registry key: where Steam is, its process, and `RunningAppID`, watched for changes.

use std::path::PathBuf;

use anyhow::Context as _;
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, REG_SZ, RRF_RT_REG_DWORD,
    RRF_RT_REG_SZ, RegCloseKey, RegDeleteKeyValueW, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
    RegSetKeyValueW,
};
use windows::core::{PCWSTR, w};

const STEAM: PCWSTR = w!(r"Software\Valve\Steam");
const ACTIVE_PROCESS: PCWSTR = w!(r"Software\Valve\Steam\ActiveProcess");

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
/// The value's name is the installer's product name: its uninstaller deletes that value.
const RUN_VALUE: PCWSTR = w!("Nightcap");

/// Makes `command` run at every login of this user, or with None no longer.
pub fn set_run(command: Option<&str>) -> anyhow::Result<()> {
    let result = match command {
        Some(command) => {
            let text: Vec<u16> = command.encode_utf16().chain([0]).collect();
            let bytes = size_of_val(text.as_slice()) as u32;
            // SAFETY: the NUL-terminated text and its size in bytes
            unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN, RUN_VALUE, REG_SZ.0, Some(text.as_ptr().cast()), bytes) }
        }
        // SAFETY: constant names
        None => unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, RUN_VALUE) },
    };
    if command.is_none() && result == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    result.ok().context("writing the Run key")
}

/// The appid of the Game Steam says is running; 0: none.
pub fn running_appid() -> u32 {
    dword(STEAM, w!("RunningAppID")).unwrap_or(0)
}

/// The Steam client's process, as Steam last wrote it: it may be gone since.
pub fn steam_pid() -> Option<u32> {
    dword(ACTIVE_PROCESS, w!("pid")).filter(|&pid| pid != 0)
}

/// The Steam client's language (`english`, `german`, ...).
pub fn language() -> Option<String> {
    string(STEAM, w!("Language"))
}

/// Where Steam is installed.
pub fn steam_path() -> Option<PathBuf> {
    // Steam writes it with forward slashes
    string(STEAM, w!("SteamPath")).map(|p| PathBuf::from(p.replace('/', r"\")))
}

/// A REG_SZ value that isn't empty.
fn string(key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: the buffer and its size in bytes
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if r.is_err() {
        return None;
    }
    let value = String::from_utf16_lossy(&buffer[..(bytes as usize / 2).saturating_sub(1)]);
    Some(value).filter(|v| !v.is_empty())
}

fn dword(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut bytes = 4u32;
    // SAFETY: room for a DWORD, and its size
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut bytes),
        )
    };
    r.is_ok().then_some(value)
}

/// Calls `changed` after every change under Steam's key, until it returns false or the key can't be watched
/// (Steam was never installed for this user).
pub fn watch(mut changed: impl FnMut() -> bool) {
    let mut key = HKEY::default();
    // SAFETY: an out parameter; the key is closed below
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, STEAM, None, KEY_NOTIFY, &mut key) }.is_err() {
        log::warn!("Steam's registry key can't be watched: looking every half second instead");
        return;
    }
    let filter = REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME;
    // SAFETY: an open key; without an event the call returns when something changed
    while unsafe { RegNotifyChangeKeyValue(key, true, filter, None, false) }.is_ok() && changed() {}
    // SAFETY: opened above
    let _ = unsafe { RegCloseKey(key) };
}
