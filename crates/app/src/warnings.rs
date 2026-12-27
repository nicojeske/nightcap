//! The warning model: a cause raises one warning, which lasts until the cause clears it. A cause is named
//! by the warning's `id`; a slice that brings a new cause picks a new id.

use serde::{Deserialize, Serialize};

/// The settings window's sections, in sidebar order.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Section {
    Status,
    Video,
    Audio,
    Marker,
    Games,
    Buffer,
}

/// The button on a warning's card, beside "Open log".
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Action {
    pub label: String,
    /// The section it leads to.
    pub section: Option<Section>,
    /// Or the page or `steam://` link it opens.
    pub url: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    pub id: String,
    /// The section that gets a dot.
    pub section: Section,
    pub title: String,
    /// One paragraph: why.
    pub body: String,
    pub action: Option<Action>,
    /// Only a dot on its section and a line in the tray's menu: no amber icon, no notification.
    #[serde(default)]
    pub quiet: bool,
}

impl Warning {
    pub fn new(id: &str, section: Section, title: impl Into<String>, body: impl Into<String>) -> Warning {
        Warning { id: id.into(), section, title: title.into(), body: body.into(), action: None, quiet: false }
    }
}

impl Warning {
    /// With a button that leads to `section`.
    pub fn leads_to(mut self, label: &str, section: Section) -> Warning {
        self.action = Some(Action { label: label.into(), section: Some(section), url: None });
        self
    }

    /// With a button that opens `url`.
    pub fn opens(mut self, label: &str, url: &str) -> Warning {
        self.action = Some(Action { label: label.into(), section: None, url: Some(url.into()) });
        self
    }

    /// Something left to do rather than something wrong.
    pub fn quiet(mut self) -> Warning {
        self.quiet = true;
        self
    }
}

/// The id of the warning that a Game run isn't recorded because NVENC didn't open.
pub const NO_NVENC: &str = "no-nvenc";

/// Why this run of `game` isn't recorded.
pub fn no_nvenc(game: &str) -> Warning {
    let body = format!(
        "Nightcap records with NVIDIA's video encoder (NVENC), and it didn't open, so this run of {game} isn't \
         being recorded: the game doesn't render on an NVIDIA GPU, the graphics driver is too old, or other \
         programs use all the encoder's sessions. Nightcap tries again when you next start a game. The log says \
         what went wrong."
    );
    Warning::new(NO_NVENC, Section::Video, "Nightcap can't record: no NVENC", body).opens(DRIVERS.0, DRIVERS.1)
}

/// Where an NVIDIA driver that is new enough comes from.
const DRIVERS: (&str, &str) = ("Get the NVIDIA driver", "https://www.nvidia.com/drivers");

/// Said by the probe at start: nothing will be recorded.
pub fn no_nvenc_at_start() -> Warning {
    let body = "Nightcap records with NVIDIA's video encoder (NVENC), and it didn't open on this PC: there is \
                no NVIDIA graphics card, its driver is older than version 570, or other programs use all the \
                encoder's sessions. Games aren't recorded until it opens. The log says what went wrong.";
    Warning::new(NO_NVENC, Section::Video, "Nightcap can't record: no NVENC", body).opens(DRIVERS.0, DRIVERS.1)
}

/// The id of the warning that a Game run is given up because its worker kept failing.
pub const WORKER_FAILED: &str = "worker-failed";

/// Why this run of `game` isn't recorded any more.
pub fn worker_failed(game: &str) -> Warning {
    let body = format!(
        "Nightcap's recording worker failed 3 times during this run of {game}, so the run isn't recorded any more. \
         Nightcap tries again when you next start a game. The log says what went wrong."
    );
    Warning::new(WORKER_FAILED, Section::Status, format!("Recording {game}: worker failed 3 times"), body)
}

/// The id of the warning that Nightcap crashed and started again.
pub const RESTARTED: &str = "restarted";

pub fn restarted() -> Warning {
    let body = "Nightcap stopped unexpectedly and has started again. What was recorded until then is kept. The log \
                says what went wrong.";
    Warning::new(RESTARTED, Section::Status, "Nightcap restarted after a crash", body)
}

/// The active warnings, oldest first.
#[derive(Default, Debug)]
pub struct Warnings(Vec<Warning>);

impl Warnings {
    /// True if the cause had no warning yet.
    pub fn raise(&mut self, warning: Warning) -> bool {
        match self.0.iter_mut().find(|w| w.id == warning.id) {
            Some(old) => {
                *old = warning;
                false
            }
            None => {
                self.0.push(warning);
                true
            }
        }
    }

    /// True if the cause had one.
    pub fn clear(&mut self, id: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|w| w.id != id);
        self.0.len() != before
    }

    pub fn active(&self) -> &[Warning] {
        &self.0
    }
}
