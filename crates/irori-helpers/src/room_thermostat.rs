//! `[room_thermostats.<id>]`: one thermostat for a room's radiator valves, steered by a sensor
//! of the room's own (Home Assistant's Better Thermostat).
//!
//! A radiator valve measures the temperature right beside the radiator, which is warmer than
//! the room. This helper reads the room from a separate sensor and moves each valve's target by
//! the difference, so the room, not the valve, reaches the target. It turns the valves off while
//! a window is open, and can switch the heater (a boiler, a pump) on while a valve asks for heat.
//!
//! Unlike the other helpers it acts on its own: it writes to the valves when the room or the
//! target changes. Valves run on batteries and every write wakes their radio, so writes are
//! limited (`min_interval`). [`decide`] works out what to write to a room's valves and whether the
//! room asks for heat; [`Heaters`] switches each heater for every room that shares it; the run
//! loop sends what they say.

use std::collections::{BTreeMap, BTreeSet};

use irori_protocol::types::{
    Capabilities, ClimateCapabilities, ClimateState, EntityId, EntityKind, EntityState, HvacAction,
    HvacMode, Name, ObjectId, State, Timestamp,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::maths;

/// The lowest and highest target a person can set, in °C.
pub(crate) const MIN_TARGET: f64 = 5.0;
pub(crate) const MAX_TARGET: f64 = 30.0;
/// How finely a person sets the target, in °C.
pub(crate) const STEP: f64 = 0.5;
/// The target it starts with, before anybody sets one.
pub(crate) const START_TARGET: f64 = 20.0;
/// How far below the target the room has to be to count as wanting heat, when no valve says
/// whether it is heating.
pub(crate) const DEMAND_BELOW: f64 = 0.3;
/// The least time between two writes to one device, any write: time for it to report back.
pub(crate) const SETTLE_SECONDS: f64 = 60.0;
/// The least time between two switches of the heater, so a boiler is not cycled on and off.
pub(crate) const HEATER_SECONDS: f64 = 60.0;

fn half_a_minute() -> f64 {
    30.0
}

fn ten_minutes() -> f64 {
    600.0
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoomThermostat {
    pub name: Name,
    /// The radiator valves it steers: `climate` entities that take one target temperature.
    pub valves: Vec<EntityId>,
    /// The room's own temperature, away from the radiators: a `sensor` in °C.
    pub room_temperature: EntityId,
    /// Windows and doors that turn the heating off while any is open: `binary_sensor`s, on
    /// while open.
    #[serde(default)]
    pub windows: Vec<EntityId>,
    /// A switch for the heater (a boiler, a pump), on while a valve asks for heat. Several room
    /// thermostats can name the same one: it is on while any of them asks for heat.
    #[serde(default)]
    pub heater: Option<EntityId>,
    /// The least time, in seconds, between two target changes sent to one valve. 10 minutes
    /// unless said. Turning a valve off for an open window is not held back by it.
    #[serde(default = "ten_minutes")]
    pub min_interval: f64,
    /// How long, in seconds, a window has to stay open before the heating goes off: a door
    /// that is only walked through then costs the valves nothing. 30 seconds unless said; it
    /// is acted on within a minute of running out.
    #[serde(default = "half_a_minute")]
    pub window_delay: f64,
}

impl RoomThermostat {
    /// Why it can't be made as written, in a sentence.
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.valves.is_empty() {
            return Err("`valves` needs at least one radiator valve".to_owned());
        }
        for valve in &self.valves {
            if valve.kind() != EntityKind::Climate {
                return Err(format!(
                    "{valve} is not a climate entity, so it is not a radiator valve"
                ));
            }
        }
        if self.room_temperature.kind() != EntityKind::Sensor {
            return Err(format!(
                "{} is not a sensor, so it can't be the room's temperature",
                self.room_temperature
            ));
        }
        for window in &self.windows {
            if window.kind() != EntityKind::BinarySensor {
                return Err(format!(
                    "{window} is not a binary_sensor, so it can't be a window"
                ));
            }
        }
        if let Some(heater) = &self.heater
            && heater.kind() != EntityKind::Switch
        {
            return Err(format!(
                "{heater} is not a switch, so it can't be the heater"
            ));
        }
        if !(self.min_interval.is_finite() && (0.0..=86_400.0).contains(&self.min_interval)) {
            return Err("`min_interval` is 0 to 86400 seconds".to_owned());
        }
        if !(self.window_delay.is_finite() && (0.0..=3_600.0).contains(&self.window_delay)) {
            return Err("`window_delay` is 0 to 3600 seconds".to_owned());
        }
        Ok(())
    }

    /// Every entity it reads.
    pub(crate) fn sources(&self) -> Vec<&EntityId> {
        let mut sources: Vec<&EntityId> = self.valves.iter().collect();
        sources.push(&self.room_temperature);
        sources.extend(&self.windows);
        sources.extend(&self.heater);
        sources
    }
}

pub(crate) fn capabilities() -> Capabilities {
    Capabilities::Climate(ClimateCapabilities {
        hvac_modes: vec![HvacMode::Off, HvacMode::Heat],
        min_temp: MIN_TARGET,
        max_temp: MAX_TARGET,
        temp_step: STEP,
        target_temperature: true,
        target_temperature_range: false,
        target_humidity: None,
        fan_modes: Vec::new(),
        swing_modes: Vec::new(),
        preset_modes: Vec::new(),
    })
}

/// What a person set it to, kept through restarts.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct Setting {
    pub heating: bool,
    pub target: f64,
}

impl Default for Setting {
    fn default() -> Self {
        Self {
            heating: true,
            target: START_TARGET,
        }
    }
}

impl Setting {
    /// The setting after `action` with `data`, or why it can't be.
    pub(crate) fn apply(
        self,
        action: &str,
        data: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Self, String> {
        let mode = |value: &serde_json::Value| match value.as_str() {
            Some("off") => Ok(false),
            Some("heat") => Ok(true),
            _ => Err("it can only be off or heat".to_owned()),
        };
        let mut next = self;
        match action {
            "turn_on" => next.heating = true,
            "turn_off" => next.heating = false,
            "set_hvac_mode" => {
                next.heating = mode(data.get("hvac_mode").unwrap_or(&serde_json::Value::Null))?;
            }
            "set_temperature" => {
                if let Some(value) = data.get("hvac_mode") {
                    next.heating = mode(value)?;
                }
                if let Some(target) = data.get("temperature") {
                    let target = target
                        .as_f64()
                        .ok_or_else(|| "`temperature` is a number".to_owned())?;
                    if !(MIN_TARGET..=MAX_TARGET).contains(&target) {
                        return Err(format!(
                            "its target is {MIN_TARGET} to {MAX_TARGET} °C, not {target}"
                        ));
                    }
                    next.target = target;
                } else if data.get("hvac_mode").is_none() {
                    return Err("it takes one `temperature`".to_owned());
                }
            }
            other => {
                return Err(format!(
                    "it can't {}: it can be set to a temperature, off or heat",
                    other.replace('_', " ")
                ));
            }
        }
        Ok(next)
    }
}

/// One thing to tell a device.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Command {
    pub entity: EntityId,
    pub action: &'static str,
    pub data: serde_json::Map<String, serde_json::Value>,
}

/// A target sent to a valve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SentTarget {
    pub at: Timestamp,
    /// Worked out from a reading not reported since steering started.
    pub provisional: bool,
    /// Moved by the room's reading, rather than the plain target.
    pub corrected: bool,
}

/// What was last sent to each device, and when: so a write is not repeated before the device
/// had a chance to report it, and a valve's target is not changed too often.
#[derive(Debug, Clone, Default)]
pub(crate) struct Sent {
    pub modes: BTreeMap<EntityId, (Timestamp, HvacMode)>,
    pub targets: BTreeMap<EntityId, SentTarget>,
    /// The target a person had set when the valves were last steered: a new one is sent at
    /// once, not held back like a correction.
    pub asked: Option<f64>,
    /// When steering started (the helpers started, or the thermostat was made). A reading
    /// from before then may be older than the others, so a correction worked out from one is
    /// only held back a minute: a fresh reading can soon put it right.
    pub started: Option<Timestamp>,
}

/// What it comes to now: its own state, a problem to show beside it, and what to send.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Decision {
    pub state: State,
    /// Whether a valve of this room asks for heat.
    pub demand: bool,
    pub problem: Option<String>,
    pub commands: Vec<Command>,
}

/// A valve as it is now, while it can be read.
struct Valve<'a> {
    id: &'a EntityId,
    state: ClimateState,
    reported: Timestamp,
    min: f64,
    max: f64,
    step: f64,
}

/// What to do now. `states` reads the home; `caps` reads a valve's range. Records what it sends
/// in `sent`.
pub(crate) fn decide(
    spec: &RoomThermostat,
    setting: Setting,
    states: &dyn Fn(&EntityId) -> Option<EntityState>,
    caps: &dyn Fn(&EntityId) -> Option<ClimateCapabilities>,
    sent: &mut Sent,
    now: Timestamp,
) -> Decision {
    let available = |id: &EntityId| {
        states(id)
            .filter(|state| state.availability != irori_protocol::types::Availability::Unavailable)
    };
    let room = available(&spec.room_temperature).and_then(|state| match state.state? {
        State::Sensor(sensor) => match sensor.value {
            irori_protocol::types::SensorValue::Number(n) if n.is_finite() => {
                Some((n, state.last_reported))
            }
            _ => None,
        },
        _ => None,
    });
    let room_reported = room.map(|(_, at)| at);
    let room = room.map(|(n, _)| n);
    let open: Vec<&EntityId> = spec
        .windows
        .iter()
        .filter(|window| {
            available(window).is_some_and(|state| {
                matches!(state.state, Some(State::BinarySensor(sensor)) if sensor.on)
                    && maths::seconds(state.last_changed, now) >= spec.window_delay
            })
        })
        .collect();
    let valves: Vec<Valve> = spec
        .valves
        .iter()
        .filter_map(|id| {
            let read = available(id)?;
            let Some(State::Climate(state)) = read.state else {
                return None;
            };
            let caps = caps(id)?;
            Some(Valve {
                id,
                state,
                reported: read.last_reported,
                min: caps.min_temp,
                max: caps.max_temp,
                step: if caps.temp_step > 0.0 {
                    caps.temp_step
                } else {
                    STEP
                },
            })
        })
        .collect();
    let heating = setting.heating && open.is_empty();
    let started = *sent.started.get_or_insert(now);
    let newly_asked = sent.asked.is_some_and(|asked| asked != setting.target);
    // Whether a valve's write had to wait: then the new target still counts as new next time.
    // While nothing heats (off, a window open), no target is sent, so it waits too.
    let mut held = !heating;
    let wanted_mode = if heating {
        HvacMode::Heat
    } else {
        HvacMode::Off
    };

    let mut commands = Vec::new();
    let since = |at: Timestamp| maths::seconds(at, now);
    for valve in &valves {
        // Its mode first: off for an open window at once, held back only while the last write
        // of the same mode hasn't had time to be reported.
        if valve.state.hvac_mode != wanted_mode
            && !sent
                .modes
                .get(valve.id)
                .is_some_and(|(at, mode)| *mode == wanted_mode && since(*at) < SETTLE_SECONDS)
        {
            commands.push(Command {
                entity: valve.id.clone(),
                action: "set_hvac_mode",
                data: data(serde_json::json!({"hvac_mode": wanted_mode.as_str()})),
            });
            sent.modes.insert(valve.id.clone(), (now, wanted_mode));
        }
        if !heating {
            continue;
        }
        // Its target: the room's, moved by how much warmer the valve reads than the room.
        // Without the room's reading, or the valve's own, the plain target: the valve then
        // keeps the room by its own sensor, as it would without this helper.
        let offset = match (room, valve.state.current_temperature) {
            (Some(room), Some(own)) => Some(own - room),
            _ => None,
        };
        let wanted = (setting.target + offset.unwrap_or(0.0)).clamp(valve.min, valve.max);
        let target = ((wanted / valve.step).round() * valve.step).clamp(valve.min, valve.max);
        let target = maths::round(target, 2);
        // Three quarters of a step away, not half: two readings that jitter around a rounding
        // edge would otherwise move the valve back and forth.
        let differs = valve.state.target_temperature.is_none_or(|now| {
            (now - target).abs() >= valve.step / 2.0 && (now - wanted).abs() >= valve.step * 0.75
        });
        // A correction waits `min_interval`. A target a person just set, a correction from an old
        // reading, and the plain target once the reading a correction came from is lost only
        // wait for the last write to have been reported.
        let provisional = room_reported.is_some_and(|room| room < started)
            || (room.is_some() && valve.reported < started);
        let recently = sent.targets.get(valve.id).is_some_and(|last| {
            let reading_lost = last.corrected && offset.is_none();
            let hold = if newly_asked || last.provisional || reading_lost {
                SETTLE_SECONDS
            } else {
                spec.min_interval.max(SETTLE_SECONDS)
            };
            since(last.at) < hold
        });
        if differs && recently {
            held = true;
        } else if differs {
            commands.push(Command {
                entity: valve.id.clone(),
                action: "set_temperature",
                data: data(serde_json::json!({"temperature": target})),
            });
            sent.targets.insert(
                valve.id.clone(),
                SentTarget {
                    at: now,
                    provisional,
                    corrected: offset.is_some(),
                },
            );
        }
    }
    if !held {
        sent.asked = Some(setting.target);
    }

    // Whether the room asks for heat: while one of its valves does. A valve that says what it's doing is
    // believed; for one that doesn't, the room's reading against the target decides, or,
    // without one, the valve's own reading against its target.
    let asks = |valve: &Valve| match valve.state.hvac_action {
        Some(action) => matches!(action, HvacAction::Heating | HvacAction::Preheating),
        None => match room {
            Some(room) => room < setting.target - DEMAND_BELOW,
            None => match (
                valve.state.current_temperature,
                valve.state.target_temperature,
            ) {
                (Some(own), Some(target)) => own < target - DEMAND_BELOW,
                _ => false,
            },
        },
    };
    let demand = heating && valves.iter().any(asks);

    let problem = if !open.is_empty() {
        Some(format!(
            "off while {} is open",
            open.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ))
    } else if room.is_none() {
        Some(format!(
            "{} has no reading: the valves keep the target by their own sensors",
            spec.room_temperature
        ))
    } else if valves.len() < spec.valves.len() {
        let missing: Vec<String> = spec
            .valves
            .iter()
            .filter(|id| !valves.iter().any(|valve| valve.id == *id))
            .map(ToString::to_string)
            .collect();
        Some(format!("{} can't be reached", missing.join(", ")))
    } else {
        None
    };
    let mut state = ClimateState::in_mode(if setting.heating {
        HvacMode::Heat
    } else {
        HvacMode::Off
    });
    state.current_temperature = room.map(|room| maths::round(room, 2));
    state.target_temperature = Some(setting.target);
    state.hvac_action = Some(if !heating {
        HvacAction::Off
    } else if demand {
        HvacAction::Heating
    } else {
        HvacAction::Idle
    });
    Decision {
        state: State::Climate(state),
        demand,
        problem,
        commands,
    }
}

/// The heater switches the room thermostats control. A heater belongs to every thermostat that
/// names it, so it is switched here, once for all of them, and not by each on its own.
#[derive(Debug, Default)]
pub(crate) struct Heaters {
    /// When each was last switched.
    switched: BTreeMap<EntityId, Timestamp>,
    /// Those a thermostat controlled and none does any more (it was deleted, or given another
    /// heater), until they are seen to be off: nothing else would turn them off.
    released: BTreeSet<EntityId>,
}

impl Heaters {
    /// `before` are the heaters controlled when this was last kept, `controlled` the ones that
    /// are now.
    pub(crate) fn new(before: BTreeSet<EntityId>, controlled: &BTreeSet<EntityId>) -> Self {
        Self {
            switched: BTreeMap::new(),
            released: before.difference(controlled).cloned().collect(),
        }
    }

    /// What to keep for the next start: the heaters controlled now, and the ones still to turn
    /// off.
    pub(crate) fn kept(&self, controlled: &BTreeSet<EntityId>) -> BTreeSet<EntityId> {
        controlled.union(&self.released).cloned().collect()
    }

    pub(crate) fn is_released(&self, id: &EntityId) -> bool {
        self.released.contains(id)
    }

    /// What to switch now. `rooms` holds, for each room thermostat with a heater, the heater and
    /// whether the room asks for heat. A heater is on while any of its rooms asks, and is
    /// switched at most once in `HEATER_SECONDS` whichever room it is for. A released one is
    /// turned off, and let go of once it says it is off.
    pub(crate) fn decide<'a>(
        &mut self,
        rooms: impl Iterator<Item = (&'a EntityId, bool)>,
        states: &dyn Fn(&EntityId) -> Option<EntityState>,
        now: Timestamp,
    ) -> Vec<Command> {
        let mut wanted: BTreeMap<EntityId, bool> =
            self.released.iter().map(|id| (id.clone(), false)).collect();
        for (heater, demand) in rooms {
            *wanted.entry(heater.clone()).or_default() |= demand;
        }
        let mut commands = Vec::new();
        for (heater, demand) in wanted {
            let on = states(&heater)
                .filter(|state| {
                    state.availability != irori_protocol::types::Availability::Unavailable
                })
                .and_then(|state| match state.state? {
                    State::Switch(switch) => Some(switch.on),
                    _ => None,
                });
            if on == Some(false) {
                self.released.remove(&heater);
            }
            let recently = self
                .switched
                .get(&heater)
                .is_some_and(|at| maths::seconds(*at, now) < HEATER_SECONDS);
            if on.is_none_or(|on| on == demand) || recently {
                continue;
            }
            self.switched.insert(heater.clone(), now);
            commands.push(Command {
                entity: heater,
                action: if demand { "turn_on" } else { "turn_off" },
                data: serde_json::Map::new(),
            });
        }
        commands
    }
}

fn data(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    match value {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    }
}

/// The unique id of the one entity a room thermostat is.
pub(crate) fn what() -> &'static str {
    "roomthermostat"
}

/// Its id in the file, for messages.
pub(crate) fn named(id: &ObjectId) -> String {
    format!("the room thermostat `{id}`")
}

#[cfg(test)]
mod tests {
    use super::*;
    use irori_protocol::types::{
        Availability, BinarySensorState, Context, ContextId, Origin, SensorState, SensorValue,
        SwitchState,
    };

    fn id(text: &str) -> EntityId {
        EntityId::try_from(text).expect("valid")
    }

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_jiff(
            jiff::Timestamp::from_second(1_800_000_000 + seconds).expect("an instant"),
        )
    }

    fn spec() -> RoomThermostat {
        RoomThermostat {
            name: Name::try_from("Living room heating").expect("valid"),
            valves: vec![id("climate.valve_a"), id("climate.valve_b")],
            room_temperature: id("sensor.room"),
            windows: vec![id("binary_sensor.window")],
            heater: Some(id("switch.boiler")),
            min_interval: 600.0,
            window_delay: 0.0,
        }
    }

    fn entity_state(entity: &str, state: Option<State>) -> EntityState {
        EntityState {
            entity_id: id(entity),
            availability: Availability::Available,
            state,
            attributes: BTreeMap::new(),
            last_changed: at(0),
            last_updated: at(0),
            last_reported: at(0),
            context: Context {
                id: ContextId::try_from("01K5B2Q9A1B2C3D4E5F6G7H8J9").expect("valid"),
                parent_id: None,
                origin: Origin::System,
            },
        }
    }

    fn valve(mode: HvacMode, own: f64, target: f64, action: Option<HvacAction>) -> State {
        let mut state = ClimateState::in_mode(mode);
        state.current_temperature = Some(own);
        state.target_temperature = Some(target);
        state.hvac_action = action;
        State::Climate(state)
    }

    /// A made-up room: each valve, the room's reading, the window and the boiler.
    #[derive(Clone)]
    struct Room {
        states: BTreeMap<EntityId, EntityState>,
    }

    impl Room {
        fn new(room: Option<f64>, window_open: bool, boiler_on: bool) -> Self {
            let mut states = BTreeMap::new();
            let mut put = |entity: &str, state: Option<State>| {
                states.insert(id(entity), entity_state(entity, state));
            };
            put(
                "climate.valve_a",
                Some(valve(HvacMode::Heat, 23.0, 20.0, None)),
            );
            put(
                "climate.valve_b",
                Some(valve(HvacMode::Heat, 22.0, 20.0, None)),
            );
            put(
                "sensor.room",
                room.map(|n| {
                    State::Sensor(SensorState {
                        value: SensorValue::Number(n),
                    })
                }),
            );
            put(
                "binary_sensor.window",
                Some(State::BinarySensor(BinarySensorState { on: window_open })),
            );
            put(
                "switch.boiler",
                Some(State::Switch(SwitchState { on: boiler_on })),
            );
            Self { states }
        }

        fn reported(&mut self, entity: &str, when: Timestamp) {
            self.states
                .get_mut(&id(entity))
                .expect("in the room")
                .last_reported = when;
        }

        fn set(&mut self, entity: &str, state: State) {
            self.states.get_mut(&id(entity)).expect("in the room").state = Some(state);
        }

        fn decide(&self, setting: Setting, sent: &mut Sent, now: Timestamp) -> Decision {
            let states = |entity: &EntityId| self.states.get(entity).cloned();
            let caps = |_: &EntityId| match capabilities() {
                Capabilities::Climate(mut caps) => {
                    caps.max_temp = 28.0;
                    Some(caps)
                }
                _ => None,
            };
            decide(&spec(), setting, &states, &caps, sent, now)
        }
    }

    fn told(decision: &Decision) -> Vec<String> {
        decision
            .commands
            .iter()
            .map(|command| {
                format!(
                    "{} {} {}",
                    command.entity,
                    command.action,
                    serde_json::Value::Object(command.data.clone())
                )
            })
            .collect()
    }

    const TWENTY: Setting = Setting {
        heating: true,
        target: 20.0,
    };

    /// A valve reading 5 °C above an 18 °C room is set 5 °C above the target, so the room, not
    /// the radiator, gets to 20; the boiler goes on because the room is cold.
    #[test]
    fn each_valve_is_moved_by_how_much_warmer_it_reads_than_the_room() {
        let room = Room::new(Some(18.0), false, false);
        let mut sent = Sent::default();
        let decision = room.decide(TWENTY, &mut sent, at(0));
        assert_eq!(
            told(&decision),
            [
                r#"climate.valve_a set_temperature {"temperature":25.0}"#,
                r#"climate.valve_b set_temperature {"temperature":24.0}"#,
            ]
        );
        assert!(decision.demand);
        assert_eq!(decision.problem, None);
        let State::Climate(state) = &decision.state else {
            panic!("a climate state");
        };
        assert_eq!(state.current_temperature, Some(18.0));
        assert_eq!(state.hvac_action, Some(HvacAction::Heating));

        // Rounded to the valve's step, and never past its range.
        let mut room = Room::new(Some(17.8), false, true);
        room.set("climate.valve_a", valve(HvacMode::Heat, 30.0, 20.0, None));
        let decision = room.decide(TWENTY, &mut Sent::default(), at(0));
        assert_eq!(
            told(&decision)[..2],
            [
                r#"climate.valve_a set_temperature {"temperature":28.0}"#,
                r#"climate.valve_b set_temperature {"temperature":24.0}"#,
            ]
        );
    }

    /// Valves run on batteries: a target already there isn't sent, the same one isn't sent
    /// again before the valve reports, and a new one waits for `min_interval`.
    #[test]
    fn valve_writes_are_held_back_to_save_their_batteries() {
        let mut room = Room::new(Some(18.0), false, true);
        // Steering for an hour already, so this is no provisional start.
        let mut sent = Sent {
            started: Some(at(-3600)),
            ..Sent::default()
        };
        assert_eq!(room.decide(TWENTY, &mut sent, at(0)).commands.len(), 2);
        // Asked again before the valves report: nothing.
        assert!(room.decide(TWENTY, &mut sent, at(10)).commands.is_empty());
        // They report the new targets: nothing more to send.
        room.set("climate.valve_a", valve(HvacMode::Heat, 23.0, 25.0, None));
        room.set("climate.valve_b", valve(HvacMode::Heat, 22.0, 24.0, None));
        assert!(room.decide(TWENTY, &mut sent, at(20)).commands.is_empty());
        // The room warms by 1 °C: the targets should come down, but only after 10 minutes.
        room.set(
            "sensor.room",
            State::Sensor(SensorState {
                value: SensorValue::Number(19.0),
            }),
        );
        assert!(room.decide(TWENTY, &mut sent, at(300)).commands.is_empty());
        assert_eq!(
            told(&room.decide(TWENTY, &mut sent, at(601))),
            [
                r#"climate.valve_a set_temperature {"temperature":24.0}"#,
                r#"climate.valve_b set_temperature {"temperature":23.0}"#,
            ]
        );
        // A person setting a new target is not kept waiting: it goes once the last write has
        // had a minute to be reported.
        let warmer = Setting {
            heating: true,
            target: 22.0,
        };
        assert!(room.decide(warmer, &mut sent, at(630)).commands.is_empty());
        assert_eq!(
            told(&room.decide(warmer, &mut sent, at(670))),
            [
                r#"climate.valve_a set_temperature {"temperature":26.0}"#,
                r#"climate.valve_b set_temperature {"temperature":25.0}"#,
            ]
        );
        // Back at 20, and the valves report what was sent first: a change smaller than half a
        // step is no change.
        sent = Sent {
            started: Some(at(-3600)),
            asked: Some(20.0),
            ..Sent::default()
        };
        for valve in ["climate.valve_a", "climate.valve_b"] {
            sent.targets.insert(
                id(valve),
                SentTarget {
                    at: at(601),
                    provisional: false,
                    corrected: true,
                },
            );
        }
        room.set("climate.valve_a", valve(HvacMode::Heat, 23.1, 24.0, None));
        room.set("climate.valve_b", valve(HvacMode::Heat, 22.0, 23.0, None));
        assert!(room.decide(TWENTY, &mut sent, at(1300)).commands.is_empty());
    }

    /// An open window turns the valves off at once, whatever was sent lately, and the boiler
    /// with them; closed again, they heat again.
    #[test]
    fn an_open_window_turns_the_heating_off_at_once() {
        let mut room = Room::new(Some(18.0), false, true);
        let mut sent = Sent::default();
        room.decide(TWENTY, &mut sent, at(0));
        room.set(
            "binary_sensor.window",
            State::BinarySensor(BinarySensorState { on: true }),
        );
        let decision = room.decide(TWENTY, &mut sent, at(70));
        assert_eq!(
            told(&decision),
            [
                r#"climate.valve_a set_hvac_mode {"hvac_mode":"off"}"#,
                r#"climate.valve_b set_hvac_mode {"hvac_mode":"off"}"#,
            ]
        );
        assert!(!decision.demand);
        assert_eq!(
            decision.problem.as_deref(),
            Some("off while binary_sensor.window is open")
        );
        let State::Climate(state) = &decision.state else {
            panic!("a climate state");
        };
        assert_eq!(state.hvac_mode, HvacMode::Heat, "still set to heat");
        assert_eq!(state.hvac_action, Some(HvacAction::Off));

        // Closed, and the valves reported off: back to heat.
        room.set(
            "binary_sensor.window",
            State::BinarySensor(BinarySensorState { on: false }),
        );
        room.set("climate.valve_a", valve(HvacMode::Off, 23.0, 25.0, None));
        room.set("climate.valve_b", valve(HvacMode::Off, 22.0, 24.0, None));
        let decision = room.decide(TWENTY, &mut sent, at(200));
        assert_eq!(
            told(&decision),
            [
                r#"climate.valve_a set_hvac_mode {"hvac_mode":"heat"}"#,
                r#"climate.valve_b set_hvac_mode {"hvac_mode":"heat"}"#,
            ]
        );
        assert!(decision.demand);
    }

    /// Just after starting, the room's reading may be older than the valve's: a correction
    /// from a reading not reported since is held back only a minute, so a fresh reading can
    /// put it right. One from fresh readings waits `min_interval`.
    #[test]
    fn a_correction_from_an_old_reading_is_put_right_soon() {
        let mut room = Room::new(Some(18.0), false, true);
        room.reported("sensor.room", at(-100));
        let targets = |decision: &Decision| {
            told(decision)
                .into_iter()
                .filter(|line| line.contains("set_temperature"))
                .collect::<Vec<_>>()
        };
        let mut sent = Sent::default();
        assert_eq!(targets(&room.decide(TWENTY, &mut sent, at(0))).len(), 2);
        room.set("climate.valve_a", valve(HvacMode::Heat, 23.0, 25.0, None));
        room.set("climate.valve_b", valve(HvacMode::Heat, 22.0, 24.0, None));
        room.set(
            "sensor.room",
            State::Sensor(SensorState {
                value: SensorValue::Number(21.0),
            }),
        );
        room.reported("sensor.room", at(50));
        assert!(targets(&room.decide(TWENTY, &mut sent, at(30))).is_empty());
        assert_eq!(
            targets(&room.decide(TWENTY, &mut sent, at(61))),
            [
                r#"climate.valve_a set_temperature {"temperature":22.0}"#,
                r#"climate.valve_b set_temperature {"temperature":21.0}"#,
            ]
        );
        // From fresh readings: the next correction waits `min_interval`.
        room.set("climate.valve_a", valve(HvacMode::Heat, 23.0, 22.0, None));
        room.set("climate.valve_b", valve(HvacMode::Heat, 22.0, 21.0, None));
        room.set(
            "sensor.room",
            State::Sensor(SensorState {
                value: SensorValue::Number(19.0),
            }),
        );
        assert!(targets(&room.decide(TWENTY, &mut sent, at(400))).is_empty());
        assert_eq!(targets(&room.decide(TWENTY, &mut sent, at(661))).len(), 2);
    }

    /// Readings that jitter around a rounding edge don't move the valve back and forth.
    #[test]
    fn a_correction_on_a_rounding_edge_is_left_alone() {
        let mut room = Room::new(Some(20.0), false, true);
        // 23.2 rounds to 23.0 and 23.3 to 23.5: each valve already has the other target.
        room.set("climate.valve_a", valve(HvacMode::Heat, 23.2, 23.5, None));
        room.set("climate.valve_b", valve(HvacMode::Heat, 23.3, 23.0, None));
        let decision = room.decide(TWENTY, &mut Sent::default(), at(0));
        assert!(
            !told(&decision)
                .iter()
                .any(|line| line.contains("set_temperature")),
            "{:?}",
            told(&decision)
        );
    }

    /// A target set while a window is open goes as soon as the window is closed, not after
    /// `min_interval`.
    #[test]
    fn a_target_set_while_a_window_is_open_goes_once_it_closes() {
        let mut room = Room::new(Some(18.0), false, true);
        let mut sent = Sent::default();
        room.decide(TWENTY, &mut sent, at(0));
        room.set("climate.valve_a", valve(HvacMode::Heat, 23.0, 25.0, None));
        room.set("climate.valve_b", valve(HvacMode::Heat, 22.0, 24.0, None));
        room.set(
            "binary_sensor.window",
            State::BinarySensor(BinarySensorState { on: true }),
        );
        let warmer = Setting {
            heating: true,
            target: 21.0,
        };
        room.decide(warmer, &mut sent, at(100));
        room.set(
            "binary_sensor.window",
            State::BinarySensor(BinarySensorState { on: false }),
        );
        room.set("climate.valve_a", valve(HvacMode::Off, 23.0, 25.0, None));
        room.set("climate.valve_b", valve(HvacMode::Off, 22.0, 24.0, None));
        let told = told(&room.decide(warmer, &mut sent, at(120)));
        assert!(
            told.contains(&r#"climate.valve_a set_temperature {"temperature":26.0}"#.to_owned()),
            "{told:?}"
        );
    }

    /// With `window_delay`, a window only counts once it has been open that long.
    #[test]
    fn a_window_counts_once_open_for_its_delay() {
        let mut room = Room::new(Some(18.0), true, true);
        room.states
            .get_mut(&id("binary_sensor.window"))
            .expect("there")
            .last_changed = at(100);
        let states = |entity: &EntityId| room.states.get(entity).cloned();
        let caps = |_: &EntityId| match capabilities() {
            Capabilities::Climate(caps) => Some(caps),
            _ => None,
        };
        let mut delayed = spec();
        delayed.window_delay = 30.0;
        let decision = decide(
            &delayed,
            TWENTY,
            &states,
            &caps,
            &mut Sent::default(),
            at(110),
        );
        assert_eq!(decision.problem, None, "open for 10 seconds: not yet");
        let decision = decide(
            &delayed,
            TWENTY,
            &states,
            &caps,
            &mut Sent::default(),
            at(131),
        );
        assert_eq!(
            decision.problem.as_deref(),
            Some("off while binary_sensor.window is open")
        );
    }

    /// Without the room's reading, the valves get the plain target and keep the room by their
    /// own sensors; the helper says why.
    #[test]
    fn without_the_room_sensor_the_valves_get_the_plain_target() {
        let room = Room::new(None, false, false);
        let decision = room.decide(TWENTY, &mut Sent::default(), at(0));
        // Both already have 20: nothing to send. The boiler follows the valves' own readings,
        // which are warm.
        assert!(told(&decision).is_empty(), "{:?}", told(&decision));
        assert_eq!(
            decision.problem.as_deref(),
            Some("sensor.room has no reading: the valves keep the target by their own sensors")
        );
        let mut room = room;
        room.states
            .get_mut(&id("sensor.room"))
            .expect("there")
            .availability = Availability::Unavailable;
        let decision = room.decide(
            Setting {
                heating: true,
                target: 21.0,
            },
            &mut Sent::default(),
            at(0),
        );
        assert_eq!(
            told(&decision),
            [
                r#"climate.valve_a set_temperature {"temperature":21.0}"#,
                r#"climate.valve_b set_temperature {"temperature":21.0}"#,
            ]
        );
    }

    /// Losing the room sensor takes a correction back as soon as the last write has settled, not
    /// after `min_interval`: the status already says the valves have the plain target.
    #[test]
    fn a_lost_room_sensor_takes_the_correction_back_soon() {
        let mut room = Room::new(Some(18.0), false, true);
        let mut sent = Sent {
            started: Some(at(-3600)),
            ..Sent::default()
        };
        assert_eq!(room.decide(TWENTY, &mut sent, at(0)).commands.len(), 2);
        room.set("climate.valve_a", valve(HvacMode::Heat, 23.0, 25.0, None));
        room.set("climate.valve_b", valve(HvacMode::Heat, 22.0, 24.0, None));
        let sensor = |room: &mut Room, availability| {
            room.states
                .get_mut(&id("sensor.room"))
                .expect("there")
                .availability = availability;
        };
        sensor(&mut room, Availability::Unavailable);
        assert!(room.decide(TWENTY, &mut sent, at(30)).commands.is_empty());
        let decision = room.decide(TWENTY, &mut sent, at(61));
        assert_eq!(
            told(&decision),
            [
                r#"climate.valve_a set_temperature {"temperature":20.0}"#,
                r#"climate.valve_b set_temperature {"temperature":20.0}"#,
            ]
        );
        assert!(decision.problem.is_some());
        // The sensor back: a correction again, which waits its turn.
        room.set("climate.valve_a", valve(HvacMode::Heat, 23.0, 20.0, None));
        room.set("climate.valve_b", valve(HvacMode::Heat, 22.0, 20.0, None));
        sensor(&mut room, Availability::Available);
        assert!(room.decide(TWENTY, &mut sent, at(130)).commands.is_empty());
        assert_eq!(room.decide(TWENTY, &mut sent, at(661)).commands.len(), 2);
    }

    /// A room asks for heat while one of its valves says it is heating.
    #[test]
    fn a_room_asks_for_heat_while_a_valve_does() {
        let mut room = Room::new(Some(21.0), false, true);
        let idle = Some(HvacAction::Idle);
        room.set("climate.valve_a", valve(HvacMode::Heat, 23.0, 22.0, idle));
        room.set("climate.valve_b", valve(HvacMode::Heat, 22.0, 21.0, idle));
        let mut sent = Sent::default();
        assert!(!room.decide(TWENTY, &mut sent, at(0)).demand);
        room.set(
            "climate.valve_b",
            valve(HvacMode::Heat, 22.0, 21.0, Some(HvacAction::Heating)),
        );
        assert!(room.decide(TWENTY, &mut sent, at(30)).demand);
    }

    /// What `heaters` does about the boiler, which is `on`, for these rooms' demand.
    fn boiler(
        heaters: &mut Heaters,
        demands: &[bool],
        on: Option<bool>,
        now: Timestamp,
    ) -> Vec<&'static str> {
        let boiler = id("switch.boiler");
        let states = |entity: &EntityId| {
            on.map(|on| entity_state(entity.as_str(), Some(State::Switch(SwitchState { on }))))
        };
        heaters
            .decide(
                demands.iter().map(|demand| (&boiler, *demand)),
                &states,
                now,
            )
            .iter()
            .map(|command| command.action)
            .collect()
    }

    /// Two rooms on one boiler: it is on while either asks, off once neither does, and switched
    /// at most once a minute whichever room it is for.
    #[test]
    fn a_shared_heater_is_on_while_any_room_asks() {
        let mut heaters = Heaters::default();
        let none: [&str; 0] = [];
        // One cold, one satisfied, in either order.
        assert_eq!(
            boiler(&mut heaters, &[true, false], Some(false), at(0)),
            ["turn_on"]
        );
        assert_eq!(
            boiler(&mut heaters, &[true, false], Some(true), at(1)),
            none
        );
        assert_eq!(
            boiler(&mut heaters, &[false, true], Some(true), at(120)),
            none
        );
        // Neither: off. The other room asking within the minute waits.
        assert_eq!(
            boiler(&mut heaters, &[false, false], Some(true), at(200)),
            ["turn_off"]
        );
        assert_eq!(
            boiler(&mut heaters, &[false, true], Some(false), at(230)),
            none
        );
        assert_eq!(
            boiler(&mut heaters, &[false, true], Some(false), at(261)),
            ["turn_on"]
        );
        // One that can't be reached is left alone.
        assert_eq!(boiler(&mut heaters, &[false, false], None, at(400)), none);
    }

    /// A heater no thermostat names any more is turned off, tried again until it says it is off,
    /// and then left to people.
    #[test]
    fn a_heater_let_go_of_is_turned_off_once() {
        let was = BTreeSet::from([id("switch.boiler")]);
        let now_controlled = BTreeSet::from([id("switch.pump")]);
        let mut heaters = Heaters::new(was.clone(), &now_controlled);
        let none: [&str; 0] = [];
        // Not reachable yet: still to do, also after another restart.
        assert_eq!(boiler(&mut heaters, &[], None, at(0)), none);
        assert_eq!(heaters.kept(&now_controlled).len(), 2);
        assert_eq!(boiler(&mut heaters, &[], Some(true), at(10)), ["turn_off"]);
        assert_eq!(boiler(&mut heaters, &[], Some(true), at(20)), none);
        assert_eq!(boiler(&mut heaters, &[], Some(true), at(71)), ["turn_off"]);
        assert_eq!(boiler(&mut heaters, &[], Some(false), at(72)), none);
        assert_eq!(heaters.kept(&now_controlled), now_controlled);
        assert_eq!(
            boiler(&mut heaters, &[], Some(true), at(500)),
            none,
            "a person's own"
        );
        // One another thermostat still names is not let go of.
        let mut heaters = Heaters::new(was.clone(), &was);
        assert_eq!(boiler(&mut heaters, &[true], Some(true), at(0)), none);
    }

    /// Turned off, it turns the valves and the heater off; a valve it can't reach is named.
    #[test]
    fn off_turns_everything_off_and_a_missing_valve_is_named() {
        let mut room = Room::new(Some(18.0), false, true);
        room.states.remove(&id("climate.valve_b"));
        let decision = room.decide(
            Setting {
                heating: false,
                target: 20.0,
            },
            &mut Sent::default(),
            at(0),
        );
        assert_eq!(
            told(&decision),
            [r#"climate.valve_a set_hvac_mode {"hvac_mode":"off"}"#,]
        );
        assert!(!decision.demand);
        assert_eq!(
            decision.problem.as_deref(),
            Some("climate.valve_b can't be reached")
        );
    }

    #[test]
    fn a_setting_takes_a_target_and_off_or_heat() {
        let data = |value: serde_json::Value| super::data(value);
        let set = TWENTY
            .apply(
                "set_temperature",
                &data(serde_json::json!({"temperature": 21.5})),
            )
            .expect("a target");
        assert_eq!(set.target, 21.5);
        let off = set
            .apply(
                "set_hvac_mode",
                &data(serde_json::json!({"hvac_mode": "off"})),
            )
            .expect("off");
        assert!(!off.heating);
        assert!(
            TWENTY
                .apply(
                    "set_temperature",
                    &data(serde_json::json!({"temperature": 40}))
                )
                .is_err()
        );
        assert!(
            TWENTY
                .apply(
                    "set_hvac_mode",
                    &data(serde_json::json!({"hvac_mode": "cool"}))
                )
                .is_err()
        );
        assert!(
            TWENTY
                .apply("set_fan_mode", &serde_json::Map::new())
                .is_err()
        );
    }

    #[test]
    fn what_it_reads_is_checked() {
        assert!(spec().check().is_ok());
        let mut wrong = spec();
        wrong.valves = vec![id("switch.valve")];
        assert!(wrong.check().is_err());
        let mut wrong = spec();
        wrong.valves.clear();
        assert!(wrong.check().is_err());
        let mut wrong = spec();
        wrong.heater = Some(id("climate.boiler"));
        assert!(wrong.check().is_err());
        let mut wrong = spec();
        wrong.room_temperature = id("climate.valve_a");
        assert!(wrong.check().is_err());
    }
}
