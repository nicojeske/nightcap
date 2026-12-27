//! Which output streams belong on which Track, and which ports to link for it: PipeWire's graph as plain
//! data, so this is decided without PipeWire.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::audio::{Track, is_voice_app};

/// The properties of a client or a node.
pub type Props = HashMap<String, String>;

/// Nightcap's own `application.name`, which its capture streams and its sounds carry: never recorded.
pub const OWN_APP: &str = "Nightcap";

/// The channels of a tap's input ports, the layout its stream is opened with (7.1).
pub const TAP_CHANNELS: [&str; 8] = ["FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR"];

/// What runs as part of the Game.
pub trait Processes {
    /// The names (`comm`) of the Game's processes, by pid.
    fn game(&self) -> &HashMap<u32, String>;
    /// The name of any process of this pid namespace.
    fn comm(&self, pid: u32) -> Option<String>;
}

/// The Track the output stream of `node` (its properties) and `client` (its client's) goes on; None: none,
/// it is Nightcap's own.
pub fn track_of(node: &Props, client: &Props, processes: &impl Processes, voice_apps: &[String]) -> Option<Track> {
    let get = |key: &str| client.get(key).or_else(|| node.get(key)).map(String::as_str);
    // a sound of ours may be played by another program, which names only its stream Nightcap
    if [node, client].iter().any(|p| p.get("application.name").is_some_and(|name| name == OWN_APP)) {
        return None;
    }
    let binary = get("application.process.binary");
    let pid = get("application.process.id").and_then(|p| p.parse().ok());
    if of_game(pid, binary, processes) {
        return Some(Track::Game);
    }
    let names = ["application.name", "application.process.binary", "pipewire.access.portal.app_id", "application.id"];
    let voice = is_voice_app(names.into_iter().filter_map(get), voice_apps);
    Some(if voice { Track::Voice } else { Track::Other })
}

/// The pid a client states is its own claim, and in a sandbox a pid of another namespace. It is believed if
/// it is a Game process, or a process of that name outside the Game; otherwise the program's name decides.
fn of_game(pid: Option<u32>, binary: Option<&str>, processes: &impl Processes) -> bool {
    // the kernel keeps 15 characters of a process's name
    let same = |comm: &str| binary.is_some_and(|b| b.as_bytes().iter().take(15).eq(comm.as_bytes().iter()));
    if let Some(pid) = pid {
        if processes.game().contains_key(&pid) {
            return true;
        }
        if processes.comm(pid).is_some_and(|c| same(&c)) {
            return false;
        }
    }
    processes.game().values().any(|c| same(c))
}

/// An application's output stream.
#[derive(Default)]
pub struct Output {
    /// Its node's properties, once they arrived.
    pub props: Option<Props>,
    /// It has played to a sink: the user hears it (a stream that only feeds a virtual microphone isn't
    /// recorded). Stays set while the app moves to another device.
    pub heard: bool,
    /// The Track it goes on, once decided.
    pub track: Option<Option<Track>>,
}

pub struct Port {
    pub node: u32,
    pub output: bool,
    pub channel: String,
}

/// What of PipeWire's graph matters, by global id.
#[derive(Default)]
pub struct Graph {
    pub outputs: HashMap<u32, Output>,
    pub clients: HashMap<u32, Props>,
    pub sinks: HashSet<u32>,
    pub ports: HashMap<u32, Port>,
    /// Links as (output node, input node).
    pub links: HashMap<u32, (u32, u32)>,
}

impl Graph {
    /// Takes what a stream's node says about itself. A node that was only just made may report no properties
    /// yet; those would decide nothing, so it waits for the real ones.
    pub fn set_output_props(&mut self, id: u32, props: Props) {
        if let Some(output) = self.outputs.get_mut(&id)
            && props.contains_key("media.class")
        {
            output.props = Some(props);
        }
    }

    pub fn remove(&mut self, id: u32) {
        self.outputs.remove(&id);
        self.clients.remove(&id);
        self.sinks.remove(&id);
        self.ports.remove(&id);
        self.links.remove(&id);
    }

    /// Decides the Track of every stream that has all it takes to decide.
    pub fn classify(&mut self, processes: &impl Processes, voice_apps: &[String]) {
        let heard: HashSet<u32> =
            self.links.values().filter(|(_, to)| self.sinks.contains(to)).map(|(from, _)| *from).collect();
        for (id, stream) in &mut self.outputs {
            stream.heard |= heard.contains(id);
            let Some(props) = &stream.props else { continue };
            if !stream.heard || stream.track.is_some() {
                continue;
            }
            // the other half of a loopback or filter forwards what other streams play: theirs is recorded
            if props.contains_key("node.link-group") {
                stream.track = Some(None);
                continue;
            }
            let client = props.get("client.id").and_then(|c| c.parse::<u32>().ok());
            let Some(client) = client else {
                stream.track = Some(track_of(props, &Props::new(), processes, voice_apps));
                continue;
            };
            let Some(client) = self.clients.get(&client) else { continue };
            let track = track_of(props, client, processes, voice_apps);
            let name = props.get("application.name").or_else(|| props.get("node.name"));
            let name = name.map_or("an unnamed app", String::as_str);
            match track {
                Some(track) => log::info!("{name} plays on the {track:?} Track"),
                None => log::info!("{name} is Nightcap's own: on no Track"),
            }
            stream.track = Some(track);
        }
    }

    /// The links (output port, input port) that carry every classified stream into its Track's tap node.
    pub fn wanted_links(&self, taps: &HashMap<Track, u32>) -> BTreeSet<(u32, u32)> {
        let mut inputs: HashMap<(u32, &str), u32> = HashMap::new();
        for (&id, port) in &self.ports {
            if !port.output {
                inputs.insert((port.node, port.channel.as_str()), id);
            }
        }
        let mut out = BTreeSet::new();
        for (&id, port) in &self.ports {
            let Some(Some(Some(track))) = self.outputs.get(&port.node).map(|s| s.track) else { continue };
            let Some(&tap) = taps.get(&track) else { continue };
            if !port.output {
                continue;
            }
            for target in targets(&port.channel) {
                if let Some(&input) = inputs.get(&(tap, *target)) {
                    out.insert((id, input));
                }
            }
        }
        out
    }
}

/// The tap's channels a stream's channel goes into.
fn targets(channel: &str) -> &'static [&'static str] {
    match channel {
        "MONO" => &["FL", "FR"],
        "FL" | "AUX0" => &["FL"],
        "FR" | "AUX1" => &["FR"],
        "FC" => &["FC"],
        "LFE" => &["LFE"],
        "RL" => &["RL"],
        "RR" => &["RR"],
        "SL" => &["SL"],
        "SR" => &["SR"],
        "RC" => &["RL", "RR"],
        _ => &[],
    }
}

/// A tap's 7.1 samples as stereo: the usual downmix, centre and surrounds 3 dB down, no LFE.
pub fn downmix(samples: &[f32]) -> Vec<f32> {
    const DOWN: f32 = std::f32::consts::FRAC_1_SQRT_2;
    samples
        .as_chunks::<8>()
        .0
        .iter()
        .flat_map(|&[fl, fr, fc, _, rl, rr, sl, sr]| [fl + DOWN * (fc + rl + sl), fr + DOWN * (fc + rr + sr)])
        .collect()
}

/// How long a link that went, or couldn't be made, stays unmade: one that fails every time mustn't be made
/// in a loop.
pub const RELINK_AFTER_US: i64 = 1_000_000;

/// The links to make now, of the `wanted` ones: those not `made`, unless one was `lost` a moment ago. And
/// whether any is still waiting for that moment to pass.
pub fn links_to_make(
    wanted: &BTreeSet<(u32, u32)>,
    made: impl Fn(&(u32, u32)) -> bool,
    lost: &HashMap<(u32, u32), i64>,
    now_us: i64,
) -> (Vec<(u32, u32)>, bool) {
    let missing = wanted.iter().copied().filter(|link| !made(link));
    let (waiting, make): (Vec<_>, Vec<_>) =
        missing.partition(|link| lost.get(link).is_some_and(|&at| now_us - at < RELINK_AFTER_US));
    (make, !waiting.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        game: HashMap<u32, String>,
        others: HashMap<u32, String>,
    }

    impl Processes for Fake {
        fn game(&self) -> &HashMap<u32, String> {
            &self.game
        }
        fn comm(&self, pid: u32) -> Option<String> {
            self.game.get(&pid).or_else(|| self.others.get(&pid)).cloned()
        }
    }

    fn processes() -> Fake {
        Fake {
            game: HashMap::from([(100, "reaper".into()), (101, "Cyberpunk2077.e".into())]),
            others: HashMap::from([(200, "firefox".into()), (300, "wine64-preloade".into())]),
        }
    }

    fn props(pairs: &[(&str, &str)]) -> Props {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn apps() -> Vec<String> {
        vec!["Discord".into()]
    }

    fn track(client: &[(&str, &str)]) -> Option<Track> {
        track_of(&Props::new(), &props(client), &processes(), &apps())
    }

    #[test]
    fn a_sound_of_nightcaps_played_by_another_program_is_on_no_track() {
        let node = props(&[("application.name", OWN_APP)]);
        let client = props(&[("application.name", "pw-play")]);
        assert_eq!(track_of(&node, &client, &processes(), &apps()), None);
    }

    #[test]
    fn the_games_processes_are_the_game_track() {
        let by_pid = [("application.process.id", "101"), ("application.process.binary", "wine64-preloader")];
        assert_eq!(track(&by_pid), Some(Track::Game));
        // in a sandbox the pid is another namespace's: the program's name decides
        let sandboxed = [("application.process.id", "7"), ("application.process.binary", "Cyberpunk2077.exe")];
        assert_eq!(track(&sandboxed), Some(Track::Game));
    }

    #[test]
    fn a_host_process_named_like_a_game_process_is_not_the_game() {
        let mut p = processes();
        p.game.insert(102, "wine64-preloade".into());
        let outside = props(&[("application.process.id", "300"), ("application.process.binary", "wine64-preloader")]);
        assert_eq!(track_of(&Props::new(), &outside, &p, &apps()), Some(Track::Other));
    }

    #[test]
    fn voice_apps_and_everything_else() {
        let discord = [("application.name", "WEBRTC VoiceEngine"), ("application.process.binary", "Discord")];
        assert_eq!(track(&discord), Some(Track::Voice));
        assert_eq!(track(&[("pipewire.access.portal.app_id", "com.discordapp.Discord")]), Some(Track::Voice));
        let browser = [("application.process.id", "200"), ("application.process.binary", "firefox")];
        assert_eq!(track(&browser), Some(Track::Other));
        assert_eq!(track(&[]), Some(Track::Other));
        assert_eq!(track(&[("application.name", "Nightcap")]), None);
    }

    const SINK: u32 = 1;
    const CLIENT: u32 = 2;
    const STREAM: u32 = 3;
    const TAP_OTHER: u32 = 4;

    /// A stereo stream of an unknown client, playing to the sink, and the Other tap's ports.
    fn graph() -> Graph {
        let mut g = Graph::default();
        g.sinks.insert(SINK);
        g.clients.insert(CLIENT, props(&[("application.process.binary", "mpv")]));
        g.outputs.insert(STREAM, Output::default());
        g.set_output_props(STREAM, props(&[("media.class", "Stream/Output/Audio"), ("client.id", "2")]));
        for (id, node, output, channel) in [
            (10, STREAM, true, "FL"),
            (11, STREAM, true, "FR"),
            (20, TAP_OTHER, false, "FL"),
            (21, TAP_OTHER, false, "FR"),
        ] {
            g.ports.insert(id, Port { node, output, channel: channel.into() });
        }
        g.links.insert(30, (STREAM, SINK));
        g
    }

    fn taps() -> HashMap<Track, u32> {
        HashMap::from([(Track::Other, TAP_OTHER)])
    }

    fn links(g: &mut Graph) -> Vec<(u32, u32)> {
        g.classify(&processes(), &apps());
        g.wanted_links(&taps()).into_iter().collect()
    }

    #[test]
    fn a_streams_ports_are_linked_to_its_tracks_tap_channel_by_channel() {
        assert_eq!(links(&mut graph()), [(10, 20), (11, 21)]);
    }

    #[test]
    fn a_mono_stream_goes_into_both_sides() {
        let mut g = graph();
        g.ports.remove(&11);
        g.ports.get_mut(&10).unwrap().channel = "MONO".into();
        assert_eq!(links(&mut g), [(10, 20), (10, 21)]);
    }

    #[test]
    fn only_what_the_user_hears_is_taken() {
        let mut g = graph();
        // feeding a virtual microphone, not a sink
        g.links.insert(30, (STREAM, 99));
        assert_eq!(links(&mut g), []);
    }

    #[test]
    fn a_stream_stays_taken_while_its_app_moves_to_another_device() {
        let mut g = graph();
        links(&mut g);
        g.remove(30);
        assert_eq!(links(&mut g), [(10, 20), (11, 21)]);
    }

    #[test]
    fn a_stream_waits_for_its_clients_properties() {
        let mut g = graph();
        let client = g.clients.remove(&CLIENT).unwrap();
        assert_eq!(links(&mut g), []);
        g.clients.insert(CLIENT, client);
        assert_eq!(links(&mut g), [(10, 20), (11, 21)]);
    }

    #[test]
    fn a_stream_waits_for_its_own_properties() {
        let mut g = graph();
        g.outputs.insert(STREAM, Output::default());
        // a node just made reports none yet
        g.set_output_props(STREAM, Props::new());
        assert_eq!(links(&mut g), []);
        g.set_output_props(STREAM, props(&[("media.class", "Stream/Output/Audio"), ("client.id", "2")]));
        assert_eq!(links(&mut g), [(10, 20), (11, 21)]);
    }

    #[test]
    fn a_loopbacks_forwarding_stream_is_not_taken_again() {
        let mut g = graph();
        g.outputs.get_mut(&STREAM).unwrap().props.as_mut().unwrap().insert("node.link-group".into(), "lb".into());
        assert_eq!(links(&mut g), []);
    }

    #[test]
    fn surround_is_downmixed_to_stereo() {
        // FL FR FC LFE RL RR SL SR
        let out = downmix(&[0.1, 0.2, 0.1, 0.9, 0.0, 0.0, 0.0, 0.1]);
        let down = std::f32::consts::FRAC_1_SQRT_2;
        assert!((out[0] - (0.1 + down * 0.1)).abs() < 1e-6);
        assert!((out[1] - (0.2 + down * 0.2)).abs() < 1e-6);
    }

    #[test]
    fn a_link_that_went_is_made_again_after_a_moment() {
        let wanted: BTreeSet<_> = [(1, 2), (3, 4), (5, 6)].into();
        let lost = HashMap::from([((3, 4), 10_000_000)]);
        let made = |link: &(u32, u32)| *link == (1, 2);
        assert_eq!(links_to_make(&wanted, made, &lost, 10_500_000), (vec![(5, 6)], true));
        assert_eq!(links_to_make(&wanted, made, &lost, 11_000_000), (vec![(3, 4), (5, 6)], false));
    }
}
