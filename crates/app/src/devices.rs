//! The sound devices and programs the Audio tracks section offers.

use anyhow::Result;
use serde::Serialize;

/// A microphone.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Mic {
    /// What the `mic` setting holds.
    pub name: String,
    /// What a person reads.
    pub label: String,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Devices {
    pub mics: Vec<Mic>,
    /// The programs playing sound now.
    pub apps: Vec<String>,
}

#[cfg(target_os = "linux")]
pub fn list() -> Result<Devices> {
    crate::linux::devices::list()
}

/// The Windows Tracks bring this.
#[cfg(not(target_os = "linux"))]
pub fn list() -> Result<Devices> {
    Ok(Devices::default())
}
