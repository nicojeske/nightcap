//! The four Tracks' sound, through PipeWire. The Mic Track is an ordinary capture of a source. The Game, Voice
//! and Other Tracks are taps: capture streams of Nightcap's own that nothing connects by itself, into which the
//! matching apps' output ports are linked besides wherever they play, so what the user hears stays as it is.
//! The registry is watched, so apps that start later or make their streams anew are picked up.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context as _, Result};
use pipewire as pw;
use pw::proxy::ProxyT as _;
use pw::spa;
use pw::spa::pod::Pod;
use pw::types::ObjectType;

use super::procs;
use super::routing::{self, Graph, Output, Port, Processes, Props};
use crate::audio::Track;
use crate::config::AudioSettings;
use crate::recording::writer::SAMPLE_RATE;

/// A piece of one Track's captured audio, interleaved stereo: what one capture cycle brought.
pub struct Piece {
    pub track: Track,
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
    /// Captures for the Game that runs under the `reaper` process.
    pub fn start(reaper: u32, settings: AudioSettings) -> Result<Capture> {
        let (send, pieces) = mpsc::channel();
        let (quit, quit_receiver) = pw::channel::channel();
        let (ready_send, ready) = mpsc::channel();
        let thread = thread::Builder::new().name("audio".into()).spawn(move || {
            if let Err(e) = run(reaper, settings, send, quit_receiver, &ready_send) {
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

/// The Game's processes and their neighbours, read from `/proc` when first asked for.
struct Procs {
    reaper: u32,
    game: OnceCell<HashMap<u32, String>>,
}

impl Processes for Procs {
    fn game(&self) -> &HashMap<u32, String> {
        self.game.get_or_init(|| procs::tree(self.reaper))
    }
    fn comm(&self, pid: u32) -> Option<String> {
        procs::comm(pid)
    }
}

/// A bound object, kept for its events.
type Bound = (Box<dyn pw::proxy::ProxyT>, Box<dyn pw::proxy::Listener>);

#[derive(Default)]
struct State {
    graph: Graph,
    bound: HashMap<u32, Bound>,
    /// The links made, by (output port, input port).
    links: HashMap<(u32, u32), Linked>,
    /// Links the server removed or refused, and when: they are dropped and made again.
    failed: Vec<(u32, u32)>,
    lost: HashMap<(u32, u32), i64>,
    /// Something changed since the links were last brought up to date.
    changed: bool,
}

/// A link of ours, and what tells that it is gone.
type Linked = (pw::proxy::ProxyListener, pw::link::Link);

fn run(
    reaper: u32,
    settings: AudioSettings,
    send: mpsc::Sender<Piece>,
    quit: pw::channel::Receiver<()>,
    ready: &mpsc::Sender<Result<()>>,
) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None).context("connecting to PipeWire")?;
    let registry = core.get_registry_rc().context("reading PipeWire's registry")?;
    let state = Rc::new(RefCell::new(State::default()));

    let mut streams = vec![];
    for (track, name) in
        [(Track::Game, "nightcap-game"), (Track::Voice, "nightcap-voice"), (Track::Other, "nightcap-other")]
    {
        let mut props = capture_props(name);
        props.insert("node.autoconnect", "false");
        streams.push((track, stream(&core, track, props, &routing::TAP_CHANNELS, send.clone())?));
    }
    let mut props = capture_props("nightcap-mic");
    if let Some(mic) = &settings.mic {
        // the chosen source or silence, never another one; linked again when it comes back
        props.insert("target.object", mic.as_str());
        props.insert("node.dont-fallback", "true");
        props.insert("node.linger", "true");
    }
    let mic = stream(&core, Track::Mic, props, &["FL", "FR"], send)?;

    let _registry_listener = registry
        .add_listener_local()
        .global({
            let (state, registry) = (state.clone(), registry.clone());
            move |global| add(&state, &registry, global)
        })
        .global_remove({
            let state = state.clone();
            move |id| {
                let mut state = state.borrow_mut();
                state.graph.remove(id);
                state.bound.remove(&id);
                state.links.retain(|&(out, input), _| out != id && input != id);
                state.changed = true;
            }
        })
        .register();

    let timer = mainloop.loop_().add_timer({
        let (state, core) = (state.clone(), core.clone());
        let taps: Vec<(Track, *const pw::stream::Stream)> =
            streams.iter().map(|(track, (s, _))| (*track, &**s as *const pw::stream::Stream)).collect();
        let shared = Rc::downgrade(&state);
        move |_| {
            // SAFETY: the streams outlive the timer source, which is dropped before them
            let taps = taps.iter().map(|&(track, s)| (track, unsafe { &*s }.node_id())).collect();
            update(&mut state.borrow_mut(), &shared, &core, &taps, reaper, &settings.voice_apps);
        }
    });
    let tick = Duration::from_millis(100);
    timer.update_timer(Some(tick), Some(tick)).into_result().context("starting the audio timer")?;

    let _quit = quit.attach(mainloop.loop_(), {
        let mainloop = mainloop.clone();
        move |()| mainloop.quit()
    });
    let _ = ready.send(Ok(()));
    mainloop.run();
    drop(timer);
    drop(state.borrow_mut().links.drain().collect::<Vec<_>>());
    drop(mic);
    Ok(())
}

/// Brings the links up to date with what plays now.
fn update(
    state: &mut State,
    shared: &Weak<RefCell<State>>,
    core: &pw::core::CoreRc,
    taps: &HashMap<Track, u32>,
    reaper: u32,
    voice_apps: &[String],
) {
    let now = super::now_us();
    for link in std::mem::take(&mut state.failed) {
        if state.links.remove(&link).is_some() {
            log::warn!("the link from port {} to {} is gone: making it again", link.0, link.1);
            state.lost.insert(link, now);
            state.changed = true;
        }
    }
    if !std::mem::take(&mut state.changed) {
        return;
    }
    state.graph.classify(&Procs { reaper, game: OnceCell::new() }, voice_apps);
    let wanted = state.graph.wanted_links(taps);
    state.links.retain(|link, _| wanted.contains(link));
    state.lost.retain(|link, _| wanted.contains(link));
    let (make, waiting) = routing::links_to_make(&wanted, |l| state.links.contains_key(l), &state.lost, now);
    state.changed |= waiting;
    for (out, input) in make {
        let ports = (state.graph.ports.get(&out), state.graph.ports.get(&input));
        let (Some(from), Some(to)) = ports else { continue };
        let props = pw::properties::properties! {
            "link.output.port" => out.to_string(),
            "link.input.port" => input.to_string(),
            "link.output.node" => from.node.to_string(),
            "link.input.node" => to.node.to_string(),
            // the link goes when Nightcap does
            "object.linger" => "false",
        };
        match core.create_object::<pw::link::Link>("link-factory", &props) {
            Ok(link) => {
                // Called from the main loop, never from within this function; a borrow that is taken all the
                // same must not bring the capture down
                let gone = {
                    let shared = shared.clone();
                    move || {
                        if let Some(state) = shared.upgrade()
                            && let Ok(mut state) = state.try_borrow_mut()
                        {
                            state.failed.push((out, input));
                        }
                    }
                };
                let refused = gone.clone();
                let listener =
                    link.upcast_ref().add_listener_local().removed(gone).error(move |_, _, _| refused()).register();
                state.links.insert((out, input), (listener, link));
            }
            Err(e) => {
                log::warn!("can't link port {out} to {input}: {e}");
                state.lost.insert((out, input), now);
                state.changed = true;
            }
        }
    }
    // the tap nodes and their ports may not be there yet
    if taps.values().any(|&node| !state.graph.ports.values().any(|p| p.node == node)) {
        state.changed = true;
    }
}

/// Takes a new global into the graph, binding it if its properties are needed.
fn add(
    state: &Rc<RefCell<State>>,
    registry: &pw::registry::RegistryRc,
    global: &pw::registry::GlobalObject<&spa::utils::dict::DictRef>,
) {
    let id = global.id;
    let Some(props) = global.props else { return };
    let number = |key: &str| props.get(key).and_then(|v| v.parse::<u32>().ok());
    let mut st = state.borrow_mut();
    match global.type_ {
        ObjectType::Node => {
            let class = props.get("media.class").unwrap_or_default();
            if class.starts_with("Audio/Sink") || class == "Audio/Duplex" {
                st.graph.sinks.insert(id);
            } else if class == "Stream/Output/Audio" {
                st.graph.outputs.insert(id, Output::default());
                let Ok(node) = registry.bind::<pw::node::Node, _>(global) else { return };
                let listener = node
                    .add_listener_local()
                    .info({
                        let state = Rc::downgrade(state);
                        move |info| {
                            let (Some(state), Some(props)) = (state.upgrade(), info.props()) else { return };
                            let mut state = state.borrow_mut();
                            state.graph.set_output_props(id, owned(props));
                            state.changed = true;
                        }
                    })
                    .register();
                st.bound.insert(id, (Box::new(node), Box::new(listener)));
            }
        }
        ObjectType::Client => {
            let Ok(client) = registry.bind::<pw::client::Client, _>(global) else { return };
            let listener = client
                .add_listener_local()
                .info({
                    let state = Rc::downgrade(state);
                    move |info| {
                        let (Some(state), Some(props)) = (state.upgrade(), info.props()) else { return };
                        let mut state = state.borrow_mut();
                        state.graph.clients.insert(id, owned(props));
                        state.changed = true;
                    }
                })
                .register();
            st.bound.insert(id, (Box::new(client), Box::new(listener)));
        }
        ObjectType::Port => {
            let Some(node) = number("node.id") else { return };
            if props.get("port.monitor") != Some("true") {
                let output = props.get("port.direction") == Some("out");
                let channel = props.get("audio.channel").unwrap_or_default().into();
                st.graph.ports.insert(id, Port { node, output, channel });
            }
        }
        ObjectType::Link => {
            let (Some(from), Some(to)) = (number("link.output.node"), number("link.input.node")) else { return };
            st.graph.links.insert(id, (from, to));
        }
        _ => return,
    }
    st.changed = true;
}

fn owned(props: &spa::utils::dict::DictRef) -> Props {
    props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn capture_props(name: &str) -> pw::properties::PropertiesBox {
    pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::APP_NAME => routing::OWN_APP,
        *pw::keys::NODE_NAME => name,
    }
}

type Stream<'c> = (pw::stream::StreamBox<'c>, pw::stream::StreamListener<mpsc::Sender<Piece>>);

/// A capture stream of `track`, in the layout `channels`, sending what it gets as stereo pieces. Mic has
/// PipeWire connect it; a tap waits for links.
fn stream<'c>(
    core: &'c pw::core::Core,
    track: Track,
    props: pw::properties::PropertiesBox,
    channels: &[&str],
    send: mpsc::Sender<Piece>,
) -> Result<Stream<'c>> {
    let stream = pw::stream::StreamBox::new(core, routing::OWN_APP, props)?;
    let count = channels.len();
    let listener = stream
        .add_local_listener_with_user_data(send)
        .process(move |stream, send| {
            // every queued buffer: taking one per call would leave a backlog that ends in lost cycles
            loop {
                // SAFETY: the buffer is read here and queued back before the next one is taken
                let raw = unsafe { stream.dequeue_raw_buffer() };
                if raw.is_null() {
                    break;
                }
                // SAFETY: a dequeued buffer of this stream, mapped (`MAP_BUFFERS`)
                if let Some((cycle_us, mut samples)) = unsafe { read(raw) } {
                    let duration = (samples.len() / count) as i64 * 1_000_000 / i64::from(SAMPLE_RATE);
                    if count == routing::TAP_CHANNELS.len() {
                        samples = routing::downmix(&samples);
                    }
                    let _ = send.send(Piece { track, at_us: cycle_us - duration, samples });
                }
                // SAFETY: dequeued above, and nothing of it is kept
                unsafe { stream.queue_raw_buffer(raw) };
            }
        })
        .register()?;

    let mut format = spa::param::audio::AudioInfoRaw::new();
    format.set_format(spa::param::audio::AudioFormat::F32LE);
    format.set_rate(SAMPLE_RATE);
    format.set_channels(count as u32);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    for (slot, channel) in position.iter_mut().zip(channels) {
        *slot = channel_id(channel);
    }
    format.set_position(position);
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
    // on PipeWire's data thread (realtime where the system grants it): what the main loop or a busy PC holds
    // up must not cost sound
    let mut flags = pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS;
    if track == Track::Mic {
        flags |= pw::stream::StreamFlags::AUTOCONNECT;
    }
    stream.connect(spa::utils::Direction::Input, None, flags, &mut params)?;
    Ok((stream, listener))
}

/// A captured buffer's samples, and the time of the graph cycle that brought them (`CLOCK_MONOTONIC`
/// microseconds), which stays right however late the buffer is taken.
///
/// # Safety
/// `raw` is a dequeued, mapped buffer of a stream.
unsafe fn read(raw: *mut pw::sys::pw_buffer) -> Option<(i64, Vec<f32>)> {
    // SAFETY: a valid buffer with at least the data its count says
    let (time, data) = unsafe {
        let buffer = (*raw).buffer;
        if buffer.is_null() || (*buffer).n_datas == 0 {
            return None;
        }
        ((*raw).time, &*(*buffer).datas)
    };
    if data.data.is_null() || data.chunk.is_null() {
        return None;
    }
    // SAFETY: the chunk and the mapped memory of this data
    let bytes = unsafe {
        let (offset, size) = ((*data.chunk).offset as usize, (*data.chunk).size as usize);
        std::slice::from_raw_parts(data.data.cast::<u8>(), data.maxsize as usize).get(offset..offset + size)?
    };
    let samples: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    (!samples.is_empty()).then_some(((time / 1000) as i64, samples))
}

fn channel_id(name: &str) -> u32 {
    use spa::sys::*;
    match name {
        "FL" => SPA_AUDIO_CHANNEL_FL,
        "FR" => SPA_AUDIO_CHANNEL_FR,
        "FC" => SPA_AUDIO_CHANNEL_FC,
        "LFE" => SPA_AUDIO_CHANNEL_LFE,
        "RL" => SPA_AUDIO_CHANNEL_RL,
        "RR" => SPA_AUDIO_CHANNEL_RR,
        "SL" => SPA_AUDIO_CHANNEL_SL,
        "SR" => SPA_AUDIO_CHANNEL_SR,
        _ => SPA_AUDIO_CHANNEL_UNKNOWN,
    }
}
