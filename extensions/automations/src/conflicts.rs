//! Warning about a flow that acts on a device one of Home Assistant's automations also acts on
//! (issue #224): both run, so one can undo what the other does.
//!
//! The Home Assistant extension says what each automation that is on acts on
//! (`automations.acting`, only reads). The answer is kept and asked for again when the page asks
//! about flows and it is older than [`FRESH`], so nothing is read while nobody looks. The home
//! without the Home Assistant extension is never asked, and never warned.
//!
//! Only a warning: the flow runs as it did, nothing in Home Assistant is switched off, and what
//! the checks find ([`Service::problems`]) is unchanged, so neither arming a flow nor the
//! assistant's suggestions depend on Home Assistant.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use irori_flow_types::api::{Problem, Severity};
use irori_flow_types::{Flow, Node};
use irori_protocol::engine::EntityCopy;
use irori_types::{DeviceId, EntityId, ExtensionId};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::Service;
use crate::home_assistant::Fetched;

/// The extension that says what Home Assistant's automations act on.
const BRIDGE: &str = "homeassistant";

/// How old the answer may be before the page's next question asks for it again.
pub const FRESH: Duration = Duration::from_secs(60);

/// How many automations one warning names; the rest are counted.
const NAMED: usize = 5;

/// One of Home Assistant's automations that is on, and what it acts on.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Acting {
    pub entity_id: String,
    pub name: String,
    /// The entities, by the Home Assistant extension's `unique_id`s.
    pub acts_on: Vec<String>,
}

/// What was last read of them.
#[derive(Debug, Default)]
pub struct Automations {
    acting: Vec<Acting>,
    /// The device each of the Home Assistant extension's entities is a second way to, by its
    /// `unique_id`: one that an extension of Irori's own reaches too, or was handed over to.
    copies: BTreeMap<String, DeviceId>,
    /// When it was last asked for.
    asked: Option<Instant>,
    reading: bool,
    /// Counts what Irori switched off or on there, so an answer read before is not kept.
    changes: u64,
}

impl Automations {
    /// Irori switched `entity_id` off in Home Assistant: it acts on nothing any more.
    pub fn switched_off(&mut self, entity_id: &str) {
        self.acting.retain(|one| one.entity_id != entity_id);
        self.changed();
    }

    /// Irori switched one back on: it is read again when the page next asks.
    pub fn changed(&mut self) {
        self.changes += 1;
        self.asked = None;
    }

    /// The Home Assistant extension is gone.
    pub fn forget(&mut self) {
        self.acting.clear();
        self.changed();
    }

    /// Which devices are copies, as the core says with the registry.
    pub fn copied(&mut self, copies: Vec<EntityCopy>) {
        self.copies = copies
            .into_iter()
            .filter(|copy| copy.protocol.as_str() == BRIDGE)
            .map(|copy| (copy.unique_id.to_string(), copy.device_id))
            .collect();
    }
}

/// Asks what Home Assistant's automations act on, beside the service's loop, unless it is known,
/// being asked, or the Home Assistant extension isn't here.
pub fn refresh(service: &mut Service) {
    let known = &mut service.automations_there;
    if !service.home_assistant_here
        || known.reading
        || known.asked.is_some_and(|at| at.elapsed() < FRESH)
    {
        return;
    }
    known.reading = true;
    known.asked = Some(Instant::now());
    let changes = known.changes;
    let client = service.client.clone();
    let fetched = service.fetched_tx.clone();
    tokio::spawn(async move {
        let bridge = ExtensionId::try_from(BRIDGE).expect("a valid id");
        let acting = client
            .ask_extension(bridge, "automations.acting", json!({}))
            .await
            .map_err(|why| why.to_string());
        // Read again too: a copy left out of the home changes nothing in the registry, so nobody
        // says when its entities arrive.
        let copies = match &acting {
            Ok(_) => client.get_registry().await.ok().map(|home| home.copies),
            Err(_) => None,
        };
        let _ = fetched.send(Fetched::Acting {
            acting,
            copies,
            changes,
        });
    });
}

/// The answer to [`refresh`].
pub fn learned(
    service: &mut Service,
    acting: Result<Value, String>,
    copies: Option<Vec<EntityCopy>>,
    changes: u64,
) {
    let known = &mut service.automations_there;
    known.reading = false;
    if let Some(copies) = copies {
        known.copied(copies);
    }
    match acting {
        // Irori switched one off or on meanwhile: the answer may be from before.
        Ok(_) if known.changes != changes => known.asked = None,
        Ok(answer) => {
            known.acting = answer["automations"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|one| Acting::deserialize(one).ok())
                .collect();
        }
        // Home Assistant is away, or its extension is older than the question: what was known
        // stays, and it is asked again later.
        Err(why) => tracing::debug!(%why, "could not read what Home Assistant's automations do"),
    }
}

/// What each device and entity of the home is acted on by, over there.
#[derive(Debug, Default)]
pub struct Index<'a> {
    entities: BTreeMap<&'a EntityId, BTreeSet<&'a str>>,
    /// Each with the entity acted on, when it is in the home.
    devices: BTreeMap<&'a DeviceId, Vec<(&'a Acting, Option<&'a EntityId>)>>,
    acting: BTreeMap<&'a str, &'a Acting>,
}

impl<'a> Index<'a> {
    pub fn of(service: &'a Service) -> Self {
        let known = &service.automations_there;
        let mut index = Self::default();
        if known.acting.is_empty() {
            return index;
        }
        let bridged: BTreeMap<&str, _> = service
            .registry
            .entities
            .values()
            .filter(|entity| entity.protocol.as_str() == BRIDGE)
            .map(|entity| (entity.unique_id.as_str(), entity))
            .collect();
        for one in &known.acting {
            index.acting.insert(&one.entity_id, one);
            for unique in &one.acts_on {
                if let Some(entity) = bridged.get(unique.as_str()) {
                    index
                        .entities
                        .entry(&entity.id)
                        .or_default()
                        .insert(&one.entity_id);
                    if let Some(device) = &entity.device_id {
                        index
                            .devices
                            .entry(device)
                            .or_default()
                            .push((one, Some(&entity.id)));
                    }
                }
                if let Some(device) = known.copies.get(unique) {
                    index.devices.entry(device).or_default().push((one, None));
                }
            }
        }
        index
    }

    /// The automations that act on what `flow` acts on, by the step that does: those on the very
    /// entity, and those on another part of its device, each with that part when it is known.
    ///
    /// Not the flow's own twin, which turning the flow on switches off. And none for a flow
    /// brought over that is off: Home Assistant runs it, and nothing here acts yet.
    fn conflicts(&self, service: &'a Service, flow: &'a Flow) -> Vec<Conflict<'a>> {
        if self.acting.is_empty() || (flow.home_assistant.is_some() && !flow.enabled) {
            return Vec::new();
        }
        let twin = flow
            .home_assistant
            .as_ref()
            .map(|twin| twin.entity_id.as_str());
        let mut out = Vec::new();
        for (node, step) in &flow.nodes {
            let Node::Call { entity, .. } = step else {
                continue;
            };
            let mut found: BTreeMap<&str, Conflict<'a>> = BTreeMap::new();
            for id in self.entities.get(entity).into_iter().flatten() {
                found.insert(
                    id,
                    Conflict {
                        node,
                        entity,
                        automation: self.acting[id],
                        through: Some(entity),
                    },
                );
            }
            let device = service
                .registry
                .entities
                .get(entity)
                .and_then(|entity| entity.device_id.as_ref());
            for (automation, through) in device
                .and_then(|device| self.devices.get(device))
                .into_iter()
                .flatten()
            {
                found
                    .entry(automation.entity_id.as_str())
                    .or_insert(Conflict {
                        node,
                        entity,
                        automation,
                        through: *through,
                    });
            }
            out.extend(
                found
                    .into_iter()
                    .filter(|(id, _)| Some(*id) != twin)
                    .map(|(_, conflict)| conflict),
            );
        }
        out
    }

    /// The names of the automations that act on what `flow` acts on, each once.
    pub fn names(&self, service: &Service, flow: &Flow) -> Vec<String> {
        let by_id: BTreeMap<&str, &str> = self
            .conflicts(service, flow)
            .into_iter()
            .map(|conflict| {
                (
                    conflict.automation.entity_id.as_str(),
                    conflict.automation.name.as_str(),
                )
            })
            .collect();
        by_id.into_values().map(str::to_owned).collect()
    }

    /// A warning at each step of `flow` that acts on what an automation acts on, naming it.
    pub fn warnings(&self, service: &Service, flow: &Flow) -> Vec<Problem> {
        type Said<'c> =
            BTreeMap<(&'c irori_flow_types::NodeId, Option<&'c EntityId>), Vec<Conflict<'c>>>;
        let mut said: Said<'_> = BTreeMap::new();
        for conflict in self.conflicts(service, flow) {
            said.entry((conflict.node, conflict.through))
                .or_default()
                .push(conflict);
        }
        said.into_iter()
            .map(|((node, through), conflicts)| {
                let entity = conflicts[0].entity;
                let names: Vec<&str> = conflicts
                    .iter()
                    .map(|conflict| conflict.automation.name.as_str())
                    .collect();
                let what = match through {
                    Some(other) if other == entity => format!("`{entity}`"),
                    Some(other) => format!("`{other}`, on the same device as `{entity}`"),
                    None => format!("the device of `{entity}`"),
                };
                Problem {
                    severity: Severity::Warning,
                    node: Some(node.clone()),
                    wire: None,
                    field: None,
                    message: format!(
                        "{} also {} {what}. Irori and Home Assistant can send it conflicting \
                         commands.",
                        named(&names),
                        if names.len() == 1 {
                            "controls"
                        } else {
                            "control"
                        },
                    ),
                }
            })
            .collect()
    }
}

/// One step of a flow and one automation that act on the same device.
#[derive(Debug, Clone, Copy)]
struct Conflict<'a> {
    node: &'a irori_flow_types::NodeId,
    entity: &'a EntityId,
    automation: &'a Acting,
    /// The entity it acts on: the step's own, or another one of the device's. `None` when Irori
    /// reaches the device another way than through Home Assistant.
    through: Option<&'a EntityId>,
}

/// `The Home Assistant automation “A”`, or `The Home Assistant automations “A”, “B” and 3 more`.
fn named(names: &[&str]) -> String {
    let quoted: Vec<String> = names
        .iter()
        .take(NAMED)
        .map(|name| format!("“{name}”"))
        .collect();
    let more = names.len().saturating_sub(NAMED);
    let list = match (quoted.as_slice(), more) {
        ([one], 0) => return format!("The Home Assistant automation {one}"),
        ([rest @ .., last], 0) => format!("{} and {last}", rest.join(", ")),
        (all, more) => format!("{} and {more} more", all.join(", ")),
    };
    format!("The Home Assistant automations {list}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_automation_is_named_up_to_a_few() {
        assert_eq!(named(&["A"]), "The Home Assistant automation “A”");
        assert_eq!(
            named(&["A", "B", "C"]),
            "The Home Assistant automations “A”, “B” and “C”"
        );
        assert_eq!(
            named(&["A", "B", "C", "D", "E", "F", "G"]),
            "The Home Assistant automations “A”, “B”, “C”, “D”, “E” and 2 more"
        );
    }
}
