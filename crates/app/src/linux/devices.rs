//! The microphones and the programs playing sound now, asked of PipeWire.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use pipewire as pw;
use pw::proxy::{Listener, ProxyT};
use pw::types::ObjectType;

use crate::devices::{Devices, Mic};

type Props = HashMap<String, String>;
/// A bound object and its listener.
type Bound = (Box<dyn ProxyT>, Box<dyn Listener>);

fn props(dict: Option<&pw::spa::utils::dict::DictRef>) -> Props {
    dict.map(|d| d.iter().map(|(k, v)| (k.into(), v.into())).collect()).unwrap_or_default()
}

/// What PipeWire knows of the sound nodes and the programs they belong to, by object id.
#[derive(Default)]
struct Graph {
    nodes: BTreeMap<u32, Props>,
    clients: BTreeMap<u32, Props>,
}

impl Graph {
    fn devices(&self) -> Devices {
        let class = |p: &Props| p.get("media.class").cloned().unwrap_or_default();
        let mut mics: Vec<Mic> = self
            .nodes
            .values()
            .filter(|p| class(p).starts_with("Audio/Source"))
            .filter_map(|p| {
                let name = p.get("node.name")?.clone();
                let label = p.get("node.description").unwrap_or(&name).clone();
                Some(Mic { name, label })
            })
            .collect();
        mics.sort_by(|a, b| a.label.cmp(&b.label));
        let mut apps: Vec<String> = self
            .nodes
            .values()
            .filter(|p| class(p) == "Stream/Output/Audio")
            .filter_map(|node| {
                let client = node.get("client.id").and_then(|id| id.parse().ok()).and_then(|id| self.clients.get(&id));
                program(node, client)
            })
            .collect();
        apps.sort_by_key(|a| a.to_lowercase());
        apps.dedup();
        Devices { mics, apps }
    }
}

/// The name a person knows a playing program by, which is also what the Voice Track matches.
fn program(node: &Props, client: Option<&Props>) -> Option<String> {
    let of = |props: Option<&Props>, key: &str| props.and_then(|p| p.get(key)).filter(|v| !v.is_empty()).cloned();
    of(Some(node), "application.name")
        .or_else(|| of(client, "application.name"))
        .or_else(|| of(client, "application.process.binary"))
        .or_else(|| of(Some(node), "node.name"))
}

pub fn list() -> Result<Devices> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None).context("connecting to PipeWire")?;
    let registry = core.get_registry_rc()?;

    let graph = Rc::new(RefCell::new(Graph::default()));
    // the bound objects, kept while their information arrives
    let bound: Rc<RefCell<Vec<Bound>>> = Rc::default();
    let _globals = registry
        .add_listener_local()
        .global({
            let (graph, bound, registry) = (graph.clone(), bound.clone(), registry.clone());
            move |global| {
                let id = global.id;
                let known = props(global.props.as_ref().map(AsRef::as_ref));
                match global.type_ {
                    ObjectType::Node => {
                        let class = known.get("media.class").map(String::as_str).unwrap_or_default();
                        if !class.starts_with("Audio/Source") && class != "Stream/Output/Audio" {
                            return;
                        }
                        graph.borrow_mut().nodes.insert(id, known);
                        let Ok(node) = registry.bind::<pw::node::Node, _>(global) else { return };
                        let graph = graph.clone();
                        let listener = node
                            .add_listener_local()
                            .info(move |info| {
                                let more = props(info.props());
                                graph.borrow_mut().nodes.entry(id).or_default().extend(more);
                            })
                            .register();
                        bound.borrow_mut().push((Box::new(node), Box::new(listener)));
                    }
                    ObjectType::Client => {
                        graph.borrow_mut().clients.insert(id, known);
                        let Ok(client) = registry.bind::<pw::client::Client, _>(global) else { return };
                        let graph = graph.clone();
                        let listener = client
                            .add_listener_local()
                            .info(move |info| {
                                let more = props(info.props());
                                graph.borrow_mut().clients.entry(id).or_default().extend(more);
                            })
                            .register();
                        bound.borrow_mut().push((Box::new(client), Box::new(listener)));
                    }
                    _ => {}
                }
            }
        })
        .register();

    // the first round trip brings the objects, the second what was asked of each
    let rounds = Rc::new(Cell::new(0));
    let pending = Rc::new(Cell::new(core.sync(0)?.seq()));
    let _done = core
        .add_listener_local()
        .done({
            let (mainloop, core, pending) = (mainloop.clone(), core.clone(), pending.clone());
            move |_, seq| {
                if seq.seq() != pending.get() {
                    return;
                }
                rounds.set(rounds.get() + 1);
                match core.sync(0) {
                    Ok(next) if rounds.get() < 2 => pending.set(next.seq()),
                    _ => mainloop.quit(),
                }
            }
        })
        .register();
    // a PipeWire that stops answering doesn't hang the window
    let timer = mainloop.loop_().add_timer({
        let mainloop = mainloop.clone();
        move |_| mainloop.quit()
    });
    timer.update_timer(Some(Duration::from_secs(2)), None).into_result().context("arming a timer")?;
    mainloop.run();
    let devices = graph.borrow().devices();
    Ok(devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pairs: &[(&str, &str)]) -> Props {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn mics_are_the_sources_and_apps_the_playing_programs_once_each() {
        let mut g = Graph::default();
        g.nodes.insert(1, p(&[("media.class", "Audio/Source"), ("node.name", "usb"), ("node.description", "USB mic")]));
        g.nodes.insert(2, p(&[("media.class", "Audio/Source/Virtual"), ("node.name", "virt")]));
        g.nodes.insert(3, p(&[("media.class", "Audio/Sink"), ("node.name", "speakers")]));
        g.nodes.insert(4, p(&[("media.class", "Stream/Output/Audio"), ("application.name", "Discord")]));
        g.nodes.insert(5, p(&[("media.class", "Stream/Output/Audio"), ("application.name", "Discord")]));
        // a program that names itself only on its client
        g.nodes.insert(6, p(&[("media.class", "Stream/Output/Audio"), ("client.id", "9"), ("node.name", "alsa_p")]));
        g.clients.insert(9, p(&[("application.process.binary", "mumble")]));
        let devices = g.devices();
        let mic = |name: &str, label: &str| Mic { name: name.into(), label: label.into() };
        assert_eq!(devices.mics, [mic("usb", "USB mic"), mic("virt", "virt")]);
        assert_eq!(devices.apps, ["Discord", "mumble"]);
    }
}
