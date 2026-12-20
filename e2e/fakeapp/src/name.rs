//! Running under another process name. Nightcap and PipeWire know an app by its executable's
//! name (PipeWire's `application.process.binary`, the Windows process name), so a role that
//! must pass as Discord runs from a hard link (or copy) of this binary called `Discord`.
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result};

const GUARD: &str = "FAKEAPP_RENAMED";

fn exe_name(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

/// A path to this binary named `name`: reused while this binary is unchanged.
fn link(name: &str) -> Result<PathBuf> {
    let me = std::env::current_exe()?;
    let meta = std::fs::metadata(&me)?;
    let stamp = meta.modified()?.duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let dir = std::env::temp_dir().join("fakeapp-names").join(format!("{:x}-{stamp:x}", meta.len()));
    let dest = dir.join(exe_name(name));
    if dest.exists() {
        return Ok(dest);
    }
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".{}.{}", exe_name(name), std::process::id()));
    if std::fs::hard_link(&me, &tmp).is_err() {
        std::fs::copy(&me, &tmp).with_context(|| format!("copy {} to {}", me.display(), tmp.display()))?;
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}

/// Makes sure this process runs as `name`. Linux: exec()s the renamed binary (same pid; only
/// returns on error). Windows: runs it as a child and returns its exit code.
pub fn become_named(name: &str) -> Result<Option<i32>> {
    let me = std::env::current_exe()?;
    let current = me.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    if current == name || std::env::var_os(GUARD).is_some() {
        return Ok(None);
    }
    let target = link(name)?;
    let mut cmd = Command::new(&target);
    cmd.args(std::env::args_os().skip(1)).env(GUARD, "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec()).with_context(|| format!("exec {}", target.display()))
    }
    #[cfg(windows)]
    {
        let status = cmd.status().with_context(|| format!("run {}", target.display()))?;
        Ok(Some(status.code().unwrap_or(1)))
    }
}
