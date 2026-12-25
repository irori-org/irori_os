//! What the home keeps of itself across a restart (issue #92).
//!
//! Without this, a device was only in the home once its extension described it again after
//! Irori started: until then flows naming it were unarmed, pages didn't list it, and a device
//! that was offline didn't come back at all. So every device and entity in the home is kept as
//! its protocol last described it, and put back at the next start, unavailable, with the value
//! it last had, before any extension runs. When its extension describes it again it is
//! available again, exactly as after an extension restarts today.
//!
//! Kept among the system extension's stored values (the `extension_kv` table, which needs no
//! change to the database), one value per device and per entity, under Irori's id:
//! `home.device/<device id>` and `home.entity/<entity id>`. A device or entity that leaves the
//! home leaves this too: its protocol removed it, a person removed it, or its extension was
//! uninstalled.
//!
//! What its extension stops mentioning without removing doesn't stay for ever: one nobody has
//! heard of for [`FORGOTTEN_AFTER`] (not described, no state reported) isn't put back at the
//! next start, and what was kept for it is dropped. Only that: its names and room stay in the
//! settings files, and its history ages out as any other. An extension that is turned off is
//! the exception: its devices wait for it however long it is off.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use irori_types::{
    Availability, DeviceDescription, DeviceId, EntityDescription, EntityId, EntityState,
    ProtocolId, Timestamp,
};
use serde::{Deserialize, Serialize};

use super::{Home, Stamp, device_id_for, fits, system_context};
use crate::Event;

/// What every kept value's key starts with.
pub(crate) const PREFIX: &str = "home.";
/// Where a kept device is, among the system extension's stored values.
pub(crate) const DEVICE_PREFIX: &str = "home.device/";
/// Where a kept entity is.
pub(crate) const ENTITY_PREFIX: &str = "home.entity/";

/// How long something nobody hears of is kept: past this, the next start leaves it out.
pub const FORGOTTEN_AFTER: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How often hearing from something that hasn't changed is written down. Often enough for
/// [`FORGOTTEN_AFTER`], rarely enough that a sensor reporting every second costs nothing.
const HEARD_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// One kept value, by what it's about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Record {
    Device(DeviceId),
    Entity(EntityId),
}

impl Record {
    fn key(&self) -> String {
        match self {
            Self::Device(id) => format!("{DEVICE_PREFIX}{id}"),
            Self::Entity(id) => format!("{ENTITY_PREFIX}{id}"),
        }
    }
}

/// A device as kept.
#[derive(Debug, Serialize, Deserialize)]
struct KeptDevice {
    protocol: ProtocolId,
    description: DeviceDescription,
    /// The last time its protocol described it or reported for one of its entities, to within
    /// [`HEARD_EVERY`].
    heard: Timestamp,
}

/// An entity as kept.
#[derive(Debug, Serialize, Deserialize)]
struct KeptEntity {
    protocol: ProtocolId,
    description: EntityDescription,
    heard: Timestamp,
}

/// What has changed since the home was last kept.
#[derive(Debug, Default)]
pub(crate) struct Known {
    changed: BTreeSet<Record>,
    /// When each kept value says it was last heard from.
    heard: HashMap<Record, Timestamp>,
    /// Protocols whose devices aren't kept: the ones built into Irori, which describe
    /// everything the moment it starts.
    not_kept: BTreeSet<ProtocolId>,
}

impl Known {
    /// This is to be kept again (or dropped, if it has left the home).
    pub(crate) fn changed(&mut self, record: Record) {
        self.changed.insert(record);
    }

    /// Its protocol has just spoken of it: written down when what's kept says otherwise by more
    /// than [`HEARD_EVERY`].
    pub(crate) fn heard(&mut self, record: Record, now: Timestamp) {
        let stale = self
            .heard
            .get(&record)
            .is_none_or(|heard| older_than(*heard, now, HEARD_EVERY));
        if stale {
            self.changed.insert(record);
        }
    }
}

/// Whether `then` is more than `age` before `now`.
fn older_than(then: Timestamp, now: Timestamp, age: Duration) -> bool {
    let age = jiff::SignedDuration::try_from(age).unwrap_or(jiff::SignedDuration::MAX);
    now.as_jiff().duration_since(then.as_jiff()) > age
}

/// What a start does with what was kept.
#[derive(Debug, Default)]
pub(crate) struct Restored {
    pub events: Vec<Event>,
    /// Kept values to drop: forgotten, or no longer anything the home can put back.
    pub dropped: Vec<String>,
    pub devices: usize,
    pub entities: usize,
}

impl Home {
    /// A protocol has just described one of its devices.
    pub(crate) fn heard_device(
        &mut self,
        protocol: &ProtocolId,
        unique_id: &irori_types::UniqueId,
        now: Timestamp,
    ) {
        let id = device_id_for(protocol, unique_id);
        if self.devices.contains_key(&id) {
            self.known.heard(Record::Device(id), now);
        }
    }

    /// What to keep or drop since the last time this was asked, as stored-value keys and
    /// values (`None`: drop it).
    pub(crate) fn known_to_store(
        &mut self,
        now: Timestamp,
    ) -> Vec<(String, Option<serde_json::Value>)> {
        let changed = std::mem::take(&mut self.known.changed);
        let mut out = Vec::with_capacity(changed.len());
        for record in changed {
            let value = match &record {
                Record::Device(id) => self
                    .devices
                    .get(id)
                    .zip(self.device_descriptions.get(id))
                    .filter(|(device, _)| !self.known.not_kept.contains(&device.protocol))
                    .and_then(|(device, description)| {
                        serde_json::to_value(KeptDevice {
                            protocol: device.protocol.clone(),
                            description: description.clone(),
                            heard: now,
                        })
                        .ok()
                    }),
                Record::Entity(id) => self
                    .entities
                    .get(id)
                    .zip(self.entity_descriptions.get(id))
                    .filter(|(entity, _)| !self.known.not_kept.contains(&entity.protocol))
                    .and_then(|(entity, (_, description))| {
                        serde_json::to_value(KeptEntity {
                            protocol: entity.protocol.clone(),
                            description: description.clone(),
                            heard: now,
                        })
                        .ok()
                    }),
            };
            match value {
                Some(_) => {
                    self.known.heard.insert(record.clone(), now);
                }
                None => {
                    self.known.heard.remove(&record);
                }
            }
            out.push((record.key(), value));
        }
        out
    }

    /// Puts back what was kept at the last run, before any extension starts: every device and
    /// entity as its protocol last described it, with the id it had, unavailable, and with the
    /// value `last` says it last had.
    ///
    /// `not_kept` are protocols that aren't kept at all; `waiting` are ones whose devices are
    /// put back however long ago they were heard from (an extension that's turned off).
    pub(crate) fn restore_known(
        &mut self,
        kept: Vec<(String, serde_json::Value)>,
        not_kept: BTreeSet<ProtocolId>,
        waiting: &BTreeSet<ProtocolId>,
        last: &dyn Fn(&EntityId) -> Option<EntityState>,
        stamp: &Stamp,
    ) -> Restored {
        self.known.not_kept = not_kept;
        let mut restored = Restored::default();
        let forgotten = |protocol: &ProtocolId, heard: Timestamp| {
            !waiting.contains(protocol) && older_than(heard, stamp.now, FORGOTTEN_AFTER)
        };

        let mut devices: BTreeMap<DeviceId, (String, KeptDevice)> = BTreeMap::new();
        let mut held: BTreeSet<DeviceId> = BTreeSet::new();
        let mut entities: Vec<(String, EntityId, KeptEntity)> = Vec::new();
        for (key, value) in kept {
            if let Some(id) = key.strip_prefix(DEVICE_PREFIX) {
                match (
                    id.parse::<DeviceId>(),
                    serde_json::from_value::<KeptDevice>(value),
                ) {
                    (Ok(id), Ok(device))
                        if !self.known.not_kept.contains(&device.protocol)
                            && !forgotten(&device.protocol, device.heard)
                            && device_id_for(&device.protocol, &device.description.unique_id)
                                == id =>
                    {
                        devices.insert(id, (key, device));
                    }
                    (_, Err(error)) => {
                        tracing::warn!(%key, %error, "discarded a stored device record that could not be parsed");
                        restored.dropped.push(key);
                    }
                    _ => restored.dropped.push(key),
                }
            } else if let Some(id) = key.strip_prefix(ENTITY_PREFIX) {
                match (
                    id.parse::<EntityId>(),
                    serde_json::from_value::<KeptEntity>(value),
                ) {
                    (Ok(id), Ok(entity))
                        if !self.known.not_kept.contains(&entity.protocol)
                            && !forgotten(&entity.protocol, entity.heard) =>
                    {
                        entities.push((key, id, entity));
                    }
                    (_, Err(error)) => {
                        tracing::warn!(%key, %error, "discarded a stored entity record that could not be parsed");
                        restored.dropped.push(key);
                    }
                    _ => restored.dropped.push(key),
                }
            }
        }

        // A device reached through another comes after it. One whose way in isn't coming back
        // is put back as reached directly; describing it again puts the way back.
        while !devices.is_empty() {
            let ready: Vec<DeviceId> = devices
                .iter()
                .filter(|(_, (_, device))| {
                    device
                        .description
                        .via_device_unique_id
                        .as_ref()
                        .is_none_or(|via| {
                            let via = device_id_for(&device.protocol, via);
                            !devices.contains_key(&via) || self.devices.contains_key(&via)
                        })
                })
                .map(|(id, _)| id.clone())
                .collect();
            // Only a loop is left: each is put back as reached directly.
            let (ready, cut) = if ready.is_empty() {
                (devices.keys().cloned().collect(), true)
            } else {
                (ready, false)
            };
            for id in ready {
                let (key, mut device) = devices.remove(&id).expect("just listed");
                if let Some(via) = &device.description.via_device_unique_id
                    && (cut
                        || !self
                            .devices
                            .contains_key(&device_id_for(&device.protocol, via)))
                {
                    device.description.via_device_unique_id = None;
                }
                // Out of the home, by what the settings say now. Kept all the same: a
                // `devices.toml` that doesn't read at a start has no last good contents, and
                // makes every device look like one waiting to be added. Nobody hearing of it
                // for long enough drops it, as for anything else.
                if self.is_held(&device.protocol, &id) {
                    held.insert(id);
                    continue;
                }
                match self.describe_device(&device.protocol, device.description) {
                    Ok(events) => {
                        restored.events.extend(events);
                        restored.devices += 1;
                        self.known.heard.insert(Record::Device(id), device.heard);
                    }
                    Err(rejected) => {
                        tracing::warn!(%key, %rejected, "could not restore a stored device record");
                        restored.dropped.push(key);
                    }
                }
            }
        }

        for (key, id, entity) in entities {
            let belongs = entity
                .description
                .device_unique_id
                .as_ref()
                .is_none_or(|device| {
                    self.devices
                        .contains_key(&device_id_for(&entity.protocol, device))
                });
            if !belongs {
                let waits = entity
                    .description
                    .device_unique_id
                    .as_ref()
                    .is_some_and(|device| held.contains(&device_id_for(&entity.protocol, device)));
                if !waits {
                    restored.dropped.push(key);
                }
                continue;
            }
            let kind = entity.description.kind();
            let events = match self.describe_entity_as(
                &entity.protocol,
                &[kind],
                entity.description,
                stamp,
                Some(&id),
            ) {
                Ok(events) => events,
                Err(rejected) => {
                    tracing::warn!(%key, %rejected, "could not restore a stored entity record");
                    restored.dropped.push(key);
                    continue;
                }
            };
            let mut events = events;
            // Its id was taken meanwhile (it can't be, at a start, but if it were): what's kept
            // under the old one goes, and the new one is kept.
            let Some(Event::EntityAdded { entity: added }) = events.first() else {
                continue;
            };
            let new_id = added.id.clone();
            if new_id != id {
                restored.dropped.push(key);
            } else {
                self.known
                    .heard
                    .insert(Record::Entity(id.clone()), entity.heard);
            }
            let state = self.restored_state(&new_id, last, stamp);
            for event in &mut events {
                if let Event::StateChanged {
                    entity_id,
                    new_state,
                    ..
                } = event
                    && *entity_id == new_id
                {
                    **new_state = state.clone();
                }
            }
            self.states.insert(new_id, state);
            restored.events.extend(events);
            restored.entities += 1;
        }

        // What was put back is what's kept: nothing to write, except an entity that had to
        // take a new id.
        let renamed: BTreeSet<Record> = std::mem::take(&mut self.known.changed)
            .into_iter()
            .filter(|record| match record {
                Record::Entity(id) => {
                    !self.known.heard.contains_key(record) && self.entities.contains_key(id)
                }
                Record::Device(_) => false,
            })
            .collect();
        self.known.changed = renamed;
        restored
    }

    /// What a restored entity is until its protocol speaks: unavailable, with the value it last
    /// had. Not something that happens (a button's press, a doorbell's ring): that would be a
    /// new one to every flow watching it.
    fn restored_state(
        &self,
        id: &EntityId,
        last: &dyn Fn(&EntityId) -> Option<EntityState>,
        stamp: &Stamp,
    ) -> EntityState {
        let entity = &self.entities[id];
        let mut state = self.states[id].clone();
        state.availability = Availability::Unavailable;
        state.context = system_context(stamp);
        if id.kind().counts_every_report() {
            return state;
        }
        if let Some(last) = last(id)
            && last
                .state
                .as_ref()
                .is_none_or(|value| fits(entity, value).is_ok())
        {
            state.state = last.state;
            state.attributes = last.attributes;
            state.last_reported = last.last_reported.min(stamp.now);
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use irori_types::{
        Capabilities, EntityKind, EventCapabilities, EventState, Name, Settings, State,
        StateReport, SwitchCapabilities, SwitchState, UniqueId,
    };

    use super::*;

    const DAY: i64 = 24 * 60 * 60;

    fn protocol() -> ProtocolId {
        ProtocolId::try_from("demo").expect("valid")
    }

    fn uid(s: &str) -> UniqueId {
        UniqueId::try_from(s).expect("valid")
    }

    fn stamp(second: i64) -> Stamp {
        let now = Timestamp::from_jiff(jiff::Timestamp::from_second(second).expect("in range"));
        Stamp {
            now,
            context_id: crate::context_id::new_context_id(now),
        }
    }

    fn device(unique: &str, via: Option<&str>) -> DeviceDescription {
        DeviceDescription {
            unique_id: uid(unique),
            name: Name::try_from(unique).expect("valid"),
            manufacturer: None,
            model: None,
            sw_version: None,
            hw_version: None,
            serial_number: None,
            suggested_area: None,
            via_device_unique_id: via.map(uid),
            connections: Vec::new(),
        }
    }

    fn entity(unique: &str, device: &str, capabilities: Capabilities) -> EntityDescription {
        EntityDescription {
            room_of: None,
            table: None,
            description: None,
            unique_id: uid(unique),
            name: None,
            device_unique_id: Some(uid(device)),
            suggested_object_id: None,
            capabilities,
            entity_category: None,
        }
    }

    fn switch() -> Capabilities {
        Capabilities::Switch(SwitchCapabilities { device_class: None })
    }

    fn on(on: bool) -> State {
        State::Switch(SwitchState { on })
    }

    fn report(unique: &str, state: State) -> StateReport {
        StateReport {
            unique_id: uid(unique),
            state: Some(state),
            attributes: BTreeMap::new(),
            caused_by: None,
            replayed: false,
        }
    }

    /// The store between two runs: what `known_to_store` wrote, as the storage would hold it.
    #[derive(Default)]
    struct Kept(BTreeMap<String, serde_json::Value>);

    impl Kept {
        fn take(&mut self, home: &mut Home, at: i64) {
            for (key, value) in home.known_to_store(stamp(at).now) {
                match value {
                    Some(value) => self.0.insert(key, value),
                    None => self.0.remove(&key),
                };
            }
        }

        /// A new home, at `at`, from what was kept: Irori starting again.
        fn restart(&mut self, at: i64, last: Option<EntityState>) -> (Home, Restored) {
            self.restart_with(at, last, &BTreeSet::new(), Settings::default())
        }

        fn restart_with(
            &mut self,
            at: i64,
            last: Option<EntityState>,
            waiting: &BTreeSet<ProtocolId>,
            settings: Settings,
        ) -> (Home, Restored) {
            let mut home = Home::default();
            home.apply_settings(settings, &stamp(at));
            let kept = self.0.clone().into_iter().collect();
            let restored = home.restore_known(
                kept,
                BTreeSet::new(),
                waiting,
                &|_| last.clone(),
                &stamp(at),
            );
            for key in &restored.dropped {
                self.0.remove(key);
            }
            self.take(&mut home, at);
            (home, restored)
        }
    }

    /// A home with one plug, on, kept.
    fn plug_home(kept: &mut Kept) -> (Home, EntityId) {
        let mut home = Home::default();
        home.describe_device(&protocol(), device("plug", None))
            .expect("device");
        home.describe_entity(
            &protocol(),
            &[EntityKind::Switch],
            entity("plug-switch", "plug", switch()),
            &stamp(0),
        )
        .expect("entity");
        home.report_state(&protocol(), report("plug-switch", on(true)), &stamp(1))
            .expect("report");
        kept.take(&mut home, 1);
        let id = home.entities().next().expect("one entity").id.clone();
        (home, id)
    }

    fn last_on(home: &Home, id: &EntityId) -> EntityState {
        home.state(id).expect("a state").clone()
    }

    #[test]
    fn a_device_is_back_at_once_unavailable_with_its_last_value() {
        let mut kept = Kept::default();
        let (before, plug) = plug_home(&mut kept);
        let last = last_on(&before, &plug);

        let (after, restored) = kept.restart(100, Some(last));

        assert_eq!(restored.devices, 1);
        assert_eq!(restored.entities, 1);
        assert_eq!(
            after.devices().map(|d| &d.id).collect::<Vec<_>>(),
            before.devices().map(|d| &d.id).collect::<Vec<_>>()
        );
        let state = after.state(&plug).expect("the same id as before");
        assert_eq!(state.availability, Availability::Unavailable);
        assert_eq!(state.state, Some(on(true)));
        // What it says is said again as the home's own events, for the pages and the diary.
        assert!(restored.events.iter().any(|event| matches!(
            event,
            Event::StateChanged { new_state, .. }
                if new_state.availability == Availability::Unavailable
                    && new_state.state == Some(on(true))
        )));
        // Nothing to write: what was put back is what was kept.
        assert_eq!(kept.0.len(), 2);
    }

    #[test]
    fn described_again_it_is_available_with_the_same_value_and_the_same_id() {
        let mut kept = Kept::default();
        let (before, plug) = plug_home(&mut kept);
        let (mut after, _) = kept.restart(100, Some(last_on(&before, &plug)));

        after
            .describe_device(&protocol(), device("plug", None))
            .expect("device");
        let events = after
            .describe_entity(
                &protocol(),
                &[EntityKind::Switch],
                entity("plug-switch", "plug", switch()),
                &stamp(101),
            )
            .expect("entity");

        assert_eq!(after.entities().count(), 1, "the same entity, not a second");
        let state = after.state(&plug).expect("state");
        assert_eq!(state.availability, Availability::Available);
        assert_eq!(state.state, Some(on(true)));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::EntityAdded { .. }))
        );
    }

    #[test]
    fn a_device_not_heard_of_for_thirty_days_is_left_out_and_dropped() {
        let mut kept = Kept::default();
        plug_home(&mut kept);

        let (home, restored) = kept.restart(31 * DAY, None);

        assert_eq!(home.devices().count(), 0);
        assert_eq!(restored.dropped.len(), 2);
        assert!(kept.0.is_empty());
    }

    #[test]
    fn a_turned_off_extension_s_devices_wait_however_long() {
        let mut kept = Kept::default();
        plug_home(&mut kept);

        let waiting = BTreeSet::from([protocol()]);
        let (home, _) = kept.restart_with(90 * DAY, None, &waiting, Settings::default());

        assert_eq!(home.devices().count(), 1);
        assert_eq!(kept.0.len(), 2);
    }

    #[test]
    fn a_device_still_heard_from_is_kept_fresh_once_a_day() {
        let mut kept = Kept::default();
        let (mut home, _) = plug_home(&mut kept);

        // Within the day: nothing written.
        home.report_state(
            &protocol(),
            report("plug-switch", on(false)),
            &stamp(DAY / 2),
        )
        .expect("report");
        assert!(home.known_to_store(stamp(DAY / 2).now).is_empty());

        // Twenty days in, it is still reporting: heard again, so a start forty days in keeps it.
        home.report_state(
            &protocol(),
            report("plug-switch", on(true)),
            &stamp(20 * DAY),
        )
        .expect("report");
        kept.take(&mut home, 20 * DAY);
        let (after, _) = kept.restart(40 * DAY, None);
        assert_eq!(after.devices().count(), 1);
        assert_eq!(after.entities().count(), 1);
    }

    #[test]
    fn a_removed_device_is_not_put_back() {
        let mut kept = Kept::default();
        let (mut home, _) = plug_home(&mut kept);
        home.remove_device(&protocol(), &uid("plug"))
            .expect("removed");
        kept.take(&mut home, 2);
        assert!(kept.0.is_empty());

        let (after, _) = kept.restart(100, None);
        assert_eq!(after.devices().count(), 0);
    }

    #[test]
    fn a_device_a_person_removed_is_not_put_back() {
        let mut kept = Kept::default();
        let (mut home, _) = plug_home(&mut kept);
        let id = device_id_for(&protocol(), &uid("plug"));
        home.forget_device(&id).expect("removed");
        kept.take(&mut home, 2);
        assert!(kept.0.is_empty());
    }

    #[test]
    fn a_device_that_now_waits_to_be_added_is_not_put_back_but_is_still_kept() {
        let mut kept = Kept::default();
        plug_home(&mut kept);
        // What a start with a `devices.toml` that doesn't read looks like.
        let settings = Settings {
            ask_before_adding: true,
            ..Settings::default()
        };

        let (home, _) = kept.restart_with(100, None, &BTreeSet::new(), settings);
        assert_eq!(home.devices().count(), 0);
        assert_eq!(
            kept.0.len(),
            2,
            "kept for a start that reads the file again"
        );

        // The file reads again at the next start: the device is back.
        let (home, _) = kept.restart(200, None);
        assert_eq!(home.devices().count(), 1);
        assert_eq!(home.entities().count(), 1);
    }

    #[test]
    fn a_device_reached_through_another_comes_back_after_it() {
        let mut kept = Kept::default();
        let mut home = Home::default();
        // "a-sensor" sorts before "z-hub", the way it's reached.
        home.describe_device(&protocol(), device("z-hub", None))
            .expect("hub");
        home.describe_device(&protocol(), device("a-sensor", Some("z-hub")))
            .expect("sensor");
        kept.take(&mut home, 0);

        let (after, restored) = kept.restart(100, None);

        assert_eq!(restored.devices, 2);
        let sensor = after
            .devices()
            .find(|d| d.unique_id == uid("a-sensor"))
            .expect("sensor");
        assert_eq!(
            sensor.via_device_id,
            Some(device_id_for(&protocol(), &uid("z-hub")))
        );
    }

    #[test]
    fn something_that_happens_comes_back_without_its_last_happening() {
        let mut kept = Kept::default();
        let mut home = Home::default();
        home.describe_device(&protocol(), device("bell", None))
            .expect("device");
        let ring = Capabilities::Event(EventCapabilities {
            event_types: vec!["ring".into()],
            device_class: None,
        });
        home.describe_entity(
            &protocol(),
            &[EntityKind::Event],
            entity("bell-ring", "bell", ring),
            &stamp(0),
        )
        .expect("entity");
        let rang = State::Event(EventState {
            event_type: "ring".into(),
        });
        home.report_state(&protocol(), report("bell-ring", rang), &stamp(1))
            .expect("report");
        kept.take(&mut home, 1);
        let id = home.entities().next().expect("entity").id.clone();
        let last = home.state(&id).cloned();

        let (after, _) = kept.restart(100, last);

        let state = after.state(&id).expect("back");
        assert_eq!(state.availability, Availability::Unavailable);
        assert_eq!(state.state, None);
    }

    #[test]
    fn a_built_in_protocol_s_devices_are_not_kept() {
        let mut home = Home::default();
        home.restore_known(
            Vec::new(),
            BTreeSet::from([protocol()]),
            &BTreeSet::new(),
            &|_| None,
            &stamp(0),
        );
        home.describe_device(&protocol(), device("plug", None))
            .expect("device");
        let values = home.known_to_store(stamp(0).now);
        assert!(values.iter().all(|(_, value)| value.is_none()));
    }
}
