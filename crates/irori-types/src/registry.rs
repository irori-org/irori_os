//! The registry: what exists in the home and what it can do. Changes rarely.
//! See `docs/specs/entities.md` §4.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::kinds::alarm_control_panel::AlarmCapabilities;
use crate::kinds::binary_sensor::BinarySensorCapabilities;
use crate::kinds::button::ButtonCapabilities;
use crate::kinds::calendar::CalendarCapabilities;
use crate::kinds::camera::CameraCapabilities;
use crate::kinds::climate::ClimateCapabilities;
use crate::kinds::cover::CoverCapabilities;
use crate::kinds::device_tracker::TrackerCapabilities;
use crate::kinds::event::EventCapabilities;
use crate::kinds::fan::FanCapabilities;
use crate::kinds::humidifier::HumidifierCapabilities;
use crate::kinds::image::ImageCapabilities;
use crate::kinds::lawn_mower::LawnMowerCapabilities;
use crate::kinds::light::LightCapabilities;
use crate::kinds::lock::LockCapabilities;
use crate::kinds::media_player::MediaPlayerCapabilities;
use crate::kinds::moment::MomentCapabilities;
use crate::kinds::notify::NotifyCapabilities;
use crate::kinds::number::NumberCapabilities;
use crate::kinds::remote::RemoteCapabilities;
use crate::kinds::scene::SceneCapabilities;
use crate::kinds::schedule::ScheduleCapabilities;
use crate::kinds::select::SelectCapabilities;
use crate::kinds::sensor::SensorCapabilities;
use crate::kinds::siren::SirenCapabilities;
use crate::kinds::switch::SwitchCapabilities;
use crate::kinds::text::TextCapabilities;
use crate::kinds::timer::TimerCapabilities;
use crate::kinds::todo::TodoCapabilities;
use crate::kinds::update::UpdateCapabilities;
use crate::kinds::vacuum::VacuumCapabilities;
use crate::kinds::valve::ValveCapabilities;
use crate::kinds::water_heater::WaterHeaterCapabilities;
use crate::kinds::weather::WeatherCapabilities;
use crate::{
    AreaId, Description, DeviceId, EntityId, EntityKind, FloorId, InvariantError, Name, ProtocolId,
    UniqueId,
};

/// A level of the home, e.g. the ground floor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Floor {
    pub id: FloorId,
    pub name: Name,
    /// Ordering from lowest to highest; 0 is the entrance level, negative is below ground.
    #[serde(deserialize_with = "crate::num::level")]
    pub level: i8,
}

/// A room or zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Area {
    pub id: AreaId,
    pub name: Name,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor_id: Option<FloorId>,
}

/// A physical or virtual thing a protocol talks to, e.g. a Zigbee motion sensor. A device
/// has one or more entities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Device {
    /// The device's one id, everywhere: page addresses, config files, the API, rules. Made once
    /// from the protocol and its permanent handle for the device, never from a name, so it
    /// doesn't change when the device is renamed (ROADMAP D36).
    pub id: DeviceId,
    /// The protocol that provides this device.
    pub protocol: ProtocolId,
    /// The protocol's stable id for the device, e.g. the Zigbee IEEE address.
    pub unique_id: UniqueId,
    /// Its one name. Starts as whatever its protocol reports, and once a person names it,
    /// that name is the only one — there is no second name kept alongside (D36).
    pub name: Name,
    /// What it's for, in a person's words. Only ever set by a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Description>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sw_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hw_version: Option<String>,
    /// The serial number its protocol reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    /// The resolved area for this device: a person's placement when they chose a room (or
    /// deliberately none), otherwise the room matching `suggested_area` while placement is still
    /// unsaid. Absent means it isn't in a room — either on purpose, or because no matching room
    /// exists yet (`docs/specs/config.md` §5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_id: Option<AreaId>,
    /// The area the device says it's in, e.g. ESPHome's `area:`. Only a hint: it names an area
    /// rather than pointing at one, and it is used only while placement is still unsaid
    /// (`docs/specs/config.md` §5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_area: Option<Name>,
    /// The device this one is reached through, e.g. a Zigbee coordinator or a bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_device_id: Option<DeviceId>,
    /// The device this one is a second way to: the same hardware, found by another extension
    /// that names its connections, such as a bridge to another hub. Set by the core
    /// (`docs/specs/protocols.md` §6.1), and only on a device that was added before its twin
    /// was found; a duplicate that isn't in the home yet isn't offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<DeviceId>,
    /// The other extensions that reach this same device, whose copies are its duplicates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_through: Vec<ProtocolId>,
}

/// The registry entry for an entity: its identity and what it can do. Its current value lives
/// in [`crate::EntityState`].
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::schema::entity_kind_match)]
pub struct Entity {
    /// `<kind>.<object_id>`. Its kind must match `capabilities.kind`.
    pub id: EntityId,
    pub protocol: ProtocolId,
    /// The protocol's stable id for this entity. Survives renames of `id`.
    pub unique_id: UniqueId,
    pub name: Name,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<DeviceId>,
    /// Overrides the device's area when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_id: Option<AreaId>,
    pub capabilities: Capabilities,
    /// Whether it's one of the device's settings or diagnostics rather than something it's for.
    /// Pages list these after the device's main entities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_category: Option<EntityCategory>,
    /// What it is or does, in a sentence or two, for a page to show beside its name: what a
    /// setting changes, or how a reading is counted. 1 to 300 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 300))]
    pub description: Option<String>,
    /// Where it sits in a table of its device's entities. A page draws the entities that share
    /// a table's title as one grid instead of a row each.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<TableCell>,
}

/// A place in a table of a device's entities: its title, and the row and column the entity's
/// value is in. Each 1 to 60 characters. Rows and columns are drawn in the order their entities
/// come.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TableCell {
    #[schemars(length(min = 1, max = 60))]
    pub title: String,
    #[schemars(length(min = 1, max = 60))]
    pub row: String,
    #[schemars(length(min = 1, max = 60))]
    pub column: String,
}

impl TableCell {
    pub fn validate(&self, entity: &str) -> Result<(), InvariantError> {
        for (field, text) in [
            ("title", &self.title),
            ("row", &self.row),
            ("column", &self.column),
        ] {
            let count = text.chars().count();
            if count == 0 || count > 60 {
                return Err(InvariantError(format!(
                    "entity `{entity}`: its table {field} must be 1 to 60 characters"
                )));
            }
        }
        Ok(())
    }
}

/// What an entity is to its device, when it isn't what the device is for: a light's power-on
/// behaviour is a setting, its signal strength a diagnostic. Home Assistant's names.
/// Ordered as pages list them: settings before diagnostics, and both after an entity with none.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EntityCategory {
    /// Changes how the device behaves, e.g. a motion sensor's timeout.
    Config,
    /// Tells how the device is doing, e.g. its signal strength or firmware version.
    Diagnostic,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntity {
    id: EntityId,
    protocol: ProtocolId,
    unique_id: UniqueId,
    name: Name,
    #[serde(default)]
    device_id: Option<DeviceId>,
    #[serde(default)]
    area_id: Option<AreaId>,
    capabilities: Capabilities,
    #[serde(default)]
    entity_category: Option<EntityCategory>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    table: Option<TableCell>,
}

impl<'de> Deserialize<'de> for Entity {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawEntity::deserialize(deserializer)?;
        Entity::try_from(raw).map_err(serde::de::Error::custom)
    }
}

impl TryFrom<RawEntity> for Entity {
    type Error = InvariantError;
    fn try_from(raw: RawEntity) -> Result<Self, InvariantError> {
        let entity = Entity {
            id: raw.id,
            protocol: raw.protocol,
            unique_id: raw.unique_id,
            name: raw.name,
            device_id: raw.device_id,
            area_id: raw.area_id,
            capabilities: raw.capabilities,
            entity_category: raw.entity_category,
            description: raw.description,
            table: raw.table,
        };
        entity.validate()?;
        Ok(entity)
    }
}

impl Entity {
    /// Checks the rules that span fields. Deserialization runs this; call it yourself when
    /// building an `Entity` in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        let (id_kind, caps_kind) = (self.id.kind(), self.capabilities.kind());
        if id_kind != caps_kind {
            return Err(InvariantError(format!(
                "entity `{}` is a {id_kind}, but its capabilities are for a {caps_kind}",
                self.id
            )));
        }
        check_description(self.id.as_ref(), self.description.as_deref())?;
        if let Some(table) = &self.table {
            table.validate(self.id.as_ref())?;
        }
        self.capabilities.validate()
    }
}

/// An entity's description: 1 to 300 characters.
pub(crate) fn check_description(
    entity: &str,
    description: Option<&str>,
) -> Result<(), InvariantError> {
    match description.map(|text| text.chars().count()) {
        Some(0) => Err(InvariantError(format!(
            "entity `{entity}` has an empty description"
        ))),
        Some(count) if count > 300 => Err(InvariantError(format!(
            "entity `{entity}` has a description over 300 characters"
        ))),
        _ => Ok(()),
    }
}

/// What an entity can do, per kind. Static facts that don't change with its state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Capabilities {
    Light(LightCapabilities),
    Switch(SwitchCapabilities),
    Sensor(SensorCapabilities),
    BinarySensor(BinarySensorCapabilities),
    Number(NumberCapabilities),
    Select(SelectCapabilities),
    Text(TextCapabilities),
    Button(ButtonCapabilities),
    Event(EventCapabilities),
    Cover(CoverCapabilities),
    Lock(LockCapabilities),
    Fan(FanCapabilities),
    Valve(ValveCapabilities),
    Siren(SirenCapabilities),
    Climate(ClimateCapabilities),
    WaterHeater(WaterHeaterCapabilities),
    Humidifier(HumidifierCapabilities),
    MediaPlayer(MediaPlayerCapabilities),
    Update(UpdateCapabilities),
    AlarmControlPanel(AlarmCapabilities),
    Date(MomentCapabilities),
    Time(MomentCapabilities),
    Datetime(MomentCapabilities),
    Vacuum(VacuumCapabilities),
    LawnMower(LawnMowerCapabilities),
    Scene(SceneCapabilities),
    DeviceTracker(TrackerCapabilities),
    Timer(TimerCapabilities),
    Schedule(ScheduleCapabilities),
    Camera(CameraCapabilities),
    Image(ImageCapabilities),
    Notify(NotifyCapabilities),
    Remote(RemoteCapabilities),
    Weather(WeatherCapabilities),
    Calendar(CalendarCapabilities),
    Todo(TodoCapabilities),
}

impl Capabilities {
    pub fn kind(&self) -> EntityKind {
        match self {
            Self::Light(_) => EntityKind::Light,
            Self::Switch(_) => EntityKind::Switch,
            Self::Sensor(_) => EntityKind::Sensor,
            Self::BinarySensor(_) => EntityKind::BinarySensor,
            Self::Number(_) => EntityKind::Number,
            Self::Select(_) => EntityKind::Select,
            Self::Text(_) => EntityKind::Text,
            Self::Button(_) => EntityKind::Button,
            Self::Event(_) => EntityKind::Event,
            Self::Cover(_) => EntityKind::Cover,
            Self::Lock(_) => EntityKind::Lock,
            Self::Fan(_) => EntityKind::Fan,
            Self::Valve(_) => EntityKind::Valve,
            Self::Siren(_) => EntityKind::Siren,
            Self::Climate(_) => EntityKind::Climate,
            Self::WaterHeater(_) => EntityKind::WaterHeater,
            Self::Humidifier(_) => EntityKind::Humidifier,
            Self::MediaPlayer(_) => EntityKind::MediaPlayer,
            Self::Update(_) => EntityKind::Update,
            Self::AlarmControlPanel(_) => EntityKind::AlarmControlPanel,
            Self::Date(_) => EntityKind::Date,
            Self::Time(_) => EntityKind::Time,
            Self::Datetime(_) => EntityKind::Datetime,
            Self::Vacuum(_) => EntityKind::Vacuum,
            Self::LawnMower(_) => EntityKind::LawnMower,
            Self::Scene(_) => EntityKind::Scene,
            Self::DeviceTracker(_) => EntityKind::DeviceTracker,
            Self::Timer(_) => EntityKind::Timer,
            Self::Schedule(_) => EntityKind::Schedule,
            Self::Camera(_) => EntityKind::Camera,
            Self::Image(_) => EntityKind::Image,
            Self::Notify(_) => EntityKind::Notify,
            Self::Remote(_) => EntityKind::Remote,
            Self::Weather(_) => EntityKind::Weather,
            Self::Calendar(_) => EntityKind::Calendar,
            Self::Todo(_) => EntityKind::Todo,
        }
    }

    /// Deserialization runs this; call it yourself when building `Capabilities` in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        match self {
            Self::Light(LightCapabilities {
                color_temp_kelvin: Some(range),
                ..
            }) => range.validate(),
            Self::Sensor(sensor) => sensor.validate(),
            Self::Number(number) => number.validate(),
            Self::Select(select) => select.validate(),
            Self::Text(text) => text.validate(),
            Self::Event(event) => event.validate(),
            Self::Fan(fan) => fan.validate(),
            Self::Siren(siren) => siren.validate(),
            Self::Climate(climate) => climate.validate(),
            Self::WaterHeater(heater) => heater.validate(),
            Self::Humidifier(humidifier) => humidifier.validate(),
            Self::Camera(camera) => camera.validate(),
            _ => Ok(()),
        }
    }
}
