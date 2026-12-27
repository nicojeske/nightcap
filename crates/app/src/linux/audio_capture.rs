//! What the PC plays: the default output's monitor, captured through PipeWire. (The Mix; the other Tracks
//! come with "Linux Tracks".)

use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use anyhow::{Context as _, Result};
use pipewire as pw;
use pw::spa;
use pw::spa::pod::Pod;

use crate::recording::writer::SAMPLE_RATE;

/// A piece of captured audio, interleaved stereo.
pub struct Piece {
    /// When its first sample was played, `CLOCK_MONOTONIC` microseconds.
    pub at_us: i64,
    pub samples: Vec<f32>,
}

pub struct Capture {
    pub pieces: mpsc::Receiver<Piece>,
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    pub fn start() -> Result<Capture> {
        let (send, pieces) = mpsc::channel();
        let (quit, quit_receiver) = pw::channel::channel();
        let (ready_send, ready) = mpsc::channel();
        let thread = thread::Builder::new().name("audio".into()).spawn(move || {
            if let Err(e) = run(send, quit_receiver, &ready_send) {
                let _ = ready_send.send(Err(e));
            }
        })?;
        ready.recv().context("the audio thread ended")??;
        Ok(Capture { pieces, quit, thread: Some(thread) })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(send: mpsc::Sender<Piece>, quit: pw::channel::Receiver<()>, ready: &mpsc::Sender<Result<()>>) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None).context("connecting to PipeWire")?;
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        // the monitor of the default sink, following it when the default changes
        *pw::keys::STREAM_CAPTURE_SINK => "true",
        *pw::keys::NODE_NAME => "nightcap-mix",
    };
    let stream = pw::stream::StreamBox::new(&core, "Nightcap", props)?;
    let _listener = stream
        .add_local_listener_with_user_data(send)
        .process(|stream, send| {
            let now = super::now_us();
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let Some(data) = buffer.datas_mut().first_mut() else { return };
            let (offset, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
            let Some(bytes) = data.data().and_then(|d| d.get(offset..offset + size)) else { return };
            let samples: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            if samples.is_empty() {
                return;
            }
            let duration = samples.len() as i64 / 2 * 1_000_000 / i64::from(SAMPLE_RATE);
            let _ = send.send(Piece { at_us: now - duration, samples });
        })
        .register()?;

    let mut format = spa::param::audio::AudioInfoRaw::new();
    format.set_format(spa::param::audio::AudioFormat::F32LE);
    format.set_rate(SAMPLE_RATE);
    format.set_channels(2);
    let object = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: format.into(),
    };
    let bytes = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(object),
    )
    .context("describing the audio format")?
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&bytes).context("describing the audio format")?];
    stream.connect(
        spa::utils::Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;
    let _quit = quit.attach(mainloop.loop_(), {
        let mainloop = mainloop.clone();
        move |()| mainloop.quit()
    });
    let _ = ready.send(Ok(()));
    mainloop.run();
    Ok(())
}
