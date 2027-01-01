//! Writes down what an extension tells Irori about a pretend home, for the browser demo.
//!
//! Each extension's `src/demo.rs` includes this file. It runs the extension's own code against
//! its fake device, on this machine only, and [`save`] keeps the devices, entities, states
//! and networks that come out. `demo/record.mjs` then gives them to a real Irori. Nothing here is
//! built into an extension: it is a test, and one that only runs when `DEMO_DEVICES` names a
//! folder.
//!
//! ```sh
//! DEMO_DEVICES="$PWD/demo/devices" cargo test --workspace demo_devices -- --ignored
//! ```

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use irori_protocol::host::{HostEnd, Op};
use serde_json::{Value, json};

/// How long nothing new is said before the home counts as complete.
const QUIET: Duration = Duration::from_secs(2);
const LONGEST: Duration = Duration::from_secs(20);

/// Things in the order they were first said, each as it was last said.
#[derive(Default)]
struct Said {
    order: Vec<String>,
    last: BTreeMap<String, Value>,
}

impl Said {
    /// Whether this is the first word about `id`.
    fn hear(&mut self, id: &str, value: Value) -> bool {
        let new = self.last.insert(id.to_owned(), value).is_none();
        if new {
            self.order.push(id.to_owned());
        }
        new
    }

    fn list(&self) -> Vec<&Value> {
        self.order.iter().map(|id| &self.last[id]).collect()
    }
}

/// Answers the extension as the core would until it has nothing new to say, then writes
/// `<extension>.json` into the folder `DEMO_DEVICES` names. `renamed` gives devices whose fake
/// has a name of its own a better one: the name it has, then the one to write.
pub async fn save(extension: &str, mut host: HostEnd, renamed: &[(&str, &str)]) {
    let folder = std::env::var_os("DEMO_DEVICES").expect("DEMO_DEVICES names a folder");
    let (mut devices, mut entities, mut states) =
        (Said::default(), Said::default(), Said::default());
    let mut kept: BTreeMap<String, Value> = BTreeMap::new();
    let mut networks = Vec::new();
    let started = tokio::time::Instant::now();
    let mut quiet_at = started + LONGEST;
    loop {
        let new = tokio::select! {
            () = tokio::time::sleep_until(quiet_at.min(started + LONGEST)) => break,
            () = host.reports.ready() => host.reports.drain().into_iter().fold(false, |new, report| {
                let said = json!({
                    "unique_id": report.unique_id,
                    "state": report.state,
                    "attributes": report.attributes,
                });
                states.hear(report.unique_id.as_str(), said) || new
            }),
            Some(op) = host.ops.recv() => match op {
                Op::DescribeDevice(device, reply) => {
                    let _ = reply.send(Ok(()));
                    let mut said = json!(device);
                    if let Some((_, name)) = renamed.iter().find(|(old, _)| said["name"] == *old) {
                        said["name"] = json!(name);
                    }
                    devices.hear(device.unique_id.as_str(), said)
                }
                Op::DescribeEntity(entity, reply) => {
                    let _ = reply.send(Ok(()));
                    entities.hear(entity.unique_id.as_str(), json!(entity))
                }
                Op::Load(key, reply) => {
                    let _ = reply.send(Ok(kept.get(&key).cloned()));
                    false
                }
                Op::Store(key, value, reply) => {
                    let _ = reply.send(Ok(()));
                    kept.insert(key, value.unwrap_or_default());
                    false
                }
                Op::RemoveDevice(_, reply)
                | Op::RemoveEntity(_, reply)
                | Op::SetAvailability(_, _, reply) => {
                    let _ = reply.send(Ok(()));
                    false
                }
                // The documentation's own example of a place (`docs/specs/config.md` §3.9).
                Op::Place(reply) => {
                    let place = json!({
                        "time_zone": "Europe/Brussels",
                        "location": { "latitude": 50.84671, "longitude": 4.3525 },
                    });
                    let place: irori_types::HomeSettings =
                        serde_json::from_value(place).expect("a place");
                    let _ = reply.send(Ok(place.into()));
                    false
                }
                Op::SetNetworks(mut drawn) => {
                    for node in drawn.iter_mut().flat_map(|network| &mut network.nodes) {
                        if let Some((_, name)) = renamed.iter().find(|(old, _)| node.name == *old) {
                            node.name = (*name).to_owned();
                        }
                    }
                    networks = drawn;
                    false
                }
                Op::SetHealth(_)
                | Op::SetWaiting(_)
                | Op::SetUnmodeled(_)
                | Op::SuggestLayout(_)
                | Op::SetActionOpen(_, _)
                | Op::SetAvailableActions(_)
                // Unanswered: no other extension runs here to ask.
                | Op::Ask(..) => false,
            },
        };
        if new {
            quiet_at = tokio::time::Instant::now() + QUIET;
        }
    }
    assert!(!devices.order.is_empty(), "{extension} described no device");
    assert!(!states.order.is_empty(), "{extension} reported no state");
    let mut home = json!({
        "devices": devices.list(),
        "entities": entities.list(),
        "states": states.list(),
    });
    if !networks.is_empty() {
        home["networks"] = json!(networks);
    }
    let text = serde_json::to_string_pretty(&home).expect("JSON");
    let file = Path::new(&folder).join(format!("{extension}.json"));
    std::fs::write(&file, text + "\n").expect("written");
}
