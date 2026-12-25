//! What differs from one entity kind to the next. Each kind has its own file with its
//! capabilities, state, and service data, and everything about them: its checks, its primary
//! value, its toggle, the data its services take. This module only hands each question to the
//! kind, through the tagged enums ([`Capabilities`], [`State`], [`Service`]).
//!
//! Adding a kind: a file here, then a variant in [`EntityKind`], [`Capabilities`], [`State`],
//! [`Service`] and [`ServiceName`]. The compiler lists every `match` that has to answer for it,
//! and each answer is one line calling into the kind's file. A cover and a valve share
//! [`opening`]; a kind like another one shares that way rather than being cast into it.

pub(crate) mod alarm_control_panel;
pub(crate) mod binary_sensor;
pub(crate) mod button;
pub(crate) mod calendar;
pub(crate) mod camera;
pub(crate) mod climate;
pub(crate) mod cover;
pub(crate) mod device_tracker;
pub(crate) mod event;
pub(crate) mod fan;
pub(crate) mod humidifier;
pub(crate) mod image;
pub(crate) mod lawn_mower;
pub(crate) mod light;
pub(crate) mod lock;
pub(crate) mod media_player;
pub(crate) mod moment;
pub(crate) mod notify;
pub(crate) mod number;
pub(crate) mod opening;
pub(crate) mod remote;
pub(crate) mod scene;
pub(crate) mod schedule;
pub(crate) mod select;
pub(crate) mod sensor;
pub(crate) mod siren;
pub(crate) mod switch;
pub(crate) mod text;
pub mod timer;
pub(crate) mod todo;
pub(crate) mod update;
pub(crate) mod vacuum;
pub(crate) mod valve;
pub(crate) mod water_heater;
pub(crate) mod weather;

use crate::{Capabilities, EntityKind, InvariantError, Service, ServiceName, State};

use self::alarm_control_panel::ALARM_STATES;
use std::borrow::Cow;

use self::climate::CLIMATE_MODES;
use self::lock::LOCK_STATES;
use self::media_player::PLAYBACK_STATES;
use self::opening::{OPEN_STATES, OpeningCommand};
use self::sensor::SensorValueType;

/// Reads a device class (or another name-only enum) by its Home Assistant name, which is also
/// Irori's spelling. `None` for a name Irori doesn't have, which a protocol leaves absent rather
/// than guessing.
pub(crate) fn from_ha<T: serde::de::DeserializeOwned>(name: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(name.to_owned())).ok()
}

/// The mode `turn_on` puts something with `modes` in: the one it was in `last` if that wasn't
/// `off` and it still has it, otherwise its first mode that isn't `off`. `None` when every mode is
/// `off`. A thermostat's and a water heater's, for the core and for protocols that remember.
pub fn mode_to_turn_on<M: Clone + PartialEq>(modes: &[M], off: M, last: Option<M>) -> Option<M> {
    last.filter(|mode| *mode != off && modes.contains(mode))
        .or_else(|| modes.iter().find(|mode| **mode != off).cloned())
}

/// An entity's value the way automations see it: what `on()`, `num()` and `text()` read, and
/// what a state trigger's `to` is compared with (`docs/specs/rules.md` §5.1). Each kind has one,
/// its *primary* value: a light's `on`, a sensor's reading.
#[derive(Debug, Clone, PartialEq)]
pub enum Typed {
    Bool(bool),
    Number(f64),
    Text(String),
}

impl Typed {
    pub fn shape(&self) -> ValueShape {
        match self {
            Self::Bool(_) => ValueShape::Bool,
            Self::Number(_) => ValueShape::Number,
            Self::Text(_) => ValueShape::Text,
        }
    }

    /// As plain JSON: `true`, `21.5`, `"rinse"`.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Bool(on) => serde_json::Value::Bool(*on),
            Self::Number(n) => serde_json::json!(n),
            Self::Text(text) => serde_json::Value::String(text.clone()),
        }
    }
}

/// Which of the three a [`Typed`] value is, known from the registry before any value arrives,
/// so rules can be checked when they're saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueShape {
    Bool,
    Number,
    Text,
}

/// A value an entity has beside its primary one: a blind's `position`, a thermostat's
/// `current_temperature`. Automations read it by name, `num(id, 'position')`
/// (`docs/specs/rules.md` §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub name: &'static str,
    pub shape: ValueShape,
}

impl Field {
    pub(crate) const fn bool(name: &'static str) -> Self {
        Self {
            name,
            shape: ValueShape::Bool,
        }
    }

    pub(crate) const fn number(name: &'static str) -> Self {
        Self {
            name,
            shape: ValueShape::Number,
        }
    }

    pub(crate) const fn text(name: &'static str) -> Self {
        Self {
            name,
            shape: ValueShape::Text,
        }
    }
}

/// A name-only enum as the text it's written as: a fan's `forward`, a thermostat's `heating`.
pub(crate) fn named<T: serde::Serialize>(value: &T) -> Option<Typed> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => Some(Typed::Text(name)),
        _ => None,
    }
}

/// Whether a service takes `data`, and whether it can do without.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Data {
    /// Refused: `switch.turn_on`.
    None,
    /// Taken, all of it optional: `light.turn_on`.
    Optional,
    /// Has a field that has to be there: a number's `value`.
    Required,
}

/// `data` as the data `T` of service `name`, with a message naming the service when it isn't.
pub(crate) fn parse<T: serde::de::DeserializeOwned>(
    name: ServiceName,
    data: serde_json::Map<String, serde_json::Value>,
) -> Result<T, InvariantError> {
    serde_json::from_value(serde_json::Value::Object(data))
        .map_err(|e| InvariantError(format!("`{name}` data: {e}")))
}

/// A kind's file was asked to build another kind's service: a slip in this module's dispatch.
pub(crate) fn not_mine(name: ServiceName) -> InvariantError {
    InvariantError(format!("`{name}` is not a {} service", name.kind()))
}

/// The toggle of a kind whose primary value is on or off.
pub(crate) fn on_off_toggle(
    current: Option<&Typed>,
    turn_on: ServiceName,
    turn_off: ServiceName,
) -> ServiceName {
    if matches!(current, Some(Typed::Bool(true))) {
        turn_off
    } else {
        turn_on
    }
}

impl EntityKind {
    /// Whether every report is something happening, even one identical to the last: two
    /// `double` presses of a remote are two presses (`docs/specs/entities.md` §5.3).
    pub fn counts_every_report(self) -> bool {
        matches!(self, Self::Event)
    }

    /// Whether any command to an entity of this kind changes how the home is set up, so that
    /// only an owner may send it: an update replaces the software and the firmware the home
    /// runs on (`docs/specs/access.md` §2.1). The one place that says so, for a command sent
    /// from the page and for a flow that is saved.
    pub fn commands_need_owner(self) -> bool {
        matches!(self, Self::Update)
    }

    /// The standard services for this kind (`docs/specs/protocols.md` §7.1).
    pub fn services(self) -> impl Iterator<Item = ServiceName> {
        ServiceName::ALL
            .iter()
            .copied()
            .filter(move |name| name.kind() == self)
    }

    /// Whether anything can be asked of it: a light or switch can, a sensor only reports.
    pub fn has_services(self) -> bool {
        self.services().next().is_some()
    }

    /// The service a `toggle` on this kind resolves to, from the value it has (or was last told
    /// to have). `None` for kinds that can't be toggled.
    pub fn toggle(self, current: Option<&Typed>) -> Option<ServiceName> {
        Some(match self {
            Self::Light => light::toggle(current),
            Self::Switch => switch::toggle(current),
            Self::Fan => fan::toggle(current),
            Self::Siren => siren::toggle(current),
            Self::Humidifier => humidifier::toggle(current),
            Self::Climate => climate::toggle(current),
            Self::WaterHeater => water_heater::toggle(current),
            Self::Lock => lock::toggle(current),
            Self::Camera => camera::toggle(current),
            Self::Remote => remote::toggle(current),
            Self::Cover | Self::Valve => OpeningCommand::toggle_service(self, current),
            Self::Sensor
            | Self::BinarySensor
            | Self::Number
            | Self::Select
            | Self::Text
            | Self::Button
            | Self::Event
            | Self::MediaPlayer
            | Self::Update
            | Self::AlarmControlPanel
            | Self::Date
            | Self::Time
            | Self::Datetime
            | Self::Vacuum
            | Self::LawnMower
            | Self::Scene
            | Self::DeviceTracker
            | Self::Timer
            | Self::Schedule
            | Self::Image
            | Self::Notify
            | Self::Weather
            | Self::Calendar
            | Self::Todo => return None,
        })
    }
}

impl Capabilities {
    /// The shape of this entity's primary value, or `None` when it has none (a button).
    pub fn primary_shape(&self) -> Option<ValueShape> {
        Some(match self {
            Self::Light(_)
            | Self::Switch(_)
            | Self::BinarySensor(_)
            | Self::Fan(_)
            | Self::Siren(_)
            | Self::Humidifier(_)
            | Self::Update(_)
            | Self::DeviceTracker(_)
            | Self::Schedule(_)
            | Self::Remote(_)
            | Self::Calendar(_) => ValueShape::Bool,
            Self::Number(_) | Self::Todo(_) => ValueShape::Number,
            Self::Select(_)
            | Self::Text(_)
            | Self::Event(_)
            | Self::Cover(_)
            | Self::Valve(_)
            | Self::Lock(_)
            | Self::Climate(_)
            | Self::WaterHeater(_)
            | Self::MediaPlayer(_)
            | Self::AlarmControlPanel(_)
            | Self::Date(_)
            | Self::Time(_)
            | Self::Datetime(_)
            | Self::Vacuum(_)
            | Self::LawnMower(_)
            | Self::Timer(_)
            | Self::Camera(_)
            | Self::Weather(_) => ValueShape::Text,
            Self::Sensor(sensor) => match sensor.value_type {
                SensorValueType::Number => ValueShape::Number,
                SensorValueType::Text => ValueShape::Text,
            },
            Self::Button(_) | Self::Scene(_) | Self::Image(_) | Self::Notify(_) => return None,
        })
    }

    /// Every text its primary value can be, when that's a fixed list. Rules check the text
    /// they compare against it, and the editor offers it.
    pub fn text_options(&self) -> Option<Cow<'_, [String]>> {
        let fixed: &[String] = match self {
            Self::Sensor(sensor) if !sensor.options.is_empty() => &sensor.options,
            Self::Select(select) => &select.options,
            Self::Event(event) => &event.event_types,
            Self::Cover(_) | Self::Valve(_) => &OPEN_STATES,
            Self::Lock(_) => &LOCK_STATES,
            Self::Climate(_) => &CLIMATE_MODES,
            // Home Assistant's modes, and any of the heater's own.
            Self::WaterHeater(caps) => return Some(water_heater::text_options(caps)),
            Self::MediaPlayer(_) => &PLAYBACK_STATES,
            Self::AlarmControlPanel(_) => &ALARM_STATES,
            Self::Timer(_) => &timer::STATUSES,
            Self::LawnMower(_) => &lawn_mower::ACTIVITIES,
            Self::Vacuum(_) => &vacuum::ACTIVITIES,
            Self::Camera(_) => &camera::CAMERA_STATES,
            Self::Weather(_) => &weather::CONDITIONS,
            _ => return None,
        };
        Some(Cow::Borrowed(fixed))
    }

    /// The values this entity has beside its primary one, by name. A field is listed when the
    /// entity can have it; whether it has said it yet is [`State::field`]'s to answer.
    pub fn fields(&self) -> Vec<Field> {
        match self {
            Self::Light(caps) => light::fields(caps),
            Self::Fan(caps) => fan::fields(caps),
            Self::Cover(caps) => cover::fields(caps),
            Self::Valve(caps) => valve::fields(caps),
            Self::Climate(caps) => climate::fields(caps),
            Self::Humidifier(caps) => humidifier::fields(caps),
            Self::WaterHeater(caps) => water_heater::fields(caps),
            Self::MediaPlayer(caps) => media_player::fields(caps),
            Self::Update(caps) => update::fields(caps),
            Self::Timer(caps) => timer::fields(caps),
            Self::DeviceTracker(caps) => device_tracker::fields(caps),
            Self::Schedule(caps) => schedule::fields(caps),
            Self::Vacuum(caps) => vacuum::fields(caps),
            Self::Camera(caps) => camera::fields(caps),
            Self::Remote(caps) => remote::fields(caps),
            Self::Weather(_) => weather::fields(),
            Self::Calendar(_) => calendar::fields(),
            Self::Switch(_)
            | Self::Sensor(_)
            | Self::BinarySensor(_)
            | Self::Number(_)
            | Self::Select(_)
            | Self::Text(_)
            | Self::Button(_)
            | Self::Event(_)
            | Self::Lock(_)
            | Self::Siren(_)
            | Self::AlarmControlPanel(_)
            | Self::Date(_)
            | Self::Time(_)
            | Self::Datetime(_)
            | Self::LawnMower(_)
            | Self::Scene(_)
            | Self::Image(_)
            | Self::Notify(_)
            | Self::Todo(_) => Vec::new(),
        }
    }

    /// The shape of the field `name`, or `None` when this entity has no such field.
    pub fn field_shape(&self, name: &str) -> Option<ValueShape> {
        self.fields()
            .into_iter()
            .find(|field| field.name == name)
            .map(|field| field.shape)
    }

    /// Whether a reported state is one this entity can be in. `Err` says why not, as the end
    /// of a sentence about the report ("it isn't dimmable").
    pub fn fits(&self, state: &State) -> Result<(), String> {
        match (self, state) {
            (caps, state) if caps.kind() != state.kind() => Err(format!(
                "it is a {}, but the report is for a {}",
                caps.kind(),
                state.kind()
            )),
            (Self::Light(caps), State::Light(light)) => light::fits(caps, light),
            (Self::Sensor(caps), State::Sensor(sensor)) => sensor::fits(caps, sensor),
            (Self::Number(caps), State::Number(state)) => number::fits(caps, state),
            (Self::Select(caps), State::Select(state)) => select::fits(caps, state),
            (Self::Text(caps), State::Text(state)) => text::fits(caps, state),
            (Self::Event(caps), State::Event(state)) => event::fits(caps, state),
            (Self::Cover(caps), State::Cover(state)) => cover::fits(caps, state),
            (Self::Fan(caps), State::Fan(state)) => fan::fits(caps, state),
            (Self::Valve(caps), State::Valve(state)) => valve::fits(caps, state),
            (Self::Climate(caps), State::Climate(state)) => climate::fits(caps, state),
            (Self::Humidifier(caps), State::Humidifier(state)) => humidifier::fits(caps, state),
            (Self::WaterHeater(caps), State::WaterHeater(state)) => water_heater::fits(caps, state),
            (Self::MediaPlayer(caps), State::MediaPlayer(state)) => media_player::fits(caps, state),
            (Self::Vacuum(caps), State::Vacuum(state)) => vacuum::fits(caps, state),
            (Self::Camera(caps), State::Camera(state)) => camera::fits(caps, state),
            _ => Ok(()),
        }
    }

    /// Whether this entity can do what a service asks. `Err` says what it can't, after the
    /// entity's name ("isn't dimmable").
    pub fn supports(&self, service: &Service) -> Result<(), String> {
        let name = service.name();
        if name.kind() != self.kind() {
            return Err(format!(
                "is a {}; `{name}` is for a {}",
                self.kind(),
                name.kind()
            ));
        }
        match self {
            Self::Light(caps) => light::supports_service(caps, service),
            Self::Number(caps) => number::supports_service(caps, service),
            Self::Select(caps) => select::supports_service(caps, service),
            Self::Text(caps) => text::supports_service(caps, service),
            Self::Cover(caps) => cover::supports_service(caps, service),
            Self::Valve(caps) => valve::supports_service(caps, service),
            Self::Siren(caps) => siren::supports_service(caps, service),
            Self::Lock(caps) => lock::supports_service(caps, service),
            Self::Fan(caps) => fan::supports_service(caps, service),
            Self::Climate(caps) => climate::supports_service(caps, service),
            Self::WaterHeater(caps) => water_heater::supports_service(caps, service),
            Self::Humidifier(caps) => humidifier::supports_service(caps, service),
            Self::MediaPlayer(caps) => media_player::supports_service(caps, service),
            Self::Update(caps) => update::supports_service(caps, service),
            Self::Timer(caps) => timer::supports_service(caps, service),
            Self::LawnMower(caps) => lawn_mower::supports_service(caps, service),
            Self::Vacuum(caps) => vacuum::supports_service(caps, service),
            Self::Camera(caps) => camera::supports_service(caps, service),
            Self::AlarmControlPanel(caps) => alarm_control_panel::supports_service(caps, service),
            Self::Notify(caps) => notify::supports_service(caps, service),
            Self::Remote(caps) => remote::supports_service(caps, service),
            Self::Todo(caps) => todo::supports_service(caps, service),
            Self::Switch(_) | Self::Button(_) | Self::Scene(_) => Ok(()),
            // Any day, time or moment that exists is one it can be set to.
            Self::Date(_) | Self::Time(_) | Self::Datetime(_) => Ok(()),
            Self::Sensor(_)
            | Self::BinarySensor(_)
            | Self::Event(_)
            | Self::DeviceTracker(_)
            | Self::Schedule(_)
            | Self::Image(_)
            | Self::Weather(_)
            | Self::Calendar(_) => Ok(()),
        }
    }
}

impl State {
    /// The value automations compare: `on` for the on/off kinds, the reading for a sensor.
    pub fn primary(&self) -> Typed {
        match self {
            Self::Light(state) => light::primary(state),
            Self::Switch(state) => switch::primary(state),
            Self::BinarySensor(state) => binary_sensor::primary(state),
            Self::Fan(state) => fan::primary(state),
            Self::Siren(state) => siren::primary(state),
            Self::Humidifier(state) => humidifier::primary(state),
            Self::MediaPlayer(state) => media_player::primary(state),
            Self::Update(state) => update::primary(state),
            Self::Number(state) => number::primary(state),
            Self::Select(state) => select::primary(state),
            Self::Text(state) => text::primary(state),
            Self::Event(state) => event::primary(state),
            Self::Cover(state) => cover::primary(state),
            Self::Valve(state) => valve::primary(state),
            Self::Lock(state) => lock::primary(state),
            Self::Timer(state) => timer::primary(state),
            Self::DeviceTracker(state) => device_tracker::primary(state),
            Self::Schedule(state) => schedule::primary(state),
            Self::LawnMower(state) => lawn_mower::primary(state),
            Self::Vacuum(state) => vacuum::primary(state),
            Self::Camera(state) => camera::primary(state),
            Self::AlarmControlPanel(state) => alarm_control_panel::primary(state),
            Self::Date(state) => moment::date_primary(state),
            Self::Time(state) => moment::time_primary(state),
            Self::Datetime(state) => moment::datetime_primary(state),
            Self::Climate(state) => climate::primary(state),
            Self::WaterHeater(state) => water_heater::primary(state),
            Self::Sensor(state) => sensor::primary(state),
            Self::Remote(state) => remote::primary(state),
            Self::Weather(state) => weather::primary(state),
            Self::Calendar(state) => calendar::primary(state),
            Self::Todo(state) => todo::primary(state),
        }
    }

    /// The field `name` as it is now. `None` when this kind has no such field, or the entity
    /// hasn't said it.
    pub fn field(&self, name: &str) -> Option<Typed> {
        match self {
            Self::Light(state) => light::field(state, name),
            Self::Fan(state) => fan::field(state, name),
            Self::Cover(state) => cover::field(state, name),
            Self::Valve(state) => valve::field(state, name),
            Self::Climate(state) => climate::field(state, name),
            Self::Humidifier(state) => humidifier::field(state, name),
            Self::WaterHeater(state) => water_heater::field(state, name),
            Self::MediaPlayer(state) => media_player::field(state, name),
            Self::Update(state) => update::field(state, name),
            Self::Timer(state) => timer::field(state, name),
            Self::DeviceTracker(state) => device_tracker::field(state, name),
            Self::Schedule(state) => schedule::field(state, name),
            Self::Vacuum(state) => vacuum::field(state, name),
            Self::Camera(state) => camera::field(state, name),
            Self::Remote(state) => remote::field(state, name),
            Self::Weather(state) => weather::field(state, name),
            Self::Calendar(state) => calendar::field(state, name),
            Self::Switch(_)
            | Self::Sensor(_)
            | Self::BinarySensor(_)
            | Self::Number(_)
            | Self::Select(_)
            | Self::Text(_)
            | Self::Event(_)
            | Self::Lock(_)
            | Self::Siren(_)
            | Self::AlarmControlPanel(_)
            | Self::Date(_)
            | Self::Time(_)
            | Self::Datetime(_)
            | Self::LawnMower(_)
            | Self::Todo(_) => None,
        }
    }

    /// A state of `kind` holding `value`, keeping the rest of `previous` (a light keeps its
    /// brightness). `None` if that kind can't hold that value, or needs more than the value to
    /// be made from nothing (a light needs to have reported once).
    pub fn with_primary(kind: EntityKind, previous: Option<&State>, value: &Typed) -> Option<Self> {
        /// The previous state, when it was one of this kind's.
        macro_rules! previous {
            ($variant:ident) => {
                match previous {
                    Some(State::$variant(state)) => Some(state),
                    _ => None,
                }
            };
        }
        Some(match kind {
            EntityKind::Light => State::Light(light::with_primary(previous!(Light), value)?),
            EntityKind::Switch => State::Switch(switch::with_primary(value)?),
            EntityKind::Sensor => State::Sensor(sensor::with_primary(value)?),
            EntityKind::BinarySensor => State::BinarySensor(binary_sensor::with_primary(value)?),
            EntityKind::Number => State::Number(number::with_primary(value)?),
            EntityKind::Select => State::Select(select::with_primary(value)?),
            EntityKind::Text => State::Text(text::with_primary(value)?),
            EntityKind::Event => State::Event(event::with_primary(value)?),
            EntityKind::Lock => State::Lock(lock::with_primary(value)?),
            EntityKind::LawnMower => State::LawnMower(lawn_mower::with_primary(value)?),
            EntityKind::AlarmControlPanel => {
                State::AlarmControlPanel(alarm_control_panel::with_primary(value)?)
            }
            EntityKind::Date => State::Date(moment::date_with_primary(value)?),
            EntityKind::Time => State::Time(moment::time_with_primary(value)?),
            EntityKind::Datetime => State::Datetime(moment::datetime_with_primary(value)?),
            EntityKind::Siren => State::Siren(siren::with_primary(value)?),
            EntityKind::Fan => State::Fan(fan::with_primary(previous!(Fan), value)?),
            EntityKind::Cover => State::Cover(cover::with_primary(previous!(Cover), value)?),
            EntityKind::Valve => State::Valve(valve::with_primary(previous!(Valve), value)?),
            EntityKind::Climate => {
                State::Climate(climate::with_primary(previous!(Climate), value)?)
            }
            EntityKind::WaterHeater => {
                State::WaterHeater(water_heater::with_primary(previous!(WaterHeater), value)?)
            }
            EntityKind::Humidifier => {
                State::Humidifier(humidifier::with_primary(previous!(Humidifier), value)?)
            }
            EntityKind::MediaPlayer => {
                State::MediaPlayer(media_player::with_primary(previous!(MediaPlayer), value)?)
            }
            EntityKind::Update => State::Update(update::with_primary(previous!(Update), value)?),
            EntityKind::Timer => State::Timer(timer::with_primary(previous!(Timer), value)?),
            EntityKind::Schedule => {
                State::Schedule(schedule::with_primary(previous!(Schedule), value)?)
            }
            EntityKind::DeviceTracker => State::DeviceTracker(device_tracker::with_primary(
                previous!(DeviceTracker),
                value,
            )?),
            EntityKind::Vacuum => State::Vacuum(vacuum::with_primary(previous!(Vacuum), value)?),
            EntityKind::Camera => State::Camera(camera::with_primary(previous!(Camera), value)?),
            EntityKind::Remote => State::Remote(remote::with_primary(previous!(Remote), value)?),
            EntityKind::Weather => {
                State::Weather(weather::with_primary(previous!(Weather), value)?)
            }
            EntityKind::Calendar => {
                State::Calendar(calendar::with_primary(previous!(Calendar), value)?)
            }
            EntityKind::Todo => State::Todo(todo::with_primary(previous!(Todo), value)?),
            EntityKind::Button | EntityKind::Scene | EntityKind::Image | EntityKind::Notify => {
                return None;
            }
        })
    }
}

impl Service {
    /// The service `name` with `data`, checked: data a service doesn't take, or data of the
    /// wrong shape, is refused with a message naming the service.
    pub fn from_data(
        name: ServiceName,
        data: serde_json::Map<String, serde_json::Value>,
    ) -> Result<Self, InvariantError> {
        if !name.takes_data() && !data.is_empty() {
            return Err(InvariantError(format!("`{name}` takes no data")));
        }
        let service = match name.kind() {
            EntityKind::Light => light::service(name, data),
            EntityKind::Switch => switch::service(name, data),
            EntityKind::Number => number::service(name, data),
            EntityKind::Select => select::service(name, data),
            EntityKind::Text => text::service(name, data),
            EntityKind::Button => button::service(name, data),
            EntityKind::Scene => scene::service(name, data),
            EntityKind::Cover => cover::service(name, data),
            EntityKind::Valve => valve::service(name, data),
            EntityKind::Lock => lock::service(name, data),
            EntityKind::Timer => timer::service(name, data),
            EntityKind::LawnMower => lawn_mower::service(name, data),
            EntityKind::Vacuum => vacuum::service(name, data),
            EntityKind::Camera => camera::service(name, data),
            EntityKind::AlarmControlPanel => alarm_control_panel::service(name, data),
            EntityKind::Date | EntityKind::Time | EntityKind::Datetime => {
                moment::service(name, data)
            }
            EntityKind::Fan => fan::service(name, data),
            EntityKind::Siren => siren::service(name, data),
            EntityKind::Climate => climate::service(name, data),
            EntityKind::WaterHeater => water_heater::service(name, data),
            EntityKind::Humidifier => humidifier::service(name, data),
            EntityKind::MediaPlayer => media_player::service(name, data),
            EntityKind::Update => update::service(name, data),
            EntityKind::Notify => notify::service(name, data),
            EntityKind::Remote => remote::service(name, data),
            EntityKind::Todo => todo::service(name, data),
            EntityKind::Sensor
            | EntityKind::BinarySensor
            | EntityKind::Event
            | EntityKind::DeviceTracker
            | EntityKind::Schedule
            | EntityKind::Image
            | EntityKind::Weather
            | EntityKind::Calendar => Err(not_mine(name)),
        }?;
        service.validate()?;
        Ok(service)
    }

    /// Its data as a JSON object, or `None` when there's nothing to send (a `turn_on` with
    /// nothing set).
    pub fn data(&self) -> Option<serde_json::Map<String, serde_json::Value>> {
        match serde_json::to_value(self).ok()? {
            serde_json::Value::Object(map) if !map.is_empty() => Some(map),
            _ => None,
        }
    }

    /// Deserialization runs this; call it yourself when building a service in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        match self {
            Self::LightTurnOn(data) => data.validate(),
            Self::NumberSetValue(data) => data.validate(),
            Self::NumberIncrement(data) | Self::NumberDecrement(data) => data.validate(),
            Self::TimerStart(data) => data.validate(),
            Self::TimerChange(data) => data.validate(),
            Self::SirenTurnOn(data) => data.validate(),
            Self::CameraMove(data) => data.validate(),
            Self::ClimateSetTemperature(data) => data.validate(),
            Self::ClimateSetHumidity(data) | Self::HumidifierSetHumidity(data) => data.validate(),
            Self::MediaPlayerVolumeSet(data) => data.validate(),
            Self::MediaPlayerSeek(data) => data.validate(),
            Self::MediaPlayerPlayMedia(data) => data.validate(),
            Self::NotifySendMessage(data) => data.validate(),
            Self::RemoteSendCommand(data) => data.validate(),
            Self::TodoAddItem(data) => data.validate(),
            Self::TodoUpdateItem(data) => data.validate(),
            Self::TodoRemoveItem(data) => data.validate(),
            _ => Ok(()),
        }
    }

    /// The primary value it asks the entity to have, if it asks for one: `turn_on` asks for
    /// `on`. The core remembers it until the device reports, so a `toggle` in between resolves
    /// against what was asked rather than the value that's about to change.
    pub fn asks_for(&self) -> Option<Typed> {
        match self.name().kind() {
            EntityKind::Light => light::asks_for(self),
            EntityKind::Switch => switch::asks_for(self),
            EntityKind::Number => number::asks_for(self),
            EntityKind::Select => select::asks_for(self),
            EntityKind::Text => text::asks_for(self),
            EntityKind::Cover => cover::asks_for(self),
            EntityKind::Valve => valve::asks_for(self),
            EntityKind::Lock => lock::asks_for(self),
            EntityKind::Timer => timer::asks_for(self),
            EntityKind::LawnMower => lawn_mower::asks_for(self),
            EntityKind::Vacuum => vacuum::asks_for(self),
            EntityKind::Camera => camera::asks_for(self),
            EntityKind::AlarmControlPanel => alarm_control_panel::asks_for(self),
            EntityKind::Date | EntityKind::Time | EntityKind::Datetime => moment::asks_for(self),
            EntityKind::Fan => fan::asks_for(self),
            EntityKind::Siren => siren::asks_for(self),
            EntityKind::Climate => climate::asks_for(self),
            EntityKind::WaterHeater => water_heater::asks_for(self),
            EntityKind::Humidifier => humidifier::asks_for(self),
            EntityKind::MediaPlayer => media_player::asks_for(self),
            EntityKind::Update => update::asks_for(self),
            // A press leaves nothing for a toggle to go by.
            EntityKind::Button => None,
            EntityKind::Scene => scene::asks_for(self),
            EntityKind::Notify => notify::asks_for(self),
            EntityKind::Remote => remote::asks_for(self),
            EntityKind::Todo => todo::asks_for(self),
            EntityKind::Sensor
            | EntityKind::BinarySensor
            | EntityKind::Event
            | EntityKind::DeviceTracker
            | EntityKind::Schedule
            | EntityKind::Image
            | EntityKind::Weather
            | EntityKind::Calendar => None,
        }
    }
}

impl ServiceName {
    /// The service of `kind` called `action`: `(Light, "turn_on")` is `light.turn_on`.
    pub fn of(kind: EntityKind, action: &str) -> Option<Self> {
        kind.services().find(|name| name.action() == action)
    }

    /// The part after the dot: `turn_on`.
    pub fn action(self) -> &'static str {
        let name = self.as_str();
        name.split_once('.').map_or(name, |(_, action)| action)
    }

    fn data(self) -> Data {
        match self.kind() {
            EntityKind::Light => light::data_of(self),
            EntityKind::Switch => switch::data_of(self),
            EntityKind::Number => number::data_of(self),
            EntityKind::Select => select::data_of(self),
            EntityKind::Text => text::data_of(self),
            EntityKind::Button => button::data_of(self),
            EntityKind::Scene => scene::data_of(self),
            EntityKind::Cover => cover::data_of(self),
            EntityKind::Valve => valve::data_of(self),
            EntityKind::Lock => lock::data_of(self),
            EntityKind::Timer => timer::data_of(self),
            EntityKind::LawnMower => lawn_mower::data_of(self),
            EntityKind::Vacuum => vacuum::data_of(self),
            EntityKind::Camera => camera::data_of(self),
            EntityKind::AlarmControlPanel => alarm_control_panel::data_of(self),
            EntityKind::Date | EntityKind::Time | EntityKind::Datetime => moment::data_of(self),
            EntityKind::Fan => fan::data_of(self),
            EntityKind::Siren => siren::data_of(self),
            EntityKind::Climate => climate::data_of(self),
            EntityKind::WaterHeater => water_heater::data_of(self),
            EntityKind::Humidifier => humidifier::data_of(self),
            EntityKind::MediaPlayer => media_player::data_of(self),
            EntityKind::Update => update::data_of(self),
            EntityKind::Notify => notify::data_of(self),
            EntityKind::Remote => remote::data_of(self),
            EntityKind::Todo => todo::data_of(self),
            EntityKind::Sensor
            | EntityKind::BinarySensor
            | EntityKind::Event
            | EntityKind::DeviceTracker
            | EntityKind::Schedule
            | EntityKind::Image
            | EntityKind::Weather
            | EntityKind::Calendar => Data::None,
        }
    }

    /// Whether it can't do without `data`: its data has a field that has to be there (a
    /// number's `value`), where a light's `turn_on` has none.
    pub fn requires_data(self) -> bool {
        self.data() == Data::Required
    }

    /// Whether it takes `data`.
    pub fn takes_data(self) -> bool {
        self.data() != Data::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LightTurnOn;

    #[test]
    fn every_service_is_found_by_its_kind_and_action() {
        for name in ServiceName::ALL {
            assert_eq!(ServiceName::of(name.kind(), name.action()), Some(*name));
        }
        assert_eq!(ServiceName::of(EntityKind::Sensor, "turn_on"), None);
        assert!(!EntityKind::BinarySensor.has_services());
    }

    /// The schema requires `data` exactly where Rust can't do without it.
    #[test]
    fn a_service_requires_data_only_when_it_has_a_field_that_must_be_there() {
        for name in ServiceName::ALL {
            let without = Service::from_data(*name, serde_json::Map::new());
            assert_eq!(without.is_err(), name.requires_data(), "{name}");
        }
    }

    #[test]
    fn data_a_service_does_not_take_is_refused() {
        let mut data = serde_json::Map::new();
        data.insert("brightness".into(), serde_json::json!(5));
        let refused = Service::from_data(ServiceName::SwitchTurnOn, data.clone());
        assert!(refused.is_err_and(|e| e.to_string() == "`switch.turn_on` takes no data"));
        let light = Service::from_data(ServiceName::LightTurnOn, data).expect("valid");
        assert_eq!(
            light.data().and_then(|d| d.get("brightness").cloned()),
            Some(5.into())
        );
        assert_eq!(Service::LightTurnOn(LightTurnOn::default()).data(), None);
    }

    #[test]
    fn a_kinds_primary_value_round_trips_through_with_primary() {
        for (kind, value) in [
            (EntityKind::Switch, Typed::Bool(true)),
            (EntityKind::BinarySensor, Typed::Bool(false)),
            (EntityKind::Sensor, Typed::Number(21.5)),
            (EntityKind::Sensor, Typed::Text("rinse".into())),
        ] {
            let state = State::with_primary(kind, None, &value).expect("holds it");
            assert_eq!(state.primary(), value);
        }
        // A light keeps everything but `on`, so it has to have reported once.
        assert_eq!(
            State::with_primary(EntityKind::Light, None, &Typed::Bool(true)),
            None
        );
        assert_eq!(
            State::with_primary(EntityKind::Switch, None, &Typed::Number(1.0)),
            None
        );
    }
}
