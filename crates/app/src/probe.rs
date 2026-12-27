//! What this PC can record with: asked at every start of a process of its own (`nightcap probe`), which loads
//! FFmpeg and encodes a few tiny frames with NVENC. That also warms the virus scanner's cache, so the first
//! Recording after an install isn't late, and keeps the NVIDIA driver out of the main process.

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::hub::Hub;

/// A probe that hasn't answered by then is stuck in the driver.
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Probe {
    /// The GPU that encodes, as its driver names it.
    pub gpu: Option<String>,
    /// Frames go through NVENC's HEVC encoder.
    pub hevc: bool,
    /// And through its AV1 encoder (RTX 40 and newer).
    pub av1: bool,
}

impl Probe {
    /// As the command line says it.
    pub fn line(&self) -> String {
        let codecs = match (self.hevc, self.av1) {
            (true, true) => "HEVC and AV1",
            (true, false) => "HEVC",
            (false, true) => "AV1",
            (false, false) => "no NVENC",
        };
        match &self.gpu {
            Some(gpu) => format!("{gpu}, {codecs}"),
            None => codecs.into(),
        }
    }
}

/// The result among what the probe printed: a driver may print lines of its own.
fn parse(output: &str) -> Option<Probe> {
    output.lines().rev().find_map(|line| serde_json::from_str(line).ok())
}

/// Runs the probe worker and waits for what it says.
fn ask() -> Result<Probe> {
    let mut command = Command::new(std::env::current_exe().context("finding Nightcap's own binary")?);
    command.arg("probe").stdin(Stdio::null()).stdout(Stdio::piped());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(
        &mut command,
        windows::Win32::System::Threading::CREATE_NO_WINDOW.0,
    );
    let mut child = command.spawn().context("starting the probe")?;
    let mut stdout = child.stdout.take().context("the probe's answer")?;
    let (sender, answer) = mpsc::channel();
    thread::Builder::new().name("probe-answer".into()).spawn(move || {
        let mut output = String::new();
        let _ = stdout.read_to_string(&mut output);
        let _ = sender.send(output);
    })?;
    let output = answer.recv_timeout(TIMEOUT);
    if output.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().context("waiting for the probe")?;
    let output = output.context("the probe didn't answer")?;
    parse(&output).with_context(|| format!("the probe said nothing ({status})"))
}

/// Probes in the background and tells the hub.
pub fn start(hub: Arc<Hub>) -> Result<()> {
    thread::Builder::new().name("probe".into()).spawn(move || match ask() {
        Ok(probe) => {
            log::info!("this PC records with: {}", probe.line());
            hub.probed(probe);
        }
        Err(e) => log::warn!("what this PC records with isn't known: {e:#}"),
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_the_last_line_that_is_one() {
        let output = "libva info: something\n{\"gpu\":\"RTX 4080\",\"hevc\":true,\"av1\":false}\nbye\n";
        assert_eq!(parse(output), Some(Probe { gpu: Some("RTX 4080".into()), hevc: true, av1: false }));
        assert_eq!(parse("crashed\n"), None);
    }

    #[test]
    fn the_line_names_the_gpu_and_what_it_encodes() {
        let probe = |hevc, av1| Probe { gpu: Some("RTX 4080".into()), hevc, av1 }.line();
        assert_eq!(probe(true, true), "RTX 4080, HEVC and AV1");
        assert_eq!(probe(true, false), "RTX 4080, HEVC");
        assert_eq!(Probe::default().line(), "no NVENC");
    }
}
