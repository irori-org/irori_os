//! Helpers: values Irori keeps itself rather than a device reporting them, for flows to use and
//! for people to set from a page. A switch for "guests are over", a number for how bright the
//! evening should be, a button for "movie time".
//!
//! Defined in `extensions/helpers.toml` in the config directory, a table per kind of helper:
//!
//! ```toml
//! [toggles.guests_over]
//! name = "Guests are over"
//!
//! [numbers.evening_brightness]
//! name = "Evening brightness"
//! min = 0
//! max = 100
//! unit = "%"
//!
//! [counters.doorbell_today]
//! name = "Doorbell rings today"
//!
//! [selects.house_mode]
//! name = "House mode"
//! options = ["home", "away", "asleep"]
//!
//! [texts.hall_display]
//! name = "Hall display message"
//!
//! [buttons.movie_time]
//! name = "Movie time"
//!
//! [times.wake_up]
//! name = "Wake up"
//! initial = "06:45"
//! ```
//!
//! Every helper is an ordinary entity of a kind Irori already has, with no device: a toggle is
//! `switch.<id>`, a number and a counter `number.<id>`, a choice `select.<id>`, a text
//! `text.<id>`, a button `button.<id>` with `event.<id>` for flows to start from, and a date, a
//! time and a moment `date.<id>`, `time.<id>` and `datetime.<id>`. So nothing
//! that reads or sets an entity needs to know a helper from a device. Each kind has its own
//! module, which says what it's made of; this one keeps the values and answers the calls.
//!
//! A value is kept in the protocol's own storage (`docs/specs/protocols.md` §5), so it survives
//! Irori restarting, and this protocol restarting, which is how a new or removed helper
//! arrives.

mod button;
mod computed;
mod counter;
mod guide;
mod list;
mod maths;
mod moment;
mod number;
mod preview;
mod room_thermostat;
mod schedule;
mod select;
mod text;
mod timer;
mod toggle;

use std::collections::{BTreeMap, BTreeSet};

use irori_protocol::home::Change;
use irori_protocol::types::{
    Capabilities, ClimateCapabilities, ContextId, EntityDescription, EntityId, EntityState,
    EventState, Name, ObjectId, ScheduleState, Service, State, StateReport, TimerState, Timestamp,
    Typed, UniqueId,
};
use irori_protocol::{Protocol, ProtocolContext, ProtocolError, ServiceError};
use schemars::JsonSchema;
use serde::Deserialize;

pub use button::Button;
pub use computed::{
    Combined, DerivativeSettings, Group, HistorySettings, IntegralSettings, MeterSettings,
    MouldRisk, StatisticsSettings, SwitchAs, Threshold, Trend,
};
pub use counter::Counter;
pub use guide::{GUIDE, Guide, guide};
pub use list::List;
pub use moment::{Date, Datetime, Time};
pub use number::Number;
pub use preview::{Preview, Said};
pub use room_thermostat::RoomThermostat;
pub use schedule::Schedule;
pub use select::Select;
pub use text::Text;
pub use timer::Timer;
pub use toggle::Toggle;

/// The helpers protocol.
#[derive(Debug)]
pub struct Helpers;

/// `extensions/helpers.toml`: each kind of helper in its own table, by the id its entity gets.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// On/off values: `switch.<id>`.
    #[serde(default)]
    pub toggles: BTreeMap<ObjectId, Toggle>,
    /// Values within a range: `number.<id>`.
    #[serde(default)]
    pub numbers: BTreeMap<ObjectId, Number>,
    /// Numbers that are counted up and down: `number.<id>`.
    #[serde(default)]
    pub counters: BTreeMap<ObjectId, Counter>,
    /// One of a list: `select.<id>`.
    #[serde(default)]
    pub selects: BTreeMap<ObjectId, Select>,
    /// A few words: `text.<id>`.
    #[serde(default)]
    pub texts: BTreeMap<ObjectId, Text>,
    /// Something to press: `button.<id>`, and `event.<id>` for when it was.
    #[serde(default)]
    pub buttons: BTreeMap<ObjectId, Button>,
    /// A calendar day: `date.<id>`.
    #[serde(default)]
    pub dates: BTreeMap<ObjectId, Date>,
    /// A time of day: `time.<id>`.
    #[serde(default)]
    pub times: BTreeMap<ObjectId, Time>,
    /// A day and a time: `datetime.<id>`.
    #[serde(default)]
    pub datetimes: BTreeMap<ObjectId, Datetime>,
    /// Something that counts down: `timer.<id>`, and `event.<id>` for when it starts and ends.
    #[serde(default)]
    pub timers: BTreeMap<ObjectId, Timer>,
    /// On during the times a week sets out: `schedule.<id>`.
    #[serde(default)]
    pub schedules: BTreeMap<ObjectId, Schedule>,
    /// Things to buy or to do, ticked off as they are: `todo.<id>`.
    #[serde(default)]
    pub lists: BTreeMap<ObjectId, List>,
    /// Several entities of one kind as one: `<kind>.<id>`.
    #[serde(default)]
    pub groups: BTreeMap<ObjectId, Group>,
    /// Several sensors' readings as one: their average, least, most…: `sensor.<id>`.
    #[serde(default)]
    pub combined: BTreeMap<ObjectId, Combined>,
    /// A switch shown as what it powers: `light.<id>`, `fan.<id>`, …
    #[serde(default)]
    pub switch_as: BTreeMap<ObjectId, SwitchAs>,
    /// On while a number is past a line: `binary_sensor.<id>`.
    #[serde(default)]
    pub thresholds: BTreeMap<ObjectId, Threshold>,
    /// On while a number is rising or falling: `binary_sensor.<id>`.
    #[serde(default)]
    pub trends: BTreeMap<ObjectId, Trend>,
    /// What a counting reading has gone up by this hour, day, week, month or year:
    /// `sensor.<id>`.
    #[serde(default)]
    pub meters: BTreeMap<ObjectId, MeterSettings>,
    /// The area under a reading over time, power into energy: `sensor.<id>`.
    #[serde(default)]
    pub integrals: BTreeMap<ObjectId, IntegralSettings>,
    /// How fast a reading changes: `sensor.<id>`.
    #[serde(default)]
    pub derivatives: BTreeMap<ObjectId, DerivativeSettings>,
    /// A reading's average, least or most over a while: `sensor.<id>`.
    #[serde(default)]
    pub statistics: BTreeMap<ObjectId, StatisticsSettings>,
    /// How long, how often or how much of the time something was a value: `sensor.<id>`.
    #[serde(default)]
    pub history: BTreeMap<ObjectId, HistorySettings>,
    /// How damp the coldest spot of an outside wall is, in %: `sensor.<id>`.
    #[serde(default)]
    pub mould_risk: BTreeMap<ObjectId, MouldRisk>,
    /// One thermostat for a room's radiator valves, steered by the room's own sensor:
    /// `climate.<id>`.
    #[serde(default)]
    pub room_thermostats: BTreeMap<ObjectId, RoomThermostat>,
}

impl Protocol for Helpers {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        run(settings, ctx).await
    }
}

/// A kind of helper: where it's defined, and what it's called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelperKind {
    /// Its table in `extensions/helpers.toml`, and its part of the API's path: `toggles`.
    pub table: &'static str,
    /// What one is called, in a sentence: `toggle`.
    pub word: &'static str,
    /// What its entities' unique ids begin with: `toggle` for `toggle-<id>`. The first is the
    /// entity a person thinks of as the helper.
    pub prefixes: &'static [&'static str],
}

/// Every kind of helper there is, in the order pages offer them.
pub const KINDS: &[HelperKind] = &[
    HelperKind {
        table: "toggles",
        word: "toggle",
        prefixes: &["toggle"],
    },
    HelperKind {
        table: "numbers",
        word: "number",
        prefixes: &["number"],
    },
    HelperKind {
        table: "counters",
        word: "counter",
        prefixes: &["counter"],
    },
    HelperKind {
        table: "selects",
        word: "choice",
        prefixes: &["select"],
    },
    HelperKind {
        table: "texts",
        word: "text",
        prefixes: &["text"],
    },
    HelperKind {
        table: "buttons",
        word: "button",
        prefixes: &["button", "pressed"],
    },
    HelperKind {
        table: "dates",
        word: "date",
        prefixes: &["date"],
    },
    HelperKind {
        table: "times",
        word: "time",
        prefixes: &["time"],
    },
    HelperKind {
        table: "datetimes",
        word: "date and time",
        prefixes: &["datetime"],
    },
    HelperKind {
        table: "timers",
        word: "timer",
        prefixes: &["timer", "timerevent"],
    },
    HelperKind {
        table: "schedules",
        word: "schedule",
        prefixes: &["schedule"],
    },
    HelperKind {
        table: "lists",
        word: "list",
        prefixes: &["list"],
    },
    HelperKind {
        table: "groups",
        word: "group",
        prefixes: &["group"],
    },
    HelperKind {
        table: "combined",
        word: "combination",
        prefixes: &["combined"],
    },
    HelperKind {
        table: "switch_as",
        word: "switch shown as another kind",
        prefixes: &["switchas"],
    },
    HelperKind {
        table: "thresholds",
        word: "threshold",
        prefixes: &["threshold"],
    },
    HelperKind {
        table: "trends",
        word: "trend",
        prefixes: &["trend"],
    },
    HelperKind {
        table: "meters",
        word: "meter",
        prefixes: &["meter"],
    },
    HelperKind {
        table: "integrals",
        word: "integral",
        prefixes: &["integral"],
    },
    HelperKind {
        table: "derivatives",
        word: "derivative",
        prefixes: &["derivative"],
    },
    HelperKind {
        table: "statistics",
        word: "statistic",
        prefixes: &["statistics"],
    },
    HelperKind {
        table: "history",
        word: "history",
        prefixes: &["history"],
    },
    HelperKind {
        table: "mould_risk",
        word: "mould risk",
        prefixes: &["mouldrisk"],
    },
    HelperKind {
        table: "room_thermostats",
        word: "room thermostat",
        prefixes: &["roomthermostat"],
    },
];

impl HelperKind {
    /// The kind kept in `table`.
    pub fn of_table(table: &str) -> Option<&'static Self> {
        KINDS.iter().find(|kind| kind.table == table)
    }

    /// The kind of helper an entity with this unique id belongs to, its id in the kind's table,
    /// and whether this is the entity a person thinks of as the helper (a button's `button`,
    /// not the `event` that says it was pressed).
    pub fn of_unique(unique: &str) -> Option<(&'static Self, &str, bool)> {
        let (prefix, id) = unique.split_once('-')?;
        KINDS.iter().find_map(|kind| {
            let at = kind.prefixes.iter().position(|p| *p == prefix)?;
            Some((kind, id, at == 0))
        })
    }

    /// Checks one helper of this kind as it would be written in the file, and says which
    /// entities it would be: `["button.movie", "event.movie"]`. `Err` says what's wrong with
    /// it, in a sentence.
    pub fn check(
        &self,
        id: &ObjectId,
        settings: &serde_json::Value,
    ) -> Result<Vec<String>, String> {
        Ok(self
            .made(id, settings)?
            .iter()
            .map(Made::entity_id)
            .collect())
    }

    /// The entities one helper of this kind would be, checked as `check` checks them.
    fn made(&self, id: &ObjectId, settings: &serde_json::Value) -> Result<Vec<Made>, String> {
        fn read<T: serde::de::DeserializeOwned>(settings: &serde_json::Value) -> Result<T, String> {
            serde_json::from_value(settings.clone()).map_err(|e| e.to_string())
        }
        let made = match self.table {
            "toggles" => toggle::made(id, &read(settings)?),
            "numbers" => number::made(id, &read(settings)?),
            "counters" => counter::made(id, &read(settings)?),
            "selects" => select::made(id, &read(settings)?),
            "texts" => text::made(id, &read(settings)?),
            "buttons" => button::made(id, &read(settings)?),
            "dates" => moment::date(id, &read(settings)?),
            "times" => moment::time(id, &read(settings)?),
            "datetimes" => moment::datetime(id, &read(settings)?),
            "timers" => timer::made(id, &read(settings)?),
            "schedules" => schedule::made(id, &read(settings)?),
            "lists" => list::made(id, &read(settings)?),
            "groups" => computed_made(id, computed::Spec::Group(read(settings)?)),
            "combined" => computed_made(id, computed::Spec::Combined(read(settings)?)),
            "switch_as" => computed_made(id, computed::Spec::SwitchAs(read(settings)?)),
            "thresholds" => computed_made(id, computed::Spec::Threshold(read(settings)?)),
            "trends" => computed_made(id, computed::Spec::Trend(read(settings)?)),
            "meters" => computed_made(id, computed::Spec::Meter(read(settings)?)),
            "integrals" => computed_made(id, computed::Spec::Integral(read(settings)?)),
            "derivatives" => computed_made(id, computed::Spec::Derivative(read(settings)?)),
            "statistics" => computed_made(id, computed::Spec::Statistics(read(settings)?)),
            "history" => computed_made(id, computed::Spec::History(read(settings)?)),
            "mould_risk" => computed_made(id, computed::Spec::MouldRisk(read(settings)?)),
            "room_thermostats" => thermostat_made(id, read(settings)?),
            other => return Err(format!("there are no helpers called `{other}`")),
        }
        .map_err(|e| e.to_string())?;
        for one in &made {
            if let Role::Value {
                initial: Some(initial),
            } = &one.role
                && one.holding(initial).is_none()
            {
                return Err(format!(
                    "`initial` is not something this {} can be",
                    self.word
                ));
            }
        }
        Ok(made)
    }
}

/// One entity a helper is, and how it behaves.
pub(crate) struct Made {
    /// `<what>-<id>`: `toggle-guests_over`. Which helper it is, for the pages too.
    pub unique: UniqueId,
    pub description: EntityDescription,
    pub role: Role,
}

pub(crate) enum Role {
    /// Holds a value someone sets, kept through restarts. `initial` until they have, and
    /// unknown until then for one that has none (a date nobody has picked).
    Value { initial: Option<Typed> },
    /// Is pressed, and each press is reported on the entity `fires`.
    Press { fires: UniqueId },
    /// Reports things happening; nothing can be asked of it.
    Happens,
    /// Counts down from `duration` seconds, and says what happens to it on the entity `fires`.
    Timer {
        fires: UniqueId,
        duration: f64,
        restore: bool,
    },
    /// On during its week's times; nothing can be asked of it.
    Schedule(schedule::Week),
    /// Keeps items someone adds, ticks off and removes.
    List,
    /// Worked out from other entities. A group passes what it's asked on to its members.
    Computed(Box<computed::Spec>),
    /// Steers radiator valves and a heater from the room's own sensor: it acts on its own.
    Thermostat(Box<RoomThermostat>),
}

impl Made {
    fn new(
        what: &str,
        id: &ObjectId,
        name: &Name,
        capabilities: Capabilities,
        role: Role,
    ) -> Result<Self, ProtocolError> {
        let unique = UniqueId::try_from(format!("{what}-{id}"))?;
        Ok(Self {
            description: EntityDescription {
                room_of: None,
                table: None,
                description: None,
                unique_id: unique.clone(),
                name: Some(name.clone()),
                device_unique_id: None,
                // `switch.guests_over`: a helper's id is chosen by a person, so it reads well
                // in flows.
                suggested_object_id: Some(id.clone()),
                capabilities,
                entity_category: None,
            },
            unique,
            role,
        })
    }

    pub(crate) fn value(
        what: &str,
        id: &ObjectId,
        name: &Name,
        capabilities: Capabilities,
        initial: impl Into<Option<Typed>>,
    ) -> Result<Self, ProtocolError> {
        Self::new(
            what,
            id,
            name,
            capabilities,
            Role::Value {
                initial: initial.into(),
            },
        )
    }

    pub(crate) fn press(
        what: &str,
        id: &ObjectId,
        name: &Name,
        capabilities: Capabilities,
        fires: UniqueId,
    ) -> Result<Self, ProtocolError> {
        Self::new(what, id, name, capabilities, Role::Press { fires })
    }

    pub(crate) fn timer(
        id: &ObjectId,
        name: &Name,
        capabilities: Capabilities,
        role: Role,
    ) -> Result<Self, ProtocolError> {
        Self::new("timer", id, name, capabilities, role)
    }

    pub(crate) fn new_schedule(
        id: &ObjectId,
        name: &Name,
        capabilities: Capabilities,
        week: schedule::Week,
    ) -> Result<Self, ProtocolError> {
        Self::new("schedule", id, name, capabilities, Role::Schedule(week))
    }

    pub(crate) fn computed(
        what: &str,
        id: &ObjectId,
        name: &Name,
        capabilities: Capabilities,
        spec: computed::Spec,
    ) -> Result<Self, ProtocolError> {
        Self::new(what, id, name, capabilities, Role::Computed(Box::new(spec)))
    }

    pub(crate) fn happens(
        what: &str,
        id: &ObjectId,
        name: &Name,
        capabilities: Capabilities,
    ) -> Result<Self, ProtocolError> {
        Self::new(what, id, name, capabilities, Role::Happens)
    }

    /// The entity id it asks for: `switch.guests_over`.
    fn entity_id(&self) -> String {
        format!(
            "{}.{}",
            self.description.capabilities.kind(),
            self.description
                .suggested_object_id
                .as_ref()
                .map_or("", ObjectId::as_str)
        )
    }

    /// The state it's in when it holds `value`, if it can hold it: a number still in its range,
    /// a choice still among its options.
    fn holding(&self, value: &Typed) -> Option<State> {
        let capabilities = &self.description.capabilities;
        let state = State::with_primary(capabilities.kind(), None, value)?;
        capabilities.fits(&state).is_ok().then_some(state)
    }
}

/// Where the list of entities this protocol last described is kept, so one whose helper has
/// been deleted from the file can be removed rather than left behind.
const DESCRIBED: &str = "described";

/// Where the heaters the room thermostats control are kept, so one whose last thermostat has
/// been deleted, or given another heater, can be turned off rather than left on.
const HEATERS: &str = "heaters";

/// Where an entity's value is kept: `toggle.guests_over` for `toggle-guests_over`.
fn value_key(unique: &str) -> String {
    unique.replacen('-', ".", 1)
}

/// Checks the whole of `extensions/helpers.toml` as it would be written, for what one helper
/// alone can't show: two that would be one entity, or helpers that read each other in a ring.
pub fn check_settings(file: &serde_json::Map<String, serde_json::Value>) -> Result<(), String> {
    let settings: Settings = serde_json::from_value(serde_json::Value::Object(file.clone()))
        .map_err(|e| e.to_string())?;
    all(&settings).map(|_| ()).map_err(|e| e.to_string())
}

/// A computed helper, named for its prefix.
fn computed_made(id: &ObjectId, spec: computed::Spec) -> Result<Vec<Made>, ProtocolError> {
    let (what, name) = match &spec {
        computed::Spec::Group(s) => ("group", &s.name),
        computed::Spec::Combined(s) => ("combined", &s.name),
        computed::Spec::SwitchAs(s) => ("switchas", &s.name),
        computed::Spec::Threshold(s) => ("threshold", &s.name),
        computed::Spec::Trend(s) => ("trend", &s.name),
        computed::Spec::Meter(s) => ("meter", &s.name),
        computed::Spec::Integral(s) => ("integral", &s.name),
        computed::Spec::Derivative(s) => ("derivative", &s.name),
        computed::Spec::Statistics(s) => ("statistics", &s.name),
        computed::Spec::History(s) => ("history", &s.name),
        computed::Spec::MouldRisk(s) => ("mouldrisk", &s.name),
    };
    let name = name.clone();
    computed::made(what, id, &name, spec)
}

/// A room thermostat's one entity, `climate.<id>`, once its settings make sense.
fn thermostat_made(id: &ObjectId, spec: RoomThermostat) -> Result<Vec<Made>, ProtocolError> {
    spec.check()
        .map_err(|why| ProtocolError::new(format!("{}: {why}", room_thermostat::named(id))))?;
    let name = spec.name.clone();
    Ok(vec![Made::new(
        room_thermostat::what(),
        id,
        &name,
        room_thermostat::capabilities(),
        Role::Thermostat(Box::new(spec)),
    )?])
}

/// Every entity the settings ask for. Two helpers that would be the same entity (a number and a
/// counter with one id are both `number.<id>`) are refused, naming both.
fn all(settings: &Settings) -> Result<Vec<Made>, ProtocolError> {
    let mut made = Vec::new();
    for (id, toggle) in &settings.toggles {
        made.extend(toggle::made(id, toggle)?);
    }
    for (id, number) in &settings.numbers {
        made.extend(number::made(id, number)?);
    }
    for (id, counter) in &settings.counters {
        made.extend(counter::made(id, counter)?);
    }
    for (id, select) in &settings.selects {
        made.extend(select::made(id, select)?);
    }
    for (id, text) in &settings.texts {
        made.extend(text::made(id, text)?);
    }
    for (id, button) in &settings.buttons {
        made.extend(button::made(id, button)?);
    }
    for (id, date) in &settings.dates {
        made.extend(moment::date(id, date)?);
    }
    for (id, time) in &settings.times {
        made.extend(moment::time(id, time)?);
    }
    for (id, moment) in &settings.datetimes {
        made.extend(moment::datetime(id, moment)?);
    }
    for (id, counting) in &settings.timers {
        made.extend(timer::made(id, counting)?);
    }
    for (id, week) in &settings.schedules {
        made.extend(schedule::made(id, week)?);
    }
    for (id, list) in &settings.lists {
        made.extend(list::made(id, list)?);
    }
    for (id, thermostat) in &settings.room_thermostats {
        made.extend(thermostat_made(id, thermostat.clone())?);
    }
    let computed = settings
        .groups
        .iter()
        .map(|(id, s)| (id, computed::Spec::Group(s.clone())))
        .chain(
            settings
                .combined
                .iter()
                .map(|(id, s)| (id, computed::Spec::Combined(s.clone()))),
        )
        .chain(
            settings
                .switch_as
                .iter()
                .map(|(id, s)| (id, computed::Spec::SwitchAs(s.clone()))),
        )
        .chain(
            settings
                .thresholds
                .iter()
                .map(|(id, s)| (id, computed::Spec::Threshold(s.clone()))),
        )
        .chain(
            settings
                .trends
                .iter()
                .map(|(id, s)| (id, computed::Spec::Trend(s.clone()))),
        )
        .chain(
            settings
                .meters
                .iter()
                .map(|(id, s)| (id, computed::Spec::Meter(s.clone()))),
        )
        .chain(
            settings
                .integrals
                .iter()
                .map(|(id, s)| (id, computed::Spec::Integral(s.clone()))),
        )
        .chain(
            settings
                .derivatives
                .iter()
                .map(|(id, s)| (id, computed::Spec::Derivative(s.clone()))),
        )
        .chain(
            settings
                .statistics
                .iter()
                .map(|(id, s)| (id, computed::Spec::Statistics(s.clone()))),
        )
        .chain(
            settings
                .history
                .iter()
                .map(|(id, s)| (id, computed::Spec::History(s.clone()))),
        )
        .chain(
            settings
                .mould_risk
                .iter()
                .map(|(id, s)| (id, computed::Spec::MouldRisk(s.clone()))),
        );
    for (id, spec) in computed {
        made.extend(computed_made(id, spec)?);
    }
    let mut taken: BTreeMap<String, &UniqueId> = BTreeMap::new();
    for one in &made {
        let entity = one.entity_id();
        if let Some(other) = taken.insert(entity.clone(), &one.unique) {
            return Err(ProtocolError::new(format!(
                "two helpers would both be `{entity}`: `{other}` and `{}`. Give one another id",
                one.unique
            )));
        }
    }
    no_loops(&made)?;
    one_thermostat_a_valve(settings)?;
    Ok(made)
}

/// Two room thermostats setting one valve would each undo what the other set: refused, naming
/// both. A heater can be shared: it is on while any of them asks for heat.
fn one_thermostat_a_valve(settings: &Settings) -> Result<(), ProtocolError> {
    let mut taken: BTreeMap<&EntityId, &ObjectId> = BTreeMap::new();
    for (id, thermostat) in &settings.room_thermostats {
        for valve in &thermostat.valves {
            if let Some(other) = taken.insert(valve, id)
                && other != id
            {
                return Err(ProtocolError::new(format!(
                    "{valve} is in two room thermostats, `{other}` and `{id}`: keep it in one"
                )));
            }
        }
    }
    Ok(())
}

/// Helpers that read each other in a ring would each wait on the other for ever: refused,
/// naming the ring.
fn no_loops(made: &[Made]) -> Result<(), ProtocolError> {
    let reads: BTreeMap<String, Vec<String>> = made
        .iter()
        .filter_map(|one| match &one.role {
            Role::Computed(spec) => Some((
                one.entity_id(),
                spec.sources().iter().map(|id| id.to_string()).collect(),
            )),
            _ => None,
        })
        .collect();
    fn visit(
        at: &str,
        reads: &BTreeMap<String, Vec<String>>,
        path: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        if let Some(from) = path.iter().position(|seen| seen == at) {
            let mut ring = path[from..].to_vec();
            ring.push(at.to_owned());
            return Some(ring);
        }
        path.push(at.to_owned());
        for next in reads.get(at).into_iter().flatten() {
            if let Some(ring) = visit(next, reads, path) {
                return Some(ring);
            }
        }
        path.pop();
        None
    }
    for start in reads.keys() {
        if let Some(ring) = visit(start, &reads, &mut Vec::new()) {
            return Err(ProtocolError::new(format!(
                "these helpers read each other in a ring: {}",
                ring.join(" → ")
            )));
        }
    }
    Ok(())
}

async fn run(settings: Settings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
    let helpers: BTreeMap<UniqueId, Made> = all(&settings)?
        .into_iter()
        .map(|made| (made.unique.clone(), made))
        .collect();

    // What was here last time and isn't now goes.
    let before: BTreeSet<String> = ctx
        .load(DESCRIBED)
        .await?
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    for gone in before
        .iter()
        .filter(|unique| !helpers.keys().any(|kept| kept.as_str() == unique.as_str()))
    {
        // Removing one that's already gone (a person deleted it by hand) is nothing to fail over.
        let _ = ctx.remove_entity(UniqueId::try_from(gone.as_str())?).await;
        ctx.forget(&value_key(gone)).await?;
    }

    // Each timer as it is now, by its entity.
    let mut timers: BTreeMap<UniqueId, TimerState> = BTreeMap::new();
    // Each schedule as it is now, and the home's clock they keep to. A new time zone reaches
    // them when the helpers next start.
    let zone = schedule::zone(
        ctx.home()
            .and_then(|home| home.place().time_zone)
            .as_ref()
            .map(|zone| zone.as_str()),
    );
    let mut schedules: BTreeMap<UniqueId, ScheduleState> = BTreeMap::new();
    // Each list's items.
    let mut lists: BTreeMap<UniqueId, list::Kept> = BTreeMap::new();
    // The helpers worked out from other entities: what each keeps, the home's states as they
    // last were, and which ones have been described with their source's unit.
    let home = ctx.home();
    // Watching first, so nothing that changes from here on is missed, the helpers' own
    // entities included: a group of toggles reads them like any other.
    let mut changes = home.as_ref().map(|home| home.watch());
    let entities = home
        .as_ref()
        .map(|home| home.entities())
        .unwrap_or_default();
    let mut latest: BTreeMap<EntityId, EntityState> = home
        .as_ref()
        .map(|home| home.states())
        .unwrap_or_default()
        .into_iter()
        .map(|state| (state.entity_id.clone(), state))
        .collect();
    let mut running: BTreeMap<UniqueId, computed::Running> = BTreeMap::new();
    let mut said: BTreeMap<UniqueId, computed::Outcome> = BTreeMap::new();
    let mut with_unit: BTreeSet<UniqueId> = BTreeSet::new();
    // The room thermostats: what each was set to and has sent, and the valves' ranges.
    let mut steering: BTreeMap<UniqueId, Steering> = BTreeMap::new();
    let mut climates: BTreeMap<EntityId, ClimateCapabilities> = climates_of(&entities);
    // Kept before anything is switched, so a heater turned on is known after any restart.
    let controlled: BTreeSet<EntityId> = settings
        .room_thermostats
        .values()
        .filter_map(|thermostat| thermostat.heater.clone())
        .collect();
    let mut kept_heaters: BTreeSet<EntityId> = ctx
        .load(HEATERS)
        .await?
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    let mut heaters = room_thermostat::Heaters::new(kept_heaters.clone(), &controlled);
    keep_heaters(&ctx, &heaters, &controlled, &mut kept_heaters).await?;
    for (unique, helper) in &helpers {
        if let Role::Computed(spec) = &helper.role {
            let unit = computed::source_unit(spec, &entities);
            if unit.is_some() {
                with_unit.insert(unique.clone());
            }
            let mut description = helper.description.clone();
            description.capabilities = computed::capabilities(spec, unit.as_deref());
            ctx.describe_entity(description).await?;
            let mut run = computed::Running {
                kept: ctx
                    .load(&value_key(unique.as_str()))
                    .await?
                    .and_then(|value| serde_json::from_value(value).ok()),
                ..computed::Running::default()
            };
            // The kinds that look back start from the history they look back over.
            if let (Some(home), Some(since)) = (&home, spec_since(spec, now(), &zone)) {
                let at = now();
                for source in spec.sources() {
                    for state in home.history(source, since) {
                        run.feed(spec, &state, at, &zone);
                    }
                }
            }
            running.insert(unique.clone(), run);
            continue;
        }
        ctx.describe_entity(helper.description.clone()).await?;
        if let Role::Thermostat(_) = &helper.role {
            let setting = ctx
                .load(&value_key(unique.as_str()))
                .await?
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_default();
            steering.insert(
                unique.clone(),
                Steering {
                    setting,
                    ..Steering::default()
                },
            );
            continue;
        }
        if let Role::Timer {
            fires,
            duration,
            restore,
        } = &helper.role
        {
            let kept = ctx
                .load(&value_key(unique.as_str()))
                .await?
                .and_then(|value| serde_json::from_value(value).ok());
            let (state, said) = timer::restored(kept, *duration, *restore, now());
            keep_timer(&ctx, unique, &state).await?;
            ctx.report_state(report(unique.clone(), State::Timer(state.clone()), None));
            if let Some(said) = said {
                ctx.report_state(happened(fires, said, None));
            }
            timers.insert(unique.clone(), state);
            continue;
        }
        if let Role::Schedule(week) = &helper.role {
            let state = schedule::state(week, &zone, now());
            ctx.report_state(report(unique.clone(), State::Schedule(state), None));
            schedules.insert(unique.clone(), state);
            continue;
        }
        if let Role::List = &helper.role {
            let kept: list::Kept = match ctx.load(&value_key(unique.as_str())).await? {
                Some(value) => serde_json::from_value(value).unwrap_or_else(|error| {
                    tracing::warn!(helper = %unique, %error, "its items cannot be read, so it starts empty");
                    list::Kept::default()
                }),
                None => list::Kept::default(),
            };
            ctx.report_state(report(unique.clone(), State::Todo(kept.state()), None));
            lists.insert(unique.clone(), kept);
            continue;
        }
        let Role::Value { initial } = &helper.role else {
            continue;
        };
        // What it was left at, unless it can't be that any more (its range was narrowed, the
        // option taken away): then it's as if nobody had set it.
        let kept = ctx
            .load(&value_key(unique.as_str()))
            .await?
            .and_then(|value| typed(&value))
            .filter(|value| helper.holding(value).is_some());
        match kept.or_else(|| initial.clone()) {
            // Nobody has set it and it starts as nothing: it's described, and unknown.
            None => {}
            Some(value) => match helper.holding(&value) {
                Some(state) => ctx.report_state(report(unique.clone(), state, None)),
                None => tracing::warn!(
                    helper = %unique,
                    "its `initial` is not a value it can have, so it has none until it is set"
                ),
            },
        }
    }
    let described: Vec<&str> = helpers.keys().map(UniqueId::as_str).collect();
    ctx.store(DESCRIBED, serde_json::json!(described)).await?;
    if home.is_none() && !running.is_empty() {
        tracing::warn!("helpers worked out from other entities cannot read the home");
    }
    for (unique, helper) in &helpers {
        if let (Role::Computed(spec), Some(run)) = (&helper.role, running.get_mut(unique)) {
            let outcome = run.outcome(spec, &|id: &EntityId| latest.get(id).cloned(), now(), &zone);
            tell(&ctx, unique, &outcome, &mut said);
        }
    }
    for (unique, helper) in &helpers {
        if let (Role::Thermostat(spec), Some(steer)) = (&helper.role, steering.get_mut(unique)) {
            steer.run(
                &ctx,
                home.as_ref(),
                unique,
                spec,
                &latest,
                &mut climates,
                None,
            );
        }
    }
    // Once every room has said whether it asks for heat, and not before: a shared heater
    // would otherwise go off for the first room and on again for the next.
    switch_heaters(
        home.as_ref(),
        &mut heaters,
        &helpers,
        &steering,
        &latest,
        None,
    );
    keep_heaters(&ctx, &heaters, &controlled, &mut kept_heaters).await?;
    // The kinds that look back over time change as time passes, readings or not.
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        // The next timer to run out, if one is running.
        let next = timers
            .values()
            .filter_map(|state| state.finishes_at)
            .chain(schedules.values().filter_map(|state| state.next_change))
            .min();
        let incoming = tokio::select! {
            incoming = ctx.next_call() => match incoming {
                Some(incoming) => incoming,
                None => break,
            },
            Some(change) = next_change(&mut changes) => {
                // An entity removed from the home says nothing any more: what it last said is
                // forgotten, so a valve that is gone doesn't go on asking for heat.
                let (entity, changed) = match change {
                    Change::State(state) => {
                        latest.insert(state.entity_id.clone(), (*state).clone());
                        (state.entity_id.clone(), Some(state))
                    }
                    Change::Removed(entity) => {
                        latest.remove(&entity);
                        climates.remove(&entity);
                        (entity, None)
                    }
                };
                let at = now();
                for (unique, helper) in &helpers {
                    let Role::Computed(spec) = &helper.role else { continue };
                    if !spec.sources().contains(&&entity) {
                        continue;
                    }
                    // Its source has come since it was described: now its unit is known.
                    if !with_unit.contains(unique)
                        && let Some(home) = &home
                        && let Some(unit) = computed::source_unit(spec, &home.entities())
                    {
                        let mut description = helper.description.clone();
                        description.capabilities = computed::capabilities(spec, Some(&unit));
                        let _ = ctx.describe_entity(description).await;
                        with_unit.insert(unique.clone());
                    }
                    let Some(run) = running.get_mut(unique) else { continue };
                    let kept = run.kept;
                    if let Some(changed) = &changed {
                        run.feed(spec, changed, at, &zone);
                    }
                    let outcome = run.outcome(spec, &|id: &EntityId| latest.get(id).cloned(), at, &zone);
                    if run.kept != kept && let Some(now_kept) = run.kept {
                        let value = serde_json::to_value(now_kept).unwrap_or(serde_json::Value::Null);
                        ctx.store(&value_key(unique.as_str()), value).await?;
                    }
                    tell(&ctx, unique, &outcome, &mut said);
                }
                let mut steered = heaters.is_released(&entity);
                for (unique, helper) in &helpers {
                    let Role::Thermostat(spec) = &helper.role else { continue };
                    if !spec.sources().contains(&&entity) {
                        continue;
                    }
                    if let Some(steer) = steering.get_mut(unique) {
                        steer.run(&ctx, home.as_ref(), unique, spec, &latest, &mut climates, None);
                        steered = true;
                    }
                }
                if steered {
                    switch_heaters(home.as_ref(), &mut heaters, &helpers, &steering, &latest, None);
                    keep_heaters(&ctx, &heaters, &controlled, &mut kept_heaters).await?;
                }
                continue;
            }
            _ = tick.tick() => {
                let at = now();
                // A removal can be missed when changes come faster than they are read.
                if let Some(home) = &home && !steering.is_empty() {
                    let entities = home.entities();
                    let there: BTreeSet<&EntityId> = entities.iter().map(|entity| &entity.id).collect();
                    latest.retain(|id, _| there.contains(id));
                    climates = climates_of(&entities);
                }
                for (unique, helper) in &helpers {
                    if let (Role::Computed(spec), Some(run)) = (&helper.role, running.get_mut(unique)) {
                        let outcome = run.outcome(spec, &|id: &EntityId| latest.get(id).cloned(), at, &zone);
                        tell(&ctx, unique, &outcome, &mut said);
                    }
                    // A write held back a while ago may be due now.
                    if let (Role::Thermostat(spec), Some(steer)) = (&helper.role, steering.get_mut(unique)) {
                        steer.run(&ctx, home.as_ref(), unique, spec, &latest, &mut climates, None);
                    }
                }
                switch_heaters(home.as_ref(), &mut heaters, &helpers, &steering, &latest, None);
                keep_heaters(&ctx, &heaters, &controlled, &mut kept_heaters).await?;
                continue;
            }
            () = sleep_until(next) => {
                let at = now();
                for (unique, state) in &mut schedules {
                    if !state.next_change.is_some_and(|change| change <= at) {
                        continue;
                    }
                    if let Some(Role::Schedule(week)) = helpers.get(unique).map(|h| &h.role) {
                        *state = schedule::state(week, &zone, at);
                        ctx.report_state(report(unique.clone(), State::Schedule(*state), None));
                    }
                }
                for (unique, state) in &mut timers {
                    if !timer::due(state, at) {
                        continue;
                    }
                    *state = TimerState::idle(state.duration);
                    keep_timer(&ctx, unique, state).await?;
                    ctx.report_state(report(unique.clone(), State::Timer(state.clone()), None));
                    if let Some(Role::Timer { fires, .. }) = helpers.get(unique).map(|h| &h.role) {
                        ctx.report_state(happened(fires, timer::FINISHED, None));
                    }
                }
                continue;
            }
        };
        let unique = incoming.call.unique_id.clone();
        let caused_by = Some(incoming.call.context.id.clone());
        let Some(helper) = helpers.get(&unique) else {
            let why = format!("`{unique}` is not a helper any more");
            incoming.reply(Err(ServiceError::failed(why)));
            continue;
        };
        let service = &incoming.call.service;
        match &helper.role {
            Role::Value { .. } => {
                // The core checked the call against the entity; a helper checks again, since
                // what it keeps is what it'll come back as after a restart.
                let asked = helper
                    .description
                    .capabilities
                    .supports(service)
                    .map_err(|why| format!("`{unique}` {why}"))
                    .and_then(|()| {
                        let value = service
                            .asks_for()
                            .ok_or_else(|| format!("`{unique}` cannot do `{}`", service.name()))?;
                        let state = helper
                            .holding(&value)
                            .ok_or_else(|| format!("`{unique}` cannot be that"))?;
                        Ok((value, state))
                    });
                let (value, state) = match asked {
                    Ok(asked) => asked,
                    Err(why) => {
                        incoming.reply(Err(ServiceError::failed(why)));
                        continue;
                    }
                };
                // Kept first: a value that was reported but not kept would come back wrong
                // after a restart, which is exactly what a helper mustn't do.
                if let Err(e) = ctx
                    .store(&value_key(unique.as_str()), value.to_json())
                    .await
                {
                    incoming.reply(Err(ServiceError::failed(format!(
                        "could not keep the value: {e}"
                    ))));
                    continue;
                }
                incoming.reply(Ok(()));
                ctx.report_state(report(unique, state, caused_by));
            }
            Role::Press { fires } => {
                if !matches!(service, Service::ButtonPress) {
                    incoming.reply(Err(ServiceError::failed("a button is only pressed")));
                    continue;
                }
                incoming.reply(Ok(()));
                ctx.report_state(happened(fires, button::PRESSED, caused_by));
            }
            Role::Timer {
                fires, duration, ..
            } => {
                let before = timers
                    .get(&unique)
                    .cloned()
                    .unwrap_or_else(|| TimerState::idle(*duration));
                let (state, said) = match timer::apply(&before, service, now()) {
                    Ok(done) => done,
                    Err(why) => {
                        incoming.reply(Err(ServiceError::failed(format!("`{unique}` {why}"))));
                        continue;
                    }
                };
                // Kept first, as a value is: a timer that came back from a restart counting
                // something it had been told to stop would be worse than one that didn't start.
                if let Err(e) = keep_timer(&ctx, &unique, &state).await {
                    incoming.reply(Err(ServiceError::failed(format!(
                        "could not keep the timer: {e}"
                    ))));
                    continue;
                }
                incoming.reply(Ok(()));
                timers.insert(unique.clone(), state.clone());
                ctx.report_state(report(unique, State::Timer(state), caused_by.clone()));
                if let Some(said) = said {
                    ctx.report_state(happened(fires, said, caused_by));
                }
            }
            Role::List => {
                let kept = lists.entry(unique.clone()).or_default();
                let next = match kept.apply(service) {
                    Ok(next) => next,
                    Err(why) => {
                        incoming.reply(Err(ServiceError::failed(format!("`{unique}` {why}"))));
                        continue;
                    }
                };
                // Kept first, as a value is.
                let value = serde_json::to_value(&next).unwrap_or(serde_json::Value::Null);
                if let Err(e) = ctx.store(&value_key(unique.as_str()), value).await {
                    incoming.reply(Err(ServiceError::failed(format!(
                        "could not keep the list: {e}"
                    ))));
                    continue;
                }
                *kept = next;
                incoming.reply(Ok(()));
                ctx.report_state(report(unique, State::Todo(kept.state()), caused_by));
            }
            Role::Happens => {
                incoming.reply(Err(ServiceError::failed(
                    "it accepts no commands: it reports events",
                )));
            }
            Role::Thermostat(spec) => {
                let Some(steer) = steering.get_mut(&unique) else {
                    incoming.reply(Err(ServiceError::failed("it is still starting")));
                    continue;
                };
                let data = service.data().unwrap_or_default();
                let setting = match steer.setting.apply(service.name().action(), &data) {
                    Ok(setting) => setting,
                    Err(why) => {
                        incoming.reply(Err(ServiceError::failed(why)));
                        continue;
                    }
                };
                // Kept first, as a value is.
                let value = serde_json::to_value(setting).unwrap_or(serde_json::Value::Null);
                if let Err(e) = ctx.store(&value_key(unique.as_str()), value).await {
                    incoming.reply(Err(ServiceError::failed(format!(
                        "could not keep the setting: {e}"
                    ))));
                    continue;
                }
                steer.setting = setting;
                incoming.reply(Ok(()));
                steer.run(
                    &ctx,
                    home.as_ref(),
                    &unique,
                    spec,
                    &latest,
                    &mut climates,
                    caused_by.clone(),
                );
                switch_heaters(
                    home.as_ref(),
                    &mut heaters,
                    &helpers,
                    &steering,
                    &latest,
                    caused_by,
                );
                keep_heaters(&ctx, &heaters, &controlled, &mut kept_heaters).await?;
            }
            Role::Schedule(_) => {
                incoming.reply(Err(ServiceError::failed(
                    "it accepts no commands: it follows its weekly schedule",
                )));
            }
            Role::Computed(spec) => {
                let Some(home) = &home else {
                    incoming.reply(Err(ServiceError::failed(
                        "it accepts no commands: it is calculated from other entities",
                    )));
                    continue;
                };
                // A switch shown as a light is turned on and off for what the light is asked.
                if let computed::Spec::SwitchAs(shown) = spec.as_ref() {
                    let action = match shown.action(service.name().action()) {
                        Ok(action) => action,
                        Err(why) => {
                            incoming.reply(Err(ServiceError::failed(why)));
                            continue;
                        }
                    };
                    let (home, switch) = (std::sync::Arc::clone(home), shown.switch.clone());
                    tokio::spawn(async move {
                        // Without the data: a light's brightness means nothing to a switch.
                        let said = home
                            .call(
                                switch.clone(),
                                action.to_owned(),
                                Default::default(),
                                caused_by,
                            )
                            .await;
                        incoming.reply(
                            said.map_err(|why| ServiceError::failed(format!("{switch}: {why}"))),
                        );
                    });
                    continue;
                }
                let computed::Spec::Group(group) = spec.as_ref() else {
                    incoming.reply(Err(ServiceError::failed(
                        "it accepts no commands: it is calculated from other entities",
                    )));
                    continue;
                };
                // What a group is asked, each of its members is asked, on behalf of the call.
                // From a task of its own: a member may be one of these helpers, whose call this
                // loop has to be free to answer.
                let action = service.name().action().to_owned();
                let data = service.data().unwrap_or_default();
                let (home, members) = (std::sync::Arc::clone(home), group.members.clone());
                tokio::spawn(async move {
                    let mut refused = Vec::new();
                    for member in members {
                        if let Err(why) = home
                            .call(
                                member.clone(),
                                action.clone(),
                                data.clone(),
                                caused_by.clone(),
                            )
                            .await
                        {
                            refused.push(format!("{member}: {why}"));
                        }
                    }
                    incoming.reply(if refused.is_empty() {
                        Ok(())
                    } else {
                        Err(ServiceError::failed(refused.join("; ")))
                    });
                });
            }
        }
    }
    Ok(())
}

/// A room thermostat as it runs: what it was set to, what it has sent, and what it last said.
#[derive(Debug, Default)]
struct Steering {
    setting: room_thermostat::Setting,
    sent: room_thermostat::Sent,
    /// Whether the room asks for heat, as last worked out.
    demand: bool,
    said: Option<(State, Option<String>)>,
}

impl Steering {
    /// Works out what to do now, sends it, and says what the thermostat is.
    #[allow(clippy::too_many_arguments)]
    fn run(
        &mut self,
        ctx: &ProtocolContext,
        home: Option<&std::sync::Arc<dyn irori_protocol::home::Home>>,
        unique: &UniqueId,
        spec: &RoomThermostat,
        latest: &BTreeMap<EntityId, EntityState>,
        climates: &mut BTreeMap<EntityId, ClimateCapabilities>,
        caused_by: Option<ContextId>,
    ) {
        let Some(home) = home else {
            return;
        };
        // A valve added since the helpers started: read the home's entities again for it.
        if spec
            .valves
            .iter()
            .any(|valve| !climates.contains_key(valve))
        {
            *climates = climates_of(&home.entities());
        }
        let decision = room_thermostat::decide(
            spec,
            self.setting,
            &|id: &EntityId| latest.get(id).cloned(),
            &|id: &EntityId| climates.get(id).cloned(),
            &mut self.sent,
            now(),
        );
        self.demand = decision.demand;
        send(home, decision.commands, caused_by.as_ref());
        let said = (decision.state, decision.problem);
        if self.said.as_ref() == Some(&said) && caused_by.is_none() {
            return;
        }
        let mut report = report(unique.clone(), said.0.clone(), caused_by);
        if let (Some(problem), Ok(key)) = (
            &said.1,
            irori_protocol::types::AttributeKey::try_from("problem"),
        ) {
            report.attributes.insert(key, serde_json::json!(problem));
        }
        ctx.report_state(report);
        self.said = Some(said);
    }
}

/// Switches the heaters for what every room thermostat asks for now.
fn switch_heaters(
    home: Option<&std::sync::Arc<dyn irori_protocol::home::Home>>,
    heaters: &mut room_thermostat::Heaters,
    helpers: &BTreeMap<UniqueId, Made>,
    steering: &BTreeMap<UniqueId, Steering>,
    latest: &BTreeMap<EntityId, EntityState>,
    caused_by: Option<ContextId>,
) {
    let Some(home) = home else {
        return;
    };
    let rooms = helpers
        .iter()
        .filter_map(|(unique, helper)| match &helper.role {
            Role::Thermostat(spec) => Some((spec.heater.as_ref()?, steering.get(unique)?.demand)),
            _ => None,
        });
    let commands = heaters.decide(rooms, &|id: &EntityId| latest.get(id).cloned(), now());
    send(home, commands, caused_by.as_ref());
}

/// Keeps which heaters to look after at the next start, when that has changed.
async fn keep_heaters(
    ctx: &ProtocolContext,
    heaters: &room_thermostat::Heaters,
    controlled: &BTreeSet<EntityId>,
    kept: &mut BTreeSet<EntityId>,
) -> Result<(), irori_protocol::Rejected> {
    let now_kept = heaters.kept(controlled);
    if *kept != now_kept {
        ctx.store(HEATERS, serde_json::json!(now_kept)).await?;
        *kept = now_kept;
    }
    Ok(())
}

/// Sends what a room thermostat decided, each from a task of its own: a device slow to answer
/// holds nothing else up.
fn send(
    home: &std::sync::Arc<dyn irori_protocol::home::Home>,
    commands: Vec<room_thermostat::Command>,
    caused_by: Option<&ContextId>,
) {
    for command in commands {
        let home = std::sync::Arc::clone(home);
        let caused_by = caused_by.cloned();
        tokio::spawn(async move {
            let entity = command.entity.clone();
            if let Err(why) = home
                .call(
                    command.entity,
                    command.action.to_owned(),
                    command.data,
                    caused_by,
                )
                .await
            {
                tracing::warn!(%entity, action = command.action, %why, "a room thermostat could not steer");
            }
        });
    }
}

/// The ranges of the home's climate entities, for a thermostat's valves.
fn climates_of(
    entities: &[irori_protocol::types::Entity],
) -> BTreeMap<EntityId, ClimateCapabilities> {
    entities
        .iter()
        .filter_map(|entity| match &entity.capabilities {
            Capabilities::Climate(caps) => Some((entity.id.clone(), caps.clone())),
            _ => None,
        })
        .collect()
}

/// How far back a computed helper reads history as it starts.
fn spec_since(
    spec: &computed::Spec,
    now: Timestamp,
    zone: &jiff::tz::TimeZone,
) -> Option<Timestamp> {
    match spec {
        computed::Spec::Trend(s) => Some(maths::plus(now, -s.over)),
        computed::Spec::Derivative(s) => Some(maths::plus(now, -s.over)),
        computed::Spec::Statistics(s) => Some(maths::plus(now, -s.over)),
        computed::Spec::History(s) => Some(match s.over {
            Some(over) => maths::plus(now, -over),
            None => maths::period_start(maths::Period::Day, now, zone),
        }),
        _ => None,
    }
}

/// Says what a computed helper comes to, when that's changed: its state, or, while it can't
/// be worked out, unknown with the reason as its `problem` attribute.
fn tell(
    ctx: &ProtocolContext,
    unique: &UniqueId,
    outcome: &computed::Outcome,
    said: &mut BTreeMap<UniqueId, computed::Outcome>,
) {
    if said.get(unique) == Some(outcome) {
        return;
    }
    said.insert(unique.clone(), outcome.clone());
    ctx.report_state(match outcome {
        Ok(state) => report(unique.clone(), state.clone(), None),
        Err(why) => StateReport {
            unique_id: unique.clone(),
            state: None,
            attributes: irori_protocol::types::AttributeKey::try_from("problem")
                .ok()
                .map(|key| (key, serde_json::json!(why)))
                .into_iter()
                .collect(),
            caused_by: None,
            replayed: false,
        },
    });
}

/// The next change in the home, or never when the home can't be watched.
async fn next_change(
    changes: &mut Option<tokio::sync::mpsc::UnboundedReceiver<Change>>,
) -> Option<Change> {
    match changes {
        Some(changes) => changes.recv().await,
        None => std::future::pending().await,
    }
}

/// The time now, by this machine's clock: the helpers are the device that keeps time here.
fn now() -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::now())
}

/// Sleeps until `at` by this machine's clock, or for ever when there's nothing to wait for.
async fn sleep_until(at: Option<Timestamp>) {
    match at {
        Some(at) => {
            let left = at
                .as_jiff()
                .duration_since(jiff::Timestamp::now())
                .as_secs_f64()
                .max(0.0);
            tokio::time::sleep(std::time::Duration::from_secs_f64(left)).await;
        }
        None => std::future::pending().await,
    }
}

async fn keep_timer(
    ctx: &ProtocolContext,
    unique: &UniqueId,
    state: &TimerState,
) -> Result<(), irori_protocol::Rejected> {
    let value = serde_json::to_value(state).unwrap_or(serde_json::Value::Null);
    ctx.store(&value_key(unique.as_str()), value).await
}

/// Something having happened, on the event entity `fires`: a press, a timer finishing.
fn happened(fires: &UniqueId, what: &str, caused_by: Option<ContextId>) -> StateReport {
    report(
        fires.clone(),
        State::Event(EventState {
            event_type: what.to_owned(),
        }),
        caused_by,
    )
}

/// A kept value as what it is: on or off, a number, a text.
fn typed(value: &serde_json::Value) -> Option<Typed> {
    match value {
        serde_json::Value::Bool(on) => Some(Typed::Bool(*on)),
        serde_json::Value::Number(n) => n.as_f64().map(Typed::Number),
        serde_json::Value::String(text) => Some(Typed::Text(text.clone())),
        _ => None,
    }
}

fn report(unique_id: UniqueId, state: State, caused_by: Option<ContextId>) -> StateReport {
    StateReport {
        unique_id,
        state: Some(state),
        attributes: BTreeMap::new(),
        caused_by,
        replayed: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(toml_text: &str) -> Settings {
        toml::from_str(toml_text).expect("valid settings")
    }

    #[test]
    fn each_kind_of_helper_is_an_entity_of_a_kind_irori_already_has() {
        let made = all(&settings(
            r#"
            [toggles.guests_over]
            name = "Guests are over"
            [numbers.evening]
            name = "Evening brightness"
            min = 0
            max = 100
            unit = "%"
            [counters.rings]
            name = "Doorbell rings"
            [selects.mode]
            name = "House mode"
            options = ["home", "away"]
            [texts.note]
            name = "Note"
            [buttons.movie]
            name = "Movie time"
            [times.wake]
            name = "Wake up"
            initial = "06:45"
            [dates.bins]
            name = "Bins go out"
            "#,
        ))
        .expect("made");
        let ids: Vec<String> = made
            .iter()
            .map(|one| {
                format!(
                    "{}={}.{}",
                    one.unique,
                    one.description.capabilities.kind(),
                    one.description.suggested_object_id.as_ref().expect("an id")
                )
            })
            .collect();
        assert_eq!(
            ids,
            [
                "toggle-guests_over=switch.guests_over",
                "number-evening=number.evening",
                "counter-rings=number.rings",
                "select-mode=select.mode",
                "text-note=text.note",
                "button-movie=button.movie",
                "pressed-movie=event.movie",
                "date-bins=date.bins",
                "time-wake=time.wake",
            ]
        );
        // Until someone sets them: off, the least, nought, the first option, nothing; and for
        // a day nobody has picked, unknown.
        let initial: Vec<Option<Typed>> = made
            .iter()
            .map(|one| match &one.role {
                Role::Value { initial } => initial.clone(),
                _ => None,
            })
            .collect();
        assert_eq!(
            initial,
            [
                Some(Typed::Bool(false)),
                Some(Typed::Number(0.0)),
                Some(Typed::Number(0.0)),
                Some(Typed::Text("home".into())),
                Some(Typed::Text(String::new())),
                None,
                None,
                None,
                Some(Typed::Text("06:45:00".into())),
            ]
        );
    }

    #[test]
    fn a_helper_holds_only_what_it_can_be() {
        let made = all(&settings(
            r#"
            [numbers.evening]
            name = "Evening brightness"
            min = 0
            max = 100
            [selects.mode]
            name = "House mode"
            options = ["home", "away"]
            "#,
        ))
        .expect("made");
        assert!(made[0].holding(&Typed::Number(40.0)).is_some());
        // Kept from before its range was narrowed, or its option taken away.
        assert!(made[0].holding(&Typed::Number(140.0)).is_none());
        assert!(made[0].holding(&Typed::Text("bright".into())).is_none());
        assert!(made[1].holding(&Typed::Text("away".into())).is_some());
        assert!(made[1].holding(&Typed::Text("asleep".into())).is_none());
    }

    #[test]
    fn two_helpers_that_would_be_one_entity_are_refused_by_name() {
        let error = all(&settings(
            r#"
            [numbers.level]
            name = "Level"
            min = 0
            max = 10
            [counters.level]
            name = "Level count"
            "#,
        ))
        .err()
        .expect("refused")
        .to_string();
        assert!(error.contains("`number.level`"), "{error}");
        assert!(
            error.contains("number-level") && error.contains("counter-level"),
            "{error}"
        );
    }

    /// Wall switches driving lamps are lights: in a group of lights, as a light, and a mould
    /// risk beside them is a humidity in %.
    #[test]
    fn a_switch_shown_as_a_light_joins_a_light_group_and_a_mould_risk_is_a_sensor() {
        let made = all(&settings(
            r#"
            [switch_as.hall_lamp]
            name = "Hall lamp"
            switch = "switch.hall_wall_channel_1"
            as = "light"
            [groups.downstairs]
            name = "Downstairs lights"
            kind = "light"
            members = ["light.hall_lamp", "light.lounge"]
            [mould_risk.bedroom_wall]
            name = "Bedroom wall"
            indoor_temperature = "sensor.bedroom_temperature"
            indoor_humidity = "sensor.bedroom_humidity"
            outdoor_temperature = "sensor.outside_temperature"
            calibration_factor = 2.0
            "#,
        ))
        .expect("all three");
        let ids: Vec<String> = made.iter().map(Made::entity_id).collect();
        for id in ["light.hall_lamp", "light.downstairs", "sensor.bedroom_wall"] {
            assert!(ids.iter().any(|made| made == id), "{id} in {ids:?}");
        }
        // The shown light is in the switch's room; nothing else follows one.
        for made in &made {
            let room_of = made.description.room_of.as_ref().map(ToString::to_string);
            let expected = (made.entity_id() == "light.hall_lamp")
                .then(|| "switch.hall_wall_channel_1".to_owned());
            assert_eq!(room_of, expected, "{}", made.entity_id());
        }
        let risk = HelperKind::of_table("mould_risk").expect("a kind");
        let id = ObjectId::try_from("wall").expect("valid");
        let wrong = serde_json::json!({
            "name": "Wall",
            "indoor_temperature": "sensor.t",
            "indoor_humidity": "sensor.h",
            "outdoor_temperature": "sensor.o",
            "calibration_factor": 0.5
        });
        let error = risk.check(&id, &wrong).expect_err("refused");
        assert!(
            error.contains("`wall`") && error.contains("calibration_factor"),
            "{error}"
        );
        let (kind, of, main) = HelperKind::of_unique("mouldrisk-wall").expect("a helper");
        assert_eq!((kind.table, of, main), ("mould_risk", "wall", true));
    }

    /// A made-up home: two valves, a room sensor and a boiler. A call to the boiler switches it.
    #[derive(Debug)]
    struct FakeHome {
        states: std::sync::Mutex<BTreeMap<EntityId, EntityState>>,
        changes: std::sync::Mutex<Vec<tokio::sync::mpsc::UnboundedSender<Change>>>,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl FakeHome {
        fn new() -> std::sync::Arc<Self> {
            let home = std::sync::Arc::new(Self {
                states: Default::default(),
                changes: Default::default(),
                calls: Default::default(),
            });
            home.valve("climate.cold", "heating");
            home.valve("climate.warm", "idle");
            home.say(
                "sensor.room",
                serde_json::json!({"kind": "sensor", "value": 20.0}),
            );
            home.say(
                "switch.boiler",
                serde_json::json!({"kind": "switch", "on": false}),
            );
            home
        }

        fn valve(&self, id: &str, action: &str) {
            self.say(
                id,
                serde_json::json!({"kind": "climate", "hvac_mode": "heat", "hvac_action": action,
                    "current_temperature": 20.0, "target_temperature": 20.0}),
            );
        }

        fn say(&self, id: &str, state: serde_json::Value) {
            let at = now();
            let state: EntityState = serde_json::from_value(serde_json::json!({
                "entity_id": id, "availability": "available", "state": state,
                "last_changed": at, "last_updated": at, "last_reported": at,
                "context": {"id": "01K5B2Q9A1B2C3D4E5F6G7H8J9", "origin": {"type": "system"}},
            }))
            .expect("a state");
            self.states
                .lock()
                .expect("states")
                .insert(state.entity_id.clone(), state.clone());
            self.tell(Change::State(Box::new(state)));
        }

        fn remove(&self, id: &str) {
            let id = EntityId::try_from(id).expect("valid");
            self.states.lock().expect("states").remove(&id);
            self.tell(Change::Removed(id));
        }

        fn tell(&self, change: Change) {
            for listener in self.changes.lock().expect("changes").iter() {
                let _ = listener.send(change.clone());
            }
        }

        fn boiler_on(&self) -> bool {
            let id = EntityId::try_from("switch.boiler").expect("valid");
            matches!(
                &self.states.lock().expect("states")[&id].state,
                Some(State::Switch(boiler)) if boiler.on
            )
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
        }
    }

    /// The fake home as the helpers are given it, over what the test keeps hold of.
    #[derive(Debug)]
    struct Given(std::sync::Arc<FakeHome>);

    impl irori_protocol::home::Home for Given {
        fn entities(&self) -> Vec<irori_protocol::types::Entity> {
            let states = self.0.states.lock().expect("states");
            states
                .keys()
                .map(|id| {
                    let capabilities = match id.kind() {
                        irori_protocol::types::EntityKind::Climate => {
                            serde_json::json!(room_thermostat::capabilities())
                        }
                        irori_protocol::types::EntityKind::Sensor => {
                            serde_json::json!({"kind": "sensor", "value_type": "number"})
                        }
                        other => serde_json::json!({"kind": other.domain()}),
                    };
                    serde_json::from_value(serde_json::json!({
                        "id": id, "protocol": "demo", "unique_id": id.as_str().replace('.', "-"),
                        "name": "Valve",
                        "capabilities": capabilities,
                    }))
                    .expect("an entity")
                })
                .collect()
        }

        fn states(&self) -> Vec<EntityState> {
            self.0
                .states
                .lock()
                .expect("states")
                .values()
                .cloned()
                .collect()
        }

        fn watch(&self) -> tokio::sync::mpsc::UnboundedReceiver<Change> {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            self.0.changes.lock().expect("changes").push(tx);
            rx
        }

        fn history(&self, _: &EntityId, _: Timestamp) -> Vec<EntityState> {
            Vec::new()
        }

        fn place(&self) -> irori_protocol::types::HomeSettings {
            Default::default()
        }

        fn call(
            &self,
            entity_id: EntityId,
            action: String,
            _: serde_json::Map<String, serde_json::Value>,
            _: Option<ContextId>,
        ) -> irori_protocol::home::Answer {
            let home = std::sync::Arc::clone(&self.0);
            Box::pin(async move {
                home.calls
                    .lock()
                    .expect("calls")
                    .push(format!("{entity_id} {action}"));
                if entity_id.as_str() == "switch.boiler" {
                    let on = action == "turn_on";
                    home.say(
                        "switch.boiler",
                        serde_json::json!({"kind": "switch", "on": on}),
                    );
                }
                Ok(())
            })
        }
    }

    type Kept = std::sync::Arc<std::sync::Mutex<BTreeMap<String, serde_json::Value>>>;

    /// The helpers running with these settings, with storage that outlives them.
    fn start(
        text: &str,
        home: &std::sync::Arc<FakeHome>,
        kept: &Kept,
    ) -> tokio::task::JoinHandle<()> {
        use irori_protocol::host::Op;
        let (mut ctx, end) = irori_protocol::host::connect();
        ctx.give_home(std::sync::Arc::new(Given(std::sync::Arc::clone(home))));
        let settings = settings(text);
        let kept = std::sync::Arc::clone(kept);
        tokio::spawn(async move {
            // All of it kept: the helpers stop once nobody is left to call them.
            let mut end = end;
            let core = async {
                while let Some(op) = end.ops.recv().await {
                    match op {
                        Op::Load(key, reply) => {
                            let value = kept.lock().expect("kept").get(&key).cloned();
                            let _ = reply.send(Ok(value));
                        }
                        Op::Store(key, value, reply) => {
                            let mut kept = kept.lock().expect("kept");
                            match value {
                                Some(value) => kept.insert(key, value),
                                None => kept.remove(&key),
                            };
                            let _ = reply.send(Ok(()));
                        }
                        Op::DescribeEntity(_, reply) | Op::RemoveEntity(_, reply) => {
                            let _ = reply.send(Ok(()));
                        }
                        other => panic!("not expected: {other:?}"),
                    }
                }
            };
            tokio::select! {
                ended = run(settings, ctx) => ended.expect("they run"),
                () = core => {}
            }
        })
    }

    async fn until(what: &str, check: impl Fn() -> bool) {
        for _ in 0..500 {
            if check() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    const COLD: &str = r#"
        [room_thermostats.cold]
        name = "Cold room"
        valves = ["climate.cold"]
        room_temperature = "sensor.room"
        heater = "switch.boiler"
    "#;
    const WARM: &str = r#"
        [room_thermostats.warm]
        name = "Warm room"
        valves = ["climate.warm"]
        room_temperature = "sensor.room"
        heater = "switch.boiler"
    "#;

    /// The boiler of two rooms goes on for the cold one and is left on by the satisfied one;
    /// with the cold room's thermostat deleted, the other turns it off; and with the last one
    /// deleted while it is on, the helpers turn it off once, then leave it to people.
    #[tokio::test]
    async fn a_shared_boiler_and_the_last_thermostat_deleted() {
        let (home, kept) = (FakeHome::new(), Kept::default());
        let both = format!("{COLD}{WARM}");
        let running = start(&both, &home, &kept);
        until("the boiler to go on", || home.boiler_on()).await;
        // The satisfied room hears that the boiler is on, and reports of its own.
        home.valve("climate.warm", "idle");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(home.calls(), ["switch.boiler turn_on"]);
        running.abort();
        let _ = running.await;

        let running = start(WARM, &home, &kept);
        until("the warm room to turn it off", || !home.boiler_on()).await;
        running.abort();
        let _ = running.await;

        let running = start(COLD, &home, &kept);
        until("the boiler to go on", || home.boiler_on()).await;
        running.abort();
        let _ = running.await;

        // No thermostat at all.
        let running = start("", &home, &kept);
        until("the boiler to be let go of", || !home.boiler_on()).await;
        until("it to be forgotten", || {
            kept.lock().expect("kept").get(HEATERS) == Some(&serde_json::json!([]))
        })
        .await;
        running.abort();
        let _ = running.await;

        // A person turns it on later, and the helpers starting again leave it.
        home.say(
            "switch.boiler",
            serde_json::json!({"kind": "switch", "on": true}),
        );
        let _running = start("", &home, &kept);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(home.boiler_on());
    }

    /// A valve removed from the home while it says it is heating asks for nothing any more.
    #[tokio::test]
    async fn the_last_valve_removed_no_longer_holds_the_boiler_on() {
        let (home, kept) = (FakeHome::new(), Kept::default());
        home.say(
            "switch.boiler",
            serde_json::json!({"kind": "switch", "on": true}),
        );
        let _running = start(COLD, &home, &kept);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            home.calls().is_empty(),
            "on, as the valve asks: {:?}",
            home.calls()
        );
        home.remove("climate.cold");
        until("the boiler to go off", || !home.boiler_on()).await;
        assert_eq!(home.calls(), ["switch.boiler turn_off"]);
    }

    #[test]
    fn a_valve_is_in_one_room_thermostat_and_a_heater_in_any() {
        assert!(all(&settings(&format!("{COLD}{WARM}"))).is_ok());
        let both = format!("{COLD}{}", WARM.replace("climate.warm", "climate.cold"));
        let why = all(&settings(&both))
            .err()
            .expect("one valve twice")
            .to_string();
        assert!(
            why.contains("climate.cold is in two room thermostats, `cold` and `warm`"),
            "{why}"
        );
    }

    /// The core refuses an entity of a kind the manifest doesn't list, and the helpers with
    /// it: every kind a helper can be is listed.
    #[test]
    fn every_kind_a_helper_can_be_is_in_the_manifest() {
        let manifest: toml::Value = toml::from_str(Helpers::MANIFEST).expect("the manifest");
        let listed: Vec<&str> = manifest["contributes"]["protocol"][0]["entity_kinds"]
            .as_array()
            .expect("entity_kinds")
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        let made = all(&settings(
            r#"
            [switch_as.a]
            name = "A"
            switch = "switch.a"
            as = "light"
            [switch_as.b]
            name = "B"
            switch = "switch.b"
            as = "fan"
            [switch_as.c]
            name = "C"
            switch = "switch.c"
            as = "cover"
            [switch_as.d]
            name = "D"
            switch = "switch.d"
            as = "valve"
            [switch_as.e]
            name = "E"
            switch = "switch.e"
            as = "lock"
            [switch_as.f]
            name = "F"
            switch = "switch.f"
            as = "siren"
            [room_thermostats.g]
            name = "G"
            valves = ["climate.valve"]
            room_temperature = "sensor.room"
            "#,
        ))
        .expect("all of them");
        for one in &made {
            let kind = one.description.kind();
            assert!(
                listed.contains(&kind.domain()),
                "{kind} is not in entity_kinds"
            );
        }
    }

    #[test]
    fn a_range_that_makes_no_sense_names_its_helper() {
        let error = all(&settings(
            r#"
            [numbers.level]
            name = "Level"
            min = 10
            max = 1
            "#,
        ))
        .err()
        .expect("refused")
        .to_string();
        assert!(error.starts_with("the number `level`"), "{error}");
    }

    #[test]
    fn one_helper_is_checked_as_it_would_be_written() {
        let id = ObjectId::try_from("movie").expect("valid");
        let button = HelperKind::of_table("buttons").expect("a kind");
        assert_eq!(
            button.check(&id, &serde_json::json!({"name": "Movie time"})),
            Ok(vec!["button.movie".to_owned(), "event.movie".to_owned()])
        );
        let select = HelperKind::of_table("selects").expect("a kind");
        let wrong = serde_json::json!({"name": "Mode", "options": ["home"], "initial": "away"});
        assert_eq!(
            select.check(&id, &wrong),
            Err("`initial` is not something this choice can be".to_owned())
        );
        let number = HelperKind::of_table("numbers").expect("a kind");
        let error = number
            .check(&id, &serde_json::json!({"name": "Level", "min": 0}))
            .expect_err("no max");
        assert!(error.contains("missing field `max`"), "{error}");
        assert!(HelperKind::of_table("gadgets").is_none());

        // Which helper an entity is, from its unique id.
        let (kind, of, main) = HelperKind::of_unique("pressed-movie").expect("a helper");
        assert_eq!((kind.table, of, main), ("buttons", "movie", false));
        let (kind, of, main) = HelperKind::of_unique("counter-rings-2").expect("a helper");
        assert_eq!((kind.table, of, main), ("counters", "rings-2", true));
        assert!(HelperKind::of_unique("hub-cpu").is_none());
    }

    #[test]
    fn a_value_is_kept_under_its_helpers_own_key() {
        assert_eq!(value_key("toggle-guests_over"), "toggle.guests_over");
        assert_eq!(value_key("number-up-down"), "number.up-down");
    }
}
