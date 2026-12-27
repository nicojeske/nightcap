//! Start with the system: Nightcap's entry in the desktop's XDG autostart folder (Linux), its value in the
//! user's `Run` key (Windows). Put right at every start, as the AppImage may have moved.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

/// The program the user started, to be started again: the AppImage where this runs from one (its own binary
/// is in a temporary mount), else this binary.
pub fn own_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("finding Nightcap's own binary")?;
    Ok(program(exe, std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR")))
}

/// `APPIMAGE` is inherited: it is ours only if `exe` is inside its `APPDIR`.
fn program(exe: PathBuf, appimage: Option<std::ffi::OsString>, appdir: Option<std::ffi::OsString>) -> PathBuf {
    match (appimage, appdir) {
        (Some(image), Some(dir)) if exe.starts_with(&dir) => image.into(),
        _ => exe,
    }
}

/// `exe` as a desktop file's `Exec` takes it: quoted, with what the quotes and the file's strings escape.
pub fn desktop_exec(exe: &Path) -> String {
    let mut quoted = String::new();
    for c in exe.display().to_string().chars() {
        match c {
            // escaped once for the quotes, and the backslash of that once more for the string
            '"' | '`' | '$' => quoted.extend(['\\', '\\', c]),
            '\\' => quoted.push_str(r"\\\\"),
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    format!("\"{quoted}\"")
}

/// The autostart entry under the user's config folder.
pub fn entry(config_home: &Path) -> PathBuf {
    config_home.join("autostart/de.nicojeske.nightcap.desktop")
}

/// Puts the XDG autostart entry for `exe` there, or removes it.
pub fn apply_xdg(config_home: &Path, exe: &Path, on: bool) -> Result<()> {
    let file = entry(config_home);
    if !on {
        return remove_file(&file);
    }
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Nightcap\nComment=Records your Steam games in the background\n\
         Exec={}\nTerminal=false\n",
        desktop_exec(exe)
    );
    if std::fs::read_to_string(&file).is_ok_and(|installed| installed == text) {
        return Ok(());
    }
    let dir = file.parent().context("the entry has no folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    crate::recording::writer::write_atomically(&file, text)
}

/// Removes `file`, which may be gone already.
pub(crate) fn remove_file(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", file.display()))
        }
        _ => Ok(()),
    }
}

/// A debug build doesn't start with the system: it would put a developer's build there. It still takes an
/// entry away.
fn not_from_this_build(on: bool) -> bool {
    on && cfg!(debug_assertions)
}

/// Makes starting with the system what `on` says.
#[cfg(target_os = "linux")]
pub fn apply(config_home: &Path, on: bool) -> Result<()> {
    if not_from_this_build(on) {
        return Ok(());
    }
    apply_xdg(config_home, &own_exe()?, on)
}

/// Makes starting with the system what `on` says.
#[cfg(windows)]
pub fn apply(_config_home: &Path, on: bool) -> Result<()> {
    if not_from_this_build(on) {
        return Ok(());
    }
    let command = format!("\"{}\"", own_exe()?.display());
    crate::windows::registry::set_run(on.then_some(command.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_starts_the_program_and_goes_when_switched_off() {
        let config = tempfile::tempdir().unwrap();
        apply_xdg(config.path(), Path::new("/opt/My Apps/Nightcap.AppImage"), true).unwrap();
        let file = config.path().join("autostart/de.nicojeske.nightcap.desktop");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("[Desktop Entry]\n"));
        assert!(text.contains("\nExec=\"/opt/My Apps/Nightcap.AppImage\"\n"), "{text}");
        apply_xdg(config.path(), Path::new("/moved/Nightcap.AppImage"), true).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("Exec=\"/moved/Nightcap.AppImage\""));
        apply_xdg(config.path(), Path::new("/moved/Nightcap.AppImage"), false).unwrap();
        assert!(!file.exists());
        apply_xdg(config.path(), Path::new("/moved/Nightcap.AppImage"), false).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_debug_build_doesnt_put_itself_into_autostart() {
        let config = tempfile::tempdir().unwrap();
        apply(config.path(), true).unwrap();
        assert_eq!(entry(config.path()).exists(), !cfg!(debug_assertions));
    }

    #[test]
    fn exec_escapes_what_the_desktop_file_would_read_otherwise() {
        assert_eq!(desktop_exec(Path::new(r#"/a$b"c%d\e"#)), r#""/a\\$b\\"c%%d\\\\e""#);
    }

    #[test]
    fn only_an_appimage_that_holds_this_binary_counts() {
        let os = |s: &str| Some(std::ffi::OsString::from(s));
        let inside = PathBuf::from("/tmp/.mount_x/usr/bin/nightcap");
        assert_eq!(program(inside.clone(), os("/a/N.AppImage"), os("/tmp/.mount_x")), PathBuf::from("/a/N.AppImage"));
        // a terminal that is an AppImage itself hands its variables down
        let loose = PathBuf::from("/usr/bin/nightcap");
        assert_eq!(program(loose.clone(), os("/a/Editor.AppImage"), os("/tmp/.mount_y")), loose);
        assert_eq!(program(inside.clone(), None, None), inside);
    }
}
