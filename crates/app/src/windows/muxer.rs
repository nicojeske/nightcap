//! The DASH writer on its own thread: writing a chunk can block for hundreds of milliseconds (a slow disk, a
//! virus scanner), and the picture is sampled on time all the same.

use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

use anyhow::{Context as _, Result, anyhow};
use ffmpeg_next as ffmpeg;

use crate::recording::writer::{TRACKS, Writer};

/// How many pieces may wait for the disk (several seconds) before the recording waits too.
const WAITING: usize = 1000;

enum Piece {
    Video(ffmpeg::Packet),
    /// The next samples of the Mix; the other Tracks are silent until they are captured.
    Mix(Vec<f32>),
}

pub struct Muxer {
    pieces: SyncSender<Piece>,
    thread: JoinHandle<Result<PathBuf>>,
}

impl Muxer {
    pub fn start(mut writer: Writer) -> Result<Muxer> {
        let (pieces, waiting) = mpsc::sync_channel(WAITING);
        let thread = thread::Builder::new()
            .name("muxer".into())
            .spawn(move || {
                for piece in waiting {
                    match piece {
                        Piece::Video(packet) => writer.write_video(packet)?,
                        Piece::Mix(mix) => {
                            let silence = vec![0.0; mix.len()];
                            let mut tracks: [&[f32]; TRACKS] = [&silence; TRACKS];
                            tracks[0] = &mix;
                            writer.write_audio(tracks)?;
                        }
                    }
                }
                writer.finish()
            })
            .context("starting the writer's thread")?;
        Ok(Muxer { pieces, thread })
    }

    /// False once the writing failed; `finish` says why.
    pub fn video(&self, packet: ffmpeg::Packet) -> bool {
        self.pieces.send(Piece::Video(packet)).is_ok()
    }

    pub fn mix(&self, samples: Vec<f32>) -> bool {
        self.pieces.send(Piece::Mix(samples)).is_ok()
    }

    /// Writes what is waiting and ends the Recording.
    pub fn finish(self) -> Result<PathBuf> {
        drop(self.pieces);
        self.thread.join().map_err(|_| anyhow!("the writer's thread died"))?
    }
}
