//! What the tray shows for a status. The shell draws it.

use crate::ipc::Status;
use crate::update::{Install, UpdateStatus};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    /// A grey crescent.
    Idle,
    /// The crescent with a red dot.
    Recording,
    /// An amber triangle; wins over the dot.
    Warning,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Tray {
    pub icon: Icon,
    pub tooltip: String,
    /// The menu's greyed first line.
    pub status_line: String,
    /// One menu line per active warning: its id and its text.
    pub warnings: Vec<(String, String)>,
    /// The menu's update line, and whether it can be clicked.
    pub update: Option<(String, bool)>,
    /// "Don't record <Game>" while a Game runs: its appid and the menu line.
    pub skip: Option<(u32, String)>,
}

pub fn tray(status: &Status) -> Tray {
    let status_line = match &status.recording {
        Some(r) => format!("● Recording {} · {}", r.game, duration(r.seconds)),
        None => "Waiting for a game".into(),
    };
    let warnings: Vec<_> = status.warnings.iter().map(|w| (w.id.clone(), format!("⚠ {}", w.title))).collect();
    let loud = status.warnings.iter().find(|w| !w.quiet);
    let icon = match (loud, &status.recording) {
        (Some(_), _) => Icon::Warning,
        (None, Some(_)) => Icon::Recording,
        (None, None) => Icon::Idle,
    };
    let tooltip = loud.map_or_else(|| status_line.clone(), |w| w.title.clone());
    let skip = status.game.as_ref().map(|g| (g.appid, format!("Don't record {}", g.name)));
    Tray { icon, tooltip, status_line, warnings, update: update_line(&status.update), skip }
}

fn update_line(update: &UpdateStatus) -> Option<(String, bool)> {
    let version = update.available.as_ref()?;
    Some(match &update.install {
        None => (format!("Update to {version}"), true),
        Some(Install::Waiting { game }) => (format!("Installs {version} when {game} closes"), false),
        Some(Install::Downloading | Install::Installing) => (format!("Updating to {version}…"), false),
    })
}

/// "12 min", "1 h 12 min".
fn duration(seconds: u64) -> String {
    let minutes = seconds / 60;
    match minutes / 60 {
        0 => format!("{minutes} min"),
        hours => format!("{hours} h {} min", minutes % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{Game, Recording};
    use crate::warnings::{Section, Warning};

    fn recording(seconds: u64) -> Option<Recording> {
        Some(Recording { appid: 7, game: "Portal 2".into(), seconds })
    }

    #[test]
    fn idle_is_the_crescent_waiting_for_a_game() {
        let t = tray(&Status::default());
        assert_eq!(t.icon, Icon::Idle);
        assert_eq!((t.status_line.as_str(), t.tooltip.as_str()), ("Waiting for a game", "Waiting for a game"));
        assert!(t.warnings.is_empty());
    }

    #[test]
    fn a_recording_shows_the_dot_the_game_and_how_long() {
        let t = tray(&Status { recording: recording(72 * 60 + 30), ..Status::default() });
        assert_eq!(t.icon, Icon::Recording);
        assert_eq!(t.tooltip, "● Recording Portal 2 · 1 h 12 min");
        let t = tray(&Status { recording: recording(59), ..Status::default() });
        assert_eq!(t.status_line, "● Recording Portal 2 · 0 min");
    }

    #[test]
    fn a_running_game_can_be_left_out_from_the_menu() {
        let game = Some(Game { appid: 7, name: "Portal 2".into() });
        let t = tray(&Status { game, ..Status::default() });
        assert_eq!(t.skip, Some((7, "Don't record Portal 2".into())));
        assert_eq!(tray(&Status::default()).skip, None);
    }

    #[test]
    fn a_quiet_warning_is_only_a_menu_line() {
        let warnings = vec![Warning::new("marker", Section::Marker, "Marker hotkey not set", "").quiet()];
        let t = tray(&Status { warnings, ..Status::default() });
        assert_eq!((t.icon, t.tooltip.as_str()), (Icon::Idle, "Waiting for a game"));
        assert_eq!(t.warnings, [("marker".to_string(), "⚠ Marker hotkey not set".to_string())]);
    }

    #[test]
    fn a_found_update_has_a_menu_line_that_says_when_it_installs() {
        let line = |install| {
            let update = UpdateStatus { available: Some("0.3.0".into()), install, ..UpdateStatus::default() };
            tray(&Status { update, ..Status::default() }).update
        };
        assert_eq!(tray(&Status::default()).update, None);
        assert_eq!(line(None), Some(("Update to 0.3.0".into(), true)));
        let waiting = Some(Install::Waiting { game: "Portal 2".into() });
        assert_eq!(line(waiting), Some(("Installs 0.3.0 when Portal 2 closes".into(), false)));
        assert_eq!(line(Some(Install::Downloading)), Some(("Updating to 0.3.0…".into(), false)));
    }

    #[test]
    fn a_warning_wins_over_the_dot_and_has_its_own_line() {
        let warnings = vec![
            Warning::new("disk", Section::Buffer, "Disk almost full", ""),
            Warning::new("gpu", Section::Video, "No NVENC", ""),
        ];
        let t = tray(&Status { recording: recording(120), warnings, ..Status::default() });
        assert_eq!(t.icon, Icon::Warning);
        assert_eq!(t.tooltip, "Disk almost full");
        assert_eq!(t.status_line, "● Recording Portal 2 · 2 min");
        let lines = [("disk".to_string(), "⚠ Disk almost full".to_string()), ("gpu".into(), "⚠ No NVENC".into())];
        assert_eq!(t.warnings, lines);
    }
}
