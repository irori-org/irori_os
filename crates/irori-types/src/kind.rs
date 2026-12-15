use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What an entity is. The kind is also the domain part of its [`crate::EntityId`] and the
/// prefix of its services (`light.turn_on`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    /// On/off, optionally dimmable and colored.
    Light,
    /// On/off, e.g. a smart plug or relay.
    Switch,
    /// A numeric or text reading, e.g. temperature or illuminance.
    Sensor,
    /// A two-state reading, e.g. motion or a door contact.
    BinarySensor,
    /// A value set within a range, e.g. a timeout or a calibration offset.
    Number,
    /// One choice out of a fixed list, e.g. a sensor's sensitivity or a heater's mode.
    Select,
    /// A piece of text set by a person, e.g. a message for a display.
    Text,
    /// Something to press, e.g. a restart button. It has no value.
    Button,
    /// Something that happens, e.g. a remote's button pressed twice. Every report counts.
    Event,
    /// Something that opens and closes, e.g. a blind or a garage door.
    Cover,
    /// A lock, e.g. a front door's.
    Lock,
    /// A fan: on or off, and often a speed, a swing and modes.
    Fan,
    /// Lets water or gas through, or doesn't, e.g. a main shut-off.
    Valve,
    /// Sounds an alarm: on or off, sometimes with a tone, volume and duration.
    Siren,
    /// Heats or cools a room, e.g. a thermostat or an air conditioner.
    Climate,
    /// A boiler or hot water tank.
    WaterHeater,
    /// A humidifier or dehumidifier.
    Humidifier,
    /// A TV, a speaker, or another player.
    MediaPlayer,
    /// Newer software for something: a device's firmware, an extension.
    Update,
    /// A burglar alarm's panel: armed, disarmed, going off.
    AlarmControlPanel,
    /// A calendar day someone sets, e.g. when the bins go out.
    Date,
    /// A time of day someone sets, e.g. an alarm clock's.
    Time,
    /// A moment someone sets: a day and a time, e.g. when a holiday ends.
    Datetime,
    /// A robot vacuum cleaner.
    Vacuum,
    /// A robot lawn mower.
    LawnMower,
    /// A scene a device keeps and can be told to set. It has no value.
    Scene,
    /// Where something is, as far as the home cares: at home or not.
    DeviceTracker,
    /// Something that counts down and says when it's done.
    Timer,
    /// On during the times a week sets out, off between them.
    Schedule,
    /// Something that sees: off, idle or recording, and a picture a page can ask for.
    Camera,
    /// A picture something keeps and changes now and then. It has no value.
    Image,
    /// Somewhere a message can be sent: a phone's notifications, a TV's screen. It has no value.
    Notify,
    /// A remote control: whether what it drives is on, and commands it can send.
    Remote,
    /// The weather where the home is, as a weather service says it is now.
    Weather,
    /// A calendar: whether an event is on, and the event that is on or next.
    Calendar,
    /// A to-do or shopping list: how many items are left.
    Todo,
}

impl EntityKind {
    pub const ALL: &'static [EntityKind] = &[
        Self::Light,
        Self::Switch,
        Self::Sensor,
        Self::BinarySensor,
        Self::Number,
        Self::Select,
        Self::Text,
        Self::Button,
        Self::Event,
        Self::Cover,
        Self::Lock,
        Self::Fan,
        Self::Valve,
        Self::Siren,
        Self::Climate,
        Self::WaterHeater,
        Self::Humidifier,
        Self::MediaPlayer,
        Self::Update,
        Self::AlarmControlPanel,
        Self::Date,
        Self::Time,
        Self::Datetime,
        Self::Vacuum,
        Self::LawnMower,
        Self::Scene,
        Self::DeviceTracker,
        Self::Timer,
        Self::Schedule,
        Self::Camera,
        Self::Image,
        Self::Notify,
        Self::Remote,
        Self::Weather,
        Self::Calendar,
        Self::Todo,
    ];

    /// The domain string used in entity ids and service names.
    pub fn domain(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Switch => "switch",
            Self::Sensor => "sensor",
            Self::BinarySensor => "binary_sensor",
            Self::Number => "number",
            Self::Select => "select",
            Self::Text => "text",
            Self::Button => "button",
            Self::Event => "event",
            Self::Cover => "cover",
            Self::Lock => "lock",
            Self::Fan => "fan",
            Self::Valve => "valve",
            Self::Siren => "siren",
            Self::Climate => "climate",
            Self::WaterHeater => "water_heater",
            Self::Humidifier => "humidifier",
            Self::MediaPlayer => "media_player",
            Self::Update => "update",
            Self::AlarmControlPanel => "alarm_control_panel",
            Self::Date => "date",
            Self::Time => "time",
            Self::Datetime => "datetime",
            Self::Vacuum => "vacuum",
            Self::LawnMower => "lawn_mower",
            Self::Scene => "scene",
            Self::DeviceTracker => "device_tracker",
            Self::Timer => "timer",
            Self::Schedule => "schedule",
            Self::Camera => "camera",
            Self::Image => "image",
            Self::Notify => "notify",
            Self::Remote => "remote",
            Self::Weather => "weather",
            Self::Calendar => "calendar",
            Self::Todo => "todo",
        }
    }

    pub fn from_domain(domain: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|k| k.domain() == domain)
    }
}

impl EntityKind {
    /// Whether an entity of this kind can be told to do something, rather than only read: a
    /// switch, a number, a water heater or a camera can; a sensor, an event, a schedule or a
    /// weather report can't.
    /// Every kind is named, so a new one has to be decided here before it builds.
    pub fn takes_commands(self) -> bool {
        match self {
            Self::Light
            | Self::Switch
            | Self::Number
            | Self::Select
            | Self::Text
            | Self::Button
            | Self::Cover
            | Self::Lock
            | Self::Fan
            | Self::Valve
            | Self::Siren
            | Self::Climate
            | Self::WaterHeater
            | Self::Humidifier
            | Self::MediaPlayer
            | Self::Update
            | Self::AlarmControlPanel
            | Self::Date
            | Self::Time
            | Self::Datetime
            | Self::Vacuum
            | Self::LawnMower
            | Self::Scene
            | Self::Timer
            | Self::Notify
            | Self::Remote
            | Self::Todo
            | Self::Camera => true,
            Self::Sensor
            | Self::BinarySensor
            | Self::Event
            | Self::DeviceTracker
            | Self::Schedule
            | Self::Image
            | Self::Weather
            | Self::Calendar => false,
        }
    }
}

/// Where an entity is listed on its device's page. Ordered as the page lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntityGroup {
    /// What you operate: the device's own entity, its switches, numbers, choices and buttons.
    Controls,
    /// What you read: readings, states and events.
    Sensors,
    /// The device's settings: `entity_category` is `config`.
    Settings,
    /// How the device is doing: `entity_category` is `diagnostic`.
    Diagnostics,
}

impl EntityGroup {
    /// The group of an entity of `kind` with `category`. The category decides first, for every
    /// kind; without one, a kind that takes commands is a control and any other a sensor.
    pub fn of(kind: EntityKind, category: Option<crate::EntityCategory>) -> Self {
        match category {
            Some(crate::EntityCategory::Config) => Self::Settings,
            Some(crate::EntityCategory::Diagnostic) => Self::Diagnostics,
            None if kind.takes_commands() => Self::Controls,
            None => Self::Sensors,
        }
    }

    /// Its heading on a page.
    pub fn title(self) -> &'static str {
        match self {
            Self::Controls => "Controls",
            Self::Sensors => "Sensors",
            Self::Settings => "Settings",
            Self::Diagnostics => "Diagnostics",
        }
    }
}

impl std::fmt::Display for EntityKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.domain())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EntityCategory;

    #[test]
    fn a_category_decides_the_group_for_every_kind() {
        for kind in EntityKind::ALL {
            assert_eq!(
                EntityGroup::of(*kind, Some(EntityCategory::Config)),
                EntityGroup::Settings,
                "{kind}"
            );
            assert_eq!(
                EntityGroup::of(*kind, Some(EntityCategory::Diagnostic)),
                EntityGroup::Diagnostics,
                "{kind}"
            );
        }
    }

    #[test]
    fn without_a_category_what_takes_commands_is_a_control_and_the_rest_sensors() {
        let sensors: Vec<&str> = EntityKind::ALL
            .iter()
            .filter(|kind| EntityGroup::of(**kind, None) == EntityGroup::Sensors)
            .map(|kind| kind.domain())
            .collect();
        assert_eq!(
            sensors,
            [
                "sensor",
                "binary_sensor",
                "event",
                "device_tracker",
                "schedule",
                "image",
                "weather",
                "calendar",
            ]
        );
        for kind in [
            "water_heater",
            "switch",
            "number",
            "select",
            "button",
            "notify",
            "todo",
        ] {
            let kind = EntityKind::from_domain(kind).expect("a kind");
            assert_eq!(EntityGroup::of(kind, None), EntityGroup::Controls, "{kind}");
        }
    }

    /// What takes commands is exactly what has a service: a kind that gains its first service
    /// (a calendar's `create_event`, say) moves to Controls, or this fails.
    #[test]
    fn a_kind_takes_commands_when_it_has_a_service() {
        for kind in EntityKind::ALL {
            let has_service = crate::ServiceName::ALL
                .iter()
                .any(|name| name.kind() == *kind);
            assert_eq!(kind.takes_commands(), has_service, "{kind}");
        }
    }

    #[test]
    fn groups_are_ordered_as_a_page_lists_them() {
        let mut groups = [
            EntityGroup::Diagnostics,
            EntityGroup::Sensors,
            EntityGroup::Settings,
            EntityGroup::Controls,
        ];
        groups.sort();
        assert_eq!(
            groups.map(EntityGroup::title),
            ["Controls", "Sensors", "Settings", "Diagnostics"]
        );
    }
}
