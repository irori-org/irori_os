//! The infrared remotes the account's hubs have learned: a TV's, a set of lights'. SwitchBot
//! sends one of a remote's buttons on request and hears nothing back, so each remote is a device
//! with buttons and no state. They take no part in polling.
//!
//! SwitchBot documents the buttons each type of remote has. It doesn't list the ones someone
//! added in its app, so those are named in the settings.

use std::collections::{BTreeMap, BTreeSet};

use irori_protocol::{ProtocolContext, ServiceError};
use irori_types::{
    ButtonCapabilities, Capabilities, DeviceDescription, EntityDescription, Name, Service,
    UniqueId, Unmodeled,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::cloud::Remote;
use crate::map::{Command, unsupported};

/// A remote as the last run described it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRemote {
    remote: Remote,
    /// The keys of its buttons, so ones no longer named can be removed.
    keys: BTreeSet<String>,
}

#[derive(Debug)]
pub struct Remotes {
    /// The buttons the settings name, by the remote's name or id.
    named: BTreeMap<String, Vec<String>>,
    known: BTreeMap<String, SavedRemote>,
}

#[derive(Debug, Clone, PartialEq)]
struct Button {
    /// The end of its unique id.
    key: String,
    name: String,
    command: Command,
}

/// The buttons SwitchBot documents for a type of remote. A remote someone taught button by
/// button has the same type with `DIY ` before it.
fn documented(remote_type: &str) -> Vec<(&'static str, &'static str)> {
    let kind = remote_type.strip_prefix("DIY ").unwrap_or(remote_type);
    if kind == "Others" {
        return vec![];
    }
    let mut buttons = vec![("turnOn", "On"), ("turnOff", "Off")];
    let volume = [("volumeAdd", "Volume up"), ("volumeSub", "Volume down")];
    match kind {
        "TV" | "IPTV/Streamer" | "IPTV" | "Streamer" | "Set Top Box" => {
            buttons.extend(volume);
            buttons.extend([("channelAdd", "Channel up"), ("channelSub", "Channel down")]);
        }
        "DVD" | "Speaker" => {
            buttons.extend([
                ("setMute", "Mute"),
                ("Play", "Play"),
                ("Pause", "Pause"),
                ("Stop", "Stop"),
                ("Previous", "Previous"),
                ("Next", "Next"),
                ("Rewind", "Rewind"),
                ("FastForward", "Fast forward"),
            ]);
            if kind == "Speaker" {
                buttons.extend(volume);
            }
        }
        "Fan" => buttons.extend([
            ("swing", "Swing"),
            ("timer", "Timer"),
            ("lowSpeed", "Low speed"),
            ("middleSpeed", "Medium speed"),
            ("highSpeed", "High speed"),
        ]),
        "Light" => buttons.extend([("brightnessUp", "Brighter"), ("brightnessDown", "Dimmer")]),
        _ => {}
    }
    buttons
}

/// A named button's key: a hash, since a name can hold anything and a key can't.
fn custom_key(name: &str) -> String {
    let hash: String = Sha256::digest(name.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("custom_{hash}")
}

impl Remotes {
    pub fn new(named: BTreeMap<String, Vec<String>>) -> Self {
        Self {
            named,
            known: BTreeMap::new(),
        }
    }

    pub fn has(&self, id: &str) -> bool {
        self.known.contains_key(id)
    }

    pub fn saved(&self) -> Vec<&SavedRemote> {
        self.known.values().collect()
    }

    fn buttons(&self, remote: &Remote) -> Vec<Button> {
        let documented = documented(&remote.remote_type)
            .into_iter()
            .map(|(command, name)| Button {
                key: command.to_owned(),
                name: name.to_owned(),
                command: Command::plain(command),
            });
        let named = self
            .named
            .iter()
            .filter(|(of, _)| {
                **of == remote.id || of.to_lowercase() == remote.name.trim().to_lowercase()
            })
            .flat_map(|(_, names)| names)
            .map(|name| Button {
                key: custom_key(name),
                name: name.clone(),
                command: Command::custom(name),
            });
        documented.chain(named).collect()
    }

    /// Describes the remotes the last run knew, before SwitchBot has answered anything.
    pub async fn restore(&mut self, ctx: &ProtocolContext, saved: Vec<SavedRemote>) {
        for SavedRemote { remote, keys } in saved {
            self.describe(ctx, remote, keys).await;
        }
    }

    /// Takes in the account's remotes: describes what's new or changed and removes what's gone.
    /// Answers with the ones that have no button to show.
    pub async fn adopt(
        &mut self,
        ctx: &ProtocolContext,
        list: Vec<Remote>,
        hubs: &BTreeSet<String>,
    ) -> Vec<Unmodeled> {
        let listed: BTreeSet<&str> = list.iter().map(|remote| remote.id.as_str()).collect();
        let gone: Vec<String> = self
            .known
            .keys()
            .filter(|id| !listed.contains(id.as_str()))
            .cloned()
            .collect();
        for id in gone {
            self.remove(ctx, &id).await;
        }
        let mut unmodeled = Vec::new();
        for mut remote in list {
            remote.hub = remote.hub.filter(|hub| hubs.contains(hub));
            if self.buttons(&remote).is_empty() {
                unmodeled.push(Unmodeled {
                    device_unique_id: None,
                    platform: crate::platform("infrared remote"),
                    name: Name::try_from(remote.name.as_str()).ok(),
                    reason: Some(
                        "SwitchBot does not list this remote's buttons. Enter their names in the extension's settings, under \"Infrared remote buttons\""
                            .into(),
                    ),
                });
                self.remove(ctx, &remote.id).await;
                continue;
            }
            match self.known.get(&remote.id) {
                Some(known) if known.remote == remote => {}
                known => {
                    let keys = known.map(|known| known.keys.clone()).unwrap_or_default();
                    self.describe(ctx, remote, keys).await;
                }
            }
        }
        unmodeled
    }

    async fn remove(&mut self, ctx: &ProtocolContext, id: &str) {
        if self.known.remove(id).is_some()
            && let Ok(id) = UniqueId::try_from(id)
        {
            let _ = ctx.remove_device(id).await;
        }
    }

    /// Describes a remote and its buttons, and removes the buttons in `before` it no longer has.
    async fn describe(&mut self, ctx: &ProtocolContext, remote: Remote, before: BTreeSet<String>) {
        let Ok(id) = UniqueId::try_from(remote.id.as_str()) else {
            return;
        };
        let Ok(name) = Name::try_from(remote.name.as_str())
            .or_else(|_| Name::try_from(remote.remote_type.as_str()))
        else {
            return;
        };
        let device = DeviceDescription {
            unique_id: id.clone(),
            name,
            manufacturer: Some("SwitchBot".into()),
            model: Some(format!("Infrared remote ({})", remote.remote_type)),
            sw_version: None,
            hw_version: None,
            serial_number: None,
            suggested_area: None,
            via_device_unique_id: remote
                .hub
                .as_deref()
                .and_then(|hub| UniqueId::try_from(hub).ok()),
            connections: Vec::new(),
        };
        if ctx.describe_device(device).await.is_err() {
            tracing::warn!("a SwitchBot infrared remote could not be added");
            return;
        }
        let mut keys = BTreeSet::new();
        for button in self.buttons(&remote) {
            let Ok(unique_id) = crate::entity_id(&remote.id, &button.key) else {
                continue;
            };
            let description = EntityDescription {
                room_of: None,
                table: None,
                description: None,
                unique_id,
                name: Name::try_from(button.name.as_str()).ok(),
                device_unique_id: Some(id.clone()),
                suggested_object_id: None,
                capabilities: Capabilities::Button(ButtonCapabilities::default()),
                entity_category: None,
            };
            if ctx.describe_entity(description).await.is_err() {
                tracing::warn!("a button of a SwitchBot infrared remote could not be added");
            }
            keys.insert(button.key);
        }
        for stale in before.difference(&keys) {
            if let Ok(id) = crate::entity_id(&remote.id, stale) {
                let _ = ctx.remove_entity(id).await;
            }
        }
        self.known
            .insert(remote.id.clone(), SavedRemote { remote, keys });
    }

    /// The remote's id and what to send for a press of the button `unique_id`.
    pub fn command(
        &self,
        unique_id: &str,
        service: &Service,
    ) -> Result<(String, Command), ServiceError> {
        let (id, key) = unique_id.rsplit_once(':').ok_or_else(unsupported)?;
        let known = self.known.get(id).ok_or_else(unsupported)?;
        if !matches!(service, Service::ButtonPress) {
            return Err(unsupported());
        }
        self.buttons(&known.remote)
            .into_iter()
            .find(|button| button.key == key)
            .map(|button| (id.to_owned(), button.command))
            .ok_or_else(unsupported)
    }

    /// The hub `hub` went offline or came back, and its remotes with it.
    pub async fn hub(&self, ctx: &ProtocolContext, hub: &str, available: bool) {
        for (id, known) in &self.known {
            if known.remote.hub.as_deref() == Some(hub) {
                crate::set_available(ctx, id, available).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_type_of_remote_has_its_documented_buttons() {
        let commands = |kind| -> Vec<&str> { documented(kind).iter().map(|(c, _)| *c).collect() };
        assert_eq!(
            commands("TV"),
            [
                "turnOn",
                "turnOff",
                "volumeAdd",
                "volumeSub",
                "channelAdd",
                "channelSub"
            ]
        );
        assert_eq!(commands("DIY Light"), commands("Light"));
        assert!(commands("Light").contains(&"brightnessUp"));
        assert_eq!(commands("Air Conditioner"), ["turnOn", "turnOff"]);
        assert!(commands("Others").is_empty());
    }

    /// Named buttons find their remote by its name in any case, or by its id, and are sent the way
    /// SwitchBot wants them.
    #[test]
    fn a_named_button_is_sent_by_its_name() {
        let remotes = Remotes::new(BTreeMap::from([
            ("lights".to_owned(), vec!["Warm: 1".to_owned()]),
            ("02-1".to_owned(), vec!["ボタン".to_owned()]),
        ]));
        let buttons = remotes.buttons(&Remote {
            id: "02-1".into(),
            name: "Lights".into(),
            remote_type: "Others".into(),
            hub: None,
        });
        assert_eq!(buttons.len(), 2);
        for button in buttons {
            assert!(!button.key.contains(':'), "{}", button.key);
            assert!(button.command.custom);
            assert_eq!(button.command.command, button.name);
        }
    }
}
