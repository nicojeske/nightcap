//! The DASH writer on its own thread: writing a chunk can block for hundreds of milliseconds (a slow or busy
//! disk, a virus scanner), and the picture is taken on time all the same.

use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

use anyhow::{Context as _, Result, anyhow};
use ffmpeg_next as ffmpeg;

use super::writer::{TRACKS, Writer};

/// How many pieces may wait for the disk (several seconds) before the recording waits too.
const WAITING: usize = 1000;

/// What a [`Muxer`] writes into: [`Writer`], or a test's stand-in.
pub trait Sink: Send + 'static {
    fn video(&mut self, packet: ffmpeg::Packet) -> Result<()>;
    fn audio(&mut self, tracks: [Vec<f32>; TRACKS]) -> Result<()>;
    fn finish(self) -> Result<PathBuf>;
}

impl Sink for Writer {
    fn video(&mut self, packet: ffmpeg::Packet) -> Result<()> {
        self.write_video(packet)
    }

    fn audio(&mut self, tracks: [Vec<f32>; TRACKS]) -> Result<()> {
        self.write_audio(std::array::from_fn(|k| tracks[k].as_slice()))
    }

    fn finish(self) -> Result<PathBuf> {
        Writer::finish(self)
    }
}

enum Piece {
    Video(ffmpeg::Packet),
    Audio([Vec<f32>; TRACKS]),
}

pub struct Muxer {
    pieces: SyncSender<Piece>,
    thread: JoinHandle<Result<PathBuf>>,
}

impl Muxer {
    pub fn start(mut sink: impl Sink) -> Result<Muxer> {
        let (pieces, waiting) = mpsc::sync_channel(WAITING);
        let thread = thread::Builder::new()
            .name("muxer".into())
            .spawn(move || {
                for piece in waiting {
                    match piece {
                        Piece::Video(packet) => sink.video(packet)?,
                        Piece::Audio(tracks) => sink.audio(tracks)?,
                    }
                }
                sink.finish()
            })
            .context("starting the writer's thread")?;
        Ok(Muxer { pieces, thread })
    }

    /// The next frame's packet, as [`Writer::write_video`] takes it. False once the writing failed; `finish`
    /// says why.
    pub fn video(&self, packet: ffmpeg::Packet) -> bool {
        self.pieces.send(Piece::Video(packet)).is_ok()
    }

    /// The next samples of the Tracks, as [`Writer::write_audio`] takes them; false as for `video`.
    pub fn audio(&self, tracks: [Vec<f32>; TRACKS]) -> bool {
        self.pieces.send(Piece::Audio(tracks)).is_ok()
    }

    /// Writes what is waiting and ends the Recording.
    pub fn finish(self) -> Result<PathBuf> {
        drop(self.pieces);
        self.thread.join().map_err(|_| anyhow!("the writer's thread died"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    /// A disk that takes nothing until told to.
    struct Stuck {
        go: Receiver<()>,
        written: Sender<usize>,
        count: usize,
    }

    impl Sink for Stuck {
        fn video(&mut self, _: ffmpeg::Packet) -> Result<()> {
            if self.count == 0 {
                self.go.recv()?;
            }
            self.count += 1;
            Ok(())
        }
        fn audio(&mut self, _: [Vec<f32>; TRACKS]) -> Result<()> {
            self.count += 1;
            Ok(())
        }
        fn finish(self) -> Result<PathBuf> {
            self.written.send(self.count)?;
            Ok("done".into())
        }
    }

    #[test]
    fn a_disk_that_blocks_holds_up_neither_picture_nor_sound() {
        let (go, gate) = channel();
        let (written, count) = channel();
        let (returned, all_sent) = channel();
        let recorder = thread::spawn(move || {
            let muxer = Muxer::start(Stuck { go: gate, written, count: 0 }).unwrap();
            for _ in 0..120 {
                assert!(muxer.video(ffmpeg::Packet::empty()));
                assert!(muxer.audio(Default::default()));
            }
            returned.send(()).unwrap();
            muxer.finish()
        });
        all_sent.recv_timeout(Duration::from_secs(10)).expect("the recorder waits for the disk");
        go.send(()).unwrap();
        assert_eq!(recorder.join().unwrap().unwrap(), PathBuf::from("done"));
        assert_eq!(count.recv().unwrap(), 240);
    }

    #[test]
    fn a_failed_write_is_reported() {
        let (go, gate) = channel();
        let (written, _count) = channel();
        drop(go); // the first write fails
        let muxer = Muxer::start(Stuck { go: gate, written, count: 0 }).unwrap();
        muxer.video(ffmpeg::Packet::empty());
        assert!(muxer.finish().is_err());
    }
}
