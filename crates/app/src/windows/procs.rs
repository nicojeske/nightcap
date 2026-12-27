//! The processes running, with what `steam::runs` needs of each.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, FILETIME, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

use crate::steam::runs::{Now, Process};

/// The processes this user can ask about (others' and the system's can't be a Game of this user's).
pub fn processes() -> Vec<Process> {
    let mut out = vec![];
    // SAFETY: the snapshot is ours; the entry carries its size
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            out.extend(process(entry.th32ProcessID, entry.th32ParentProcessID));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    out
}

/// Whether a process runs with administrator rights. From a process without them, an elevated one's token
/// can't be opened.
pub fn elevated(pid: u32) -> bool {
    // SAFETY: the handles are closed before returning; the out parameters have the sizes given
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(process);
        if let Err(e) = opened {
            return e.code() == ERROR_ACCESS_DENIED.to_hresult();
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut length = 0;
        let size = size_of::<TOKEN_ELEVATION>() as u32;
        let known = GetTokenInformation(token, TokenElevation, Some((&raw mut elevation).cast()), size, &mut length);
        let _ = CloseHandle(token);
        known.is_ok() && elevation.TokenIsElevated != 0
    }
}

/// The current time: the wall clock is the one processes' start times are in (100 ns ticks since 1601).
pub fn now() -> Now {
    static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);
    let ticks = |d: Duration| (d.as_nanos() / 100) as u64;
    let since_1970 = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    Now { wall: 116_444_736_000_000_000 + ticks(since_1970), steady: ticks(STARTED.elapsed()) }
}

fn process(pid: u32, parent: u32) -> Option<Process> {
    // SAFETY: the handle is closed before returning; the buffers are ours
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut created, mut other) = (FILETIME::default(), [FILETIME::default(); 3]);
        let [exited, kernel, user] = &mut other;
        let times = GetProcessTimes(handle, &mut created, exited, kernel, user);
        let mut name = [0u16; 32768];
        let mut length = name.len() as u32;
        let named = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut length);
        let _ = CloseHandle(handle);
        times.ok()?;
        let exe = if named.is_ok() { String::from_utf16_lossy(&name[..length as usize]) } else { String::new() };
        let created = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
        Some(Process { pid, parent, created, exe })
    }
}
