//! What a protocol and the core say to each other. See `docs/specs/protocols.md`.
//!
//! Protocols refer to their devices and entities by `unique_id`, their own permanent handle.
//! The core assigns the user-facing ids (`DeviceId`, `EntityId`), which the user may rename.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use crate::kinds::camera::{CameraGoToPreset, CameraMove};
use crate::kinds::climate::{
    ClimateFanMode, ClimateHvacMode, ClimatePresetMode, ClimateSetTemperature, ClimateSwingMode,
    SetHumidity,
};
use crate::kinds::cover::SetTilt;
use crate::kinds::fan::{FanOscillate, FanPercentage, FanPresetMode, FanSetDirection, FanTurnOn};
use crate::kinds::humidifier::HumidifierMode;
use crate::kinds::light::LightTurnOn;
use crate::kinds::lock::LockCode;
use crate::kinds::media_player::{MediaSeek, PlayMedia, VolumeMute, VolumeSet};
use crate::kinds::moment::{DateSetValue, DatetimeSetValue, TimeSetValue};
use crate::kinds::notify::NotifySendMessage;
use crate::kinds::number::{NumberSetValue, NumberStep};
use crate::kinds::opening::SetPosition;
use crate::kinds::remote::{RemoteSendCommand, RemoteTurnOn};
use crate::kinds::select::SelectOption;
use crate::kinds::siren::SirenTurnOn;
use crate::kinds::text::TextSetValue;
use crate::kinds::timer::{TimerChange, TimerStart};
use crate::kinds::todo::{TodoAddItem, TodoRemoveItem, TodoUpdateItem};
use crate::kinds::vacuum::VacuumFanSpeed;
use crate::kinds::water_heater::{WaterHeaterOperationMode, WaterHeaterSetTemperature};
use crate::{
    Attributes, Capabilities, Context, ContextId, EntityCategory, EntityKind, InvariantError, Name,
    ObjectId, State, UniqueId,
};

/// Something a protocol found that Irori has no entity kind for yet: a device's fan, its
/// infrared blaster. See `docs/specs/protocols.md` §6.7.
///
/// Not an entity: it has no id, no state, and nothing can be asked of it. It's listed on its
/// device (or its extension, without one) so a person can see what's there and isn't supported,
/// rather than a device that looks like it has less than it does. When Irori gains the kind, the
/// protocol describes it as an entity instead, and it drops off this list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Unmodeled {
    /// The device it's on, when it's on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_unique_id: Option<UniqueId>,
    /// What the protocol calls this kind of thing, e.g. `fan`, `infrared`. Deliberately not an
    /// entity kind: it's one Irori doesn't have.
    pub platform: ObjectId,
    /// Its name, when the protocol knows one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Name>,
    /// Why Irori can't use it, when it's a kind Irori has but this one couldn't be read: its
    /// command needs a template Irori doesn't run, say. Absent for a kind Irori doesn't have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Something a protocol found but can't use yet, because it needs a person first: a device
/// that wants an encryption key, one that has to be paired, an account that has to be signed in
/// to. See `docs/specs/protocols.md` §6.6.
///
/// Not a device in the registry. It has no entities and nothing is known about it beyond what
/// it announced, so putting it there would show a device that can't do anything. It's listed on
/// its extension instead, where the UI can offer to fix it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Waiting {
    /// The same handle the device will have once it's in the registry, so what a person
    /// provides now is attached to what it's for (ROADMAP D31).
    pub unique_id: UniqueId,
    /// What it calls itself, for recognising it.
    pub name: Name,
    /// What's needed, e.g. "it wants an encryption key": a sentence, or a few lines for a step
    /// done elsewhere (where to go, what to do, what to expect). Line breaks are kept.
    pub reason: String,
    /// Where a secret that would unlock it goes, if a secret is what it needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<SecretRequest>,
    /// A page to open for the step, if the person has to do it somewhere else: signing in to a
    /// vendor's account, adding a key to a car in its app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<WaitingLink>,
    /// Text to put somewhere else, shown with a Copy button: a public key a vendor wants on the
    /// person's own website, say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<WaitingCopy>,
    /// Which of the extension's setup steps this is, counted from 1 (the manifest's `setup`): it
    /// is then shown in the extension's settings, as part of setting it up, and not among the
    /// found devices. Send only the step to do now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u8>,
    /// The action that finishes a setup step, by id: its form or button is inside the step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Set when the person may put this setup step off, because the extension is of use without
    /// it. Keep sending the step after they did, so that they can come back to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<WaitingLater>,
    /// Whether this is one of several ways to do its setup step. The person picks one of the
    /// step's items that say so, by `name`, and only that one is shown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alternative: bool,
    /// Why the person cannot pick this alternative now. It is shown, turned off, with this as its
    /// tooltip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

/// A setup step that can be put off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitingLater {
    /// The action that puts it off, by id. Its label is the button's.
    pub action: String,
    /// Whether the person put it off. It then no longer holds setup up.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chosen: bool,
}

/// The most text a waiting item can hand over to copy.
pub const MAX_WAITING_COPY: usize = 4096;

/// A page a waiting step sends the person to. Always `https`; the UI opens it in a new tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitingLink {
    /// What the link says, e.g. "Sign in to Tesla".
    pub label: String,
    pub url: String,
    /// Whether the page is for a phone: it is then also shown as a QR code to scan.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scan: bool,
}

/// Text a waiting step asks the person to put somewhere else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitingCopy {
    /// What it is, e.g. "Public key".
    pub label: String,
    /// At most [`MAX_WAITING_COPY`] bytes.
    pub text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWaitingLink {
    label: String,
    url: String,
    #[serde(default)]
    scan: bool,
}

impl<'de> Deserialize<'de> for WaitingLink {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawWaitingLink::deserialize(deserializer)?;
        let link = WaitingLink {
            label: raw.label,
            url: raw.url,
            scan: raw.scan,
        };
        link.validate().map_err(serde::de::Error::custom)?;
        Ok(link)
    }
}

impl WaitingLink {
    /// Deserialization runs this; call it yourself when building a link in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        if self.label.trim().is_empty() {
            return Err(InvariantError("a waiting link needs a label".into()));
        }
        let rest = self
            .url
            .strip_prefix("https://")
            .ok_or_else(|| InvariantError("a waiting link is an https:// address".into()))?;
        if rest.is_empty()
            || rest.starts_with('/')
            || self.url.len() > 2048
            || self
                .url
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(InvariantError(
                "a waiting link is one https:// address with a host, up to 2048 characters".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWaitingCopy {
    label: String,
    text: String,
}

impl<'de> Deserialize<'de> for WaitingCopy {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawWaitingCopy::deserialize(deserializer)?;
        let copy = WaitingCopy {
            label: raw.label,
            text: raw.text,
        };
        copy.validate().map_err(serde::de::Error::custom)?;
        Ok(copy)
    }
}

impl WaitingCopy {
    /// Deserialization runs this; call it yourself when building one in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        if self.label.trim().is_empty() || self.text.trim().is_empty() {
            return Err(InvariantError(
                "text to copy needs a label and some text".into(),
            ));
        }
        if self.text.len() > MAX_WAITING_COPY {
            return Err(InvariantError(format!(
                "text to copy is at most {MAX_WAITING_COPY} bytes"
            )));
        }
        Ok(())
    }
}

/// Where a secret goes: a path inside the extension's table in `secrets.toml`
/// (`docs/specs/config.md`). The extension decides the path, so the UI and the core can take a
/// secret for any extension without knowing what it means.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretRequest {
    /// Table keys from the extension's own table down to the value, e.g.
    /// `["keys", "00:11:22:33:44:55"]`. At least one, and none empty — the same rules
    /// [`crate::ExtensionSettings::set`] enforces when the secret is written.
    pub path: Vec<String>,
    /// What to call the field, e.g. "Encryption key".
    pub label: String,
    /// Where to find it, e.g. "`api: encryption: key:` in the device's YAML".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Set when what's wanted is a login: a username as well as the secret, which is then its
    /// password. The two land side by side, at `path` + `username` and `path` + `password`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<UsernameRequest>,
}

/// The username half of a login a protocol asks for (`docs/specs/protocols.md` §6.6). Not a
/// secret, but kept with its password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsernameRequest {
    /// What to call the field, e.g. "Username".
    pub label: String,
    /// A likely answer to show in the empty field, e.g. "admin".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
}

impl SecretRequest {
    /// Where a login's two halves go, for a request with `username`.
    pub fn login_paths(&self) -> (Vec<String>, Vec<String>) {
        let with = |key: &str| {
            let mut path = self.path.clone();
            path.push(key.to_owned());
            path
        };
        (with("username"), with("password"))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecretRequest {
    path: Vec<String>,
    label: String,
    #[serde(default)]
    hint: Option<String>,
    #[serde(default)]
    username: Option<UsernameRequest>,
}

impl<'de> Deserialize<'de> for SecretRequest {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawSecretRequest::deserialize(deserializer)?;
        let request = SecretRequest {
            path: raw.path,
            label: raw.label,
            hint: raw.hint,
            username: raw.username,
        };
        request.validate().map_err(serde::de::Error::custom)?;
        Ok(request)
    }
}

impl SecretRequest {
    /// Deserialization runs this; call it yourself when building a request in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        if self.path.is_empty() {
            return Err(InvariantError(
                "a secret request needs a path of at least one key".into(),
            ));
        }
        if self.path.iter().any(|key| key.is_empty()) {
            return Err(InvariantError(
                "a secret request's path cannot have an empty key in it".into(),
            ));
        }
        Ok(())
    }
}

/// A device as a protocol describes it. The core adds it to the registry, or updates the
/// entry with the same `unique_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct DeviceDescription {
    /// The protocol's permanent handle for the device, e.g. its MAC address.
    pub unique_id: UniqueId,
    pub name: Name,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sw_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hw_version: Option<String>,
    /// The serial number the device reports for itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    /// An area name the device reports for itself, e.g. ESPHome's `area`. The core uses it only
    /// when the device is new and the user hasn't assigned an area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_area: Option<Name>,
    /// The `unique_id` of the bridge or hub this device is reached through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_device_unique_id: Option<UniqueId>,
    /// Hardware addresses and serial numbers the device is known by, for an extension that
    /// reaches devices another extension may reach too, such as a bridge to another hub. The
    /// core uses them only to recognise the same device found twice (`docs/specs/protocols.md`
    /// §6.1); an extension that talks to its devices directly leaves this empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<Connection>,
}

/// What kind of identifier a [`Connection`] is.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionKind {
    /// A MAC address (EUI-48), e.g. a Wi-Fi, Ethernet or Bluetooth address.
    Mac,
    /// An IEEE address (EUI-64), e.g. a Zigbee or Thread device's.
    Ieee,
    /// The serial number the maker gave it.
    Serial,
}

/// One identifier a device is known by beyond its protocol's `unique_id`. Its value is kept
/// normalized, so two spellings of one address are equal: a MAC or IEEE address in lowercase
/// with no separators or `0x` (`AA:BB:CC:DD:EE:FF` is `aabbccddeeff`), a serial number trimmed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    pub kind: ConnectionKind,
    #[schemars(length(min = 1))]
    value: String,
}

impl Connection {
    /// A connection of `kind`, its value normalized. An empty value, or one that is only
    /// separators, is refused.
    pub fn new(kind: ConnectionKind, value: &str) -> Result<Self, InvariantError> {
        let value = match kind {
            ConnectionKind::Mac | ConnectionKind::Ieee => normalized_address(value),
            ConnectionKind::Serial => value.trim().to_owned(),
        };
        if value.is_empty() {
            return Err(InvariantError(format!(
                "a `{}` connection needs a value",
                match kind {
                    ConnectionKind::Mac => "mac",
                    ConnectionKind::Ieee => "ieee",
                    ConnectionKind::Serial => "serial",
                }
            )));
        }
        Ok(Self { kind, value })
    }

    /// The normalized value.
    pub fn value(&self) -> &str {
        &self.value
    }
}

/// A hardware address as one spelling: lowercase, without `:`, `-`, `.`, spaces or a leading
/// `0x`. `AA:BB:CC:DD:EE:FF`, `aa-bb-cc-dd-ee-ff` and `0xAABBCCDDEEFF` are all `aabbccddeeff`.
pub fn normalized_address(text: &str) -> String {
    let lower = text.trim().to_ascii_lowercase();
    let rest = lower.strip_prefix("0x").unwrap_or(&lower);
    rest.chars()
        .filter(|c| !matches!(c, ':' | '-' | '.') && !c.is_whitespace())
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConnection {
    kind: ConnectionKind,
    value: String,
}

impl<'de> Deserialize<'de> for Connection {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawConnection::deserialize(deserializer)?;
        Connection::new(raw.kind, &raw.value).map_err(serde::de::Error::custom)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDeviceDescription {
    unique_id: UniqueId,
    name: Name,
    #[serde(default)]
    manufacturer: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    sw_version: Option<String>,
    #[serde(default)]
    hw_version: Option<String>,
    #[serde(default)]
    serial_number: Option<String>,
    #[serde(default)]
    suggested_area: Option<Name>,
    #[serde(default)]
    via_device_unique_id: Option<UniqueId>,
    #[serde(default)]
    connections: Vec<Connection>,
}

impl<'de> Deserialize<'de> for DeviceDescription {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawDeviceDescription::deserialize(deserializer)?;
        let device = DeviceDescription {
            unique_id: raw.unique_id,
            name: raw.name,
            manufacturer: raw.manufacturer,
            model: raw.model,
            sw_version: raw.sw_version,
            hw_version: raw.hw_version,
            serial_number: raw.serial_number,
            suggested_area: raw.suggested_area,
            via_device_unique_id: raw.via_device_unique_id,
            connections: raw.connections,
        };
        device.validate().map_err(serde::de::Error::custom)?;
        Ok(device)
    }
}

impl DeviceDescription {
    /// A device with only what every device has. Set the rest with the `with_…` methods, so that
    /// a field added later doesn't change this code.
    pub fn new(unique_id: UniqueId, name: Name) -> Self {
        Self {
            unique_id,
            name,
            manufacturer: None,
            model: None,
            sw_version: None,
            hw_version: None,
            serial_number: None,
            suggested_area: None,
            via_device_unique_id: None,
            connections: Vec::new(),
        }
    }

    /// Sets [`Self::manufacturer`].
    #[must_use]
    pub fn with_manufacturer(mut self, manufacturer: Option<String>) -> Self {
        self.manufacturer = manufacturer;
        self
    }

    /// Sets [`Self::model`].
    #[must_use]
    pub fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model;
        self
    }

    /// Sets [`Self::sw_version`].
    #[must_use]
    pub fn with_sw_version(mut self, sw_version: Option<String>) -> Self {
        self.sw_version = sw_version;
        self
    }

    /// Sets [`Self::hw_version`].
    #[must_use]
    pub fn with_hw_version(mut self, hw_version: Option<String>) -> Self {
        self.hw_version = hw_version;
        self
    }

    /// Sets [`Self::serial_number`].
    #[must_use]
    pub fn with_serial_number(mut self, serial_number: Option<String>) -> Self {
        self.serial_number = serial_number;
        self
    }

    /// Sets [`Self::suggested_area`].
    #[must_use]
    pub fn with_suggested_area(mut self, suggested_area: Option<Name>) -> Self {
        self.suggested_area = suggested_area;
        self
    }

    /// Sets [`Self::via_device_unique_id`].
    #[must_use]
    pub fn with_via_device_unique_id(mut self, via_device_unique_id: Option<UniqueId>) -> Self {
        self.via_device_unique_id = via_device_unique_id;
        self
    }

    /// Sets [`Self::connections`].
    #[must_use]
    pub fn with_connections(mut self, connections: Vec<Connection>) -> Self {
        self.connections = connections;
        self
    }

    /// Deserialization runs this; call it yourself when building a description in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        if self.via_device_unique_id.as_ref() == Some(&self.unique_id) {
            return Err(InvariantError(format!(
                "device `{}` cannot be reached via itself (via_device_unique_id is its own unique_id)",
                self.unique_id
            )));
        }
        Ok(())
    }
}

/// An entity as a protocol describes it. The core adds it to the registry, or updates the
/// entry with the same `unique_id`.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::schema::entity_description_name_or_device)]
#[non_exhaustive]
pub struct EntityDescription {
    /// The protocol's permanent handle for the entity.
    pub unique_id: UniqueId,
    /// Leave out for a device's main feature (e.g. the relay of a smart plug): the entity then
    /// uses its device's name, and must have `device_unique_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Name>,
    /// The `unique_id` of the device it belongs to. The device must be described first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_unique_id: Option<UniqueId>,
    /// What to call it after the `.` in its entity id, when it's new. Otherwise the core derives
    /// one from the names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_object_id: Option<ObjectId>,
    /// What it can do. `capabilities.kind` is the entity's kind.
    pub capabilities: Capabilities,
    /// Whether it's one of the device's settings or diagnostics rather than something it's for.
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
    pub table: Option<crate::TableCell>,
    /// For an entity with no device: another entity whose room it is in, and keeps following.
    /// A helper that shows a switch as a light is in the switch's room
    /// (`docs/specs/protocols.md` §6.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_of: Option<crate::EntityId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntityDescription {
    unique_id: UniqueId,
    #[serde(default)]
    name: Option<Name>,
    #[serde(default)]
    device_unique_id: Option<UniqueId>,
    #[serde(default)]
    suggested_object_id: Option<ObjectId>,
    capabilities: Capabilities,
    #[serde(default)]
    entity_category: Option<EntityCategory>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    table: Option<crate::TableCell>,
    #[serde(default)]
    room_of: Option<crate::EntityId>,
}

impl<'de> Deserialize<'de> for EntityDescription {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawEntityDescription::deserialize(deserializer)?;
        let entity = EntityDescription {
            unique_id: raw.unique_id,
            name: raw.name,
            device_unique_id: raw.device_unique_id,
            suggested_object_id: raw.suggested_object_id,
            capabilities: raw.capabilities,
            entity_category: raw.entity_category,
            description: raw.description,
            table: raw.table,
            room_of: raw.room_of,
        };
        entity.validate().map_err(serde::de::Error::custom)?;
        Ok(entity)
    }
}

impl EntityDescription {
    /// An entity with only what every entity has. Set the rest with the `with_…` methods. It needs
    /// a name or a device ([`Self::validate`]).
    pub fn new(unique_id: UniqueId, capabilities: Capabilities) -> Self {
        Self {
            unique_id,
            name: None,
            device_unique_id: None,
            suggested_object_id: None,
            capabilities,
            entity_category: None,
            description: None,
            table: None,
            room_of: None,
        }
    }

    /// Sets [`Self::name`].
    #[must_use]
    pub fn with_name(mut self, name: Option<Name>) -> Self {
        self.name = name;
        self
    }

    /// Sets [`Self::device_unique_id`].
    #[must_use]
    pub fn with_device_unique_id(mut self, device_unique_id: Option<UniqueId>) -> Self {
        self.device_unique_id = device_unique_id;
        self
    }

    /// Sets [`Self::suggested_object_id`].
    #[must_use]
    pub fn with_suggested_object_id(mut self, suggested_object_id: Option<ObjectId>) -> Self {
        self.suggested_object_id = suggested_object_id;
        self
    }

    /// Sets [`Self::entity_category`].
    #[must_use]
    pub fn with_entity_category(mut self, entity_category: Option<EntityCategory>) -> Self {
        self.entity_category = entity_category;
        self
    }

    /// Sets [`Self::description`].
    #[must_use]
    pub fn with_description(mut self, description: Option<String>) -> Self {
        self.description = description;
        self
    }

    /// Sets [`Self::table`].
    #[must_use]
    pub fn with_table(mut self, table: Option<crate::TableCell>) -> Self {
        self.table = table;
        self
    }

    /// Sets [`Self::room_of`].
    #[must_use]
    pub fn with_room_of(mut self, room_of: Option<crate::EntityId>) -> Self {
        self.room_of = room_of;
        self
    }

    /// Deserialization runs this; call it yourself when building a description in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        if self.name.is_none() && self.device_unique_id.is_none() {
            return Err(InvariantError(format!(
                "entity `{}` has no name, so it must belong to a device (set `device_unique_id`) whose name it uses",
                self.unique_id
            )));
        }
        if self.room_of.is_some() && self.device_unique_id.is_some() {
            return Err(InvariantError(format!(
                "entity `{}` belongs to a device, so it is in the device's room: leave out `room_of`",
                self.unique_id
            )));
        }
        crate::registry::check_description(self.unique_id.as_str(), self.description.as_deref())?;
        if let Some(table) = &self.table {
            table.validate(self.unique_id.as_str())?;
        }
        self.capabilities
            .validate()
            .map_err(|e| InvariantError(format!("entity `{}`: {e}", self.unique_id)))
    }

    pub fn kind(&self) -> EntityKind {
        self.capabilities.kind()
    }
}

/// A new value for one entity, from its protocol. The core adds the timestamps and context,
/// and checks the value against the entity's kind and capabilities.
///
/// Reporting a value doesn't change the entity's availability; that's reported separately.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::schema::state_report_requires_state)]
#[non_exhaustive]
pub struct StateReport {
    pub unique_id: UniqueId,
    /// The typed value, or `null` if the device doesn't know it (e.g. it just restarted). Must be
    /// present even when `null`.
    pub state: Option<State>,
    /// Replaces all of the entity's attributes. Leave out to clear them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(schema_with = "crate::schema::attributes_schema")]
    pub attributes: Attributes,
    /// The context of the service call that caused this change, when the protocol knows it
    /// (e.g. the device confirmed a command). Otherwise the change is attributed to the device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caused_by: Option<ContextId>,
    /// The protocol is repeating what it last heard rather than hearing something new, e.g. a
    /// retained MQTT message delivered on (re)subscribing. For an `event`, whose every report is
    /// an occurrence, a replayed one sets the value without counting as something happening.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replayed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStateReport {
    unique_id: UniqueId,
    // `deserialize_with` turns off serde's "missing Option means None", making the key required.
    #[serde(deserialize_with = "Option::deserialize")]
    state: Option<State>,
    #[serde(default)]
    attributes: Attributes,
    #[serde(default)]
    caused_by: Option<ContextId>,
    #[serde(default)]
    replayed: bool,
}

impl<'de> Deserialize<'de> for StateReport {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawStateReport::deserialize(deserializer)?;
        let report = StateReport {
            unique_id: raw.unique_id,
            state: raw.state,
            attributes: raw.attributes,
            caused_by: raw.caused_by,
            replayed: raw.replayed,
        };
        report.validate().map_err(serde::de::Error::custom)?;
        Ok(report)
    }
}

impl StateReport {
    /// A value the device just reported, or `None` when it doesn't know it. Set the rest with the
    /// `with_…` methods.
    pub fn new(unique_id: UniqueId, state: Option<State>) -> Self {
        Self {
            unique_id,
            state,
            attributes: Attributes::new(),
            caused_by: None,
            replayed: false,
        }
    }

    /// Sets [`Self::attributes`].
    #[must_use]
    pub fn with_attributes(mut self, attributes: Attributes) -> Self {
        self.attributes = attributes;
        self
    }

    /// Sets [`Self::caused_by`].
    #[must_use]
    pub fn with_caused_by(mut self, caused_by: Option<ContextId>) -> Self {
        self.caused_by = caused_by;
        self
    }

    /// Sets [`Self::replayed`].
    #[must_use]
    pub fn with_replayed(mut self, replayed: bool) -> Self {
        self.replayed = replayed;
        self
    }

    /// Whether it reports something happening (an event's press) rather than a value: each one
    /// counts, so none may stand in for another (`EntityKind::counts_every_report`).
    pub fn is_occurrence(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|state| state.kind().counts_every_report())
    }

    /// Deserialization runs this; call it yourself when building a report in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        match &self.state {
            Some(state) => state
                .validate()
                .map_err(|e| InvariantError(format!("entity `{}`: {e}", self.unique_id))),
            None => Ok(()),
        }
    }
}

/// The core asking a protocol to act on one of its entities.
///
/// By the time a protocol receives a call, the core has checked that the entity exists,
/// belongs to it, is of the service's kind, and supports what's asked (e.g. `brightness` only on
/// a dimmable light).
///
/// There's no `entity_id`: that's the user's name for the entity and may change, while the
/// protocol only ever uses its own `unique_id`.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceCall {
    /// Which entity, in the protocol's own terms.
    pub unique_id: UniqueId,
    pub service: Service,
    /// Why it's being called. Pass its id back as `caused_by` when reporting the result.
    pub context: Context,
}

/// A service and its data. The standard services of every entity kind; each protocol handles
/// the ones for the kinds it provides.
///
/// It serializes as its data alone (`null` for a service without any): the wire shape is
/// [`ServiceCall`]'s, which names the service beside it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Service {
    LightTurnOn(LightTurnOn),
    LightTurnOff,
    SwitchTurnOn,
    SwitchTurnOff,
    NumberSetValue(NumberSetValue),
    /// Answered by the core, which sends the protocol a `set_value` (§7.1).
    NumberIncrement(NumberStep),
    NumberDecrement(NumberStep),
    SelectSelectOption(SelectOption),
    TextSetValue(TextSetValue),
    ButtonPress,
    CoverOpen,
    CoverClose,
    CoverStop,
    CoverSetPosition(SetPosition),
    CoverSetTilt(SetTilt),
    LockLock(LockCode),
    LockUnlock(LockCode),
    LockOpen(LockCode),
    FanTurnOn(FanTurnOn),
    FanTurnOff,
    FanSetPercentage(FanPercentage),
    FanOscillate(FanOscillate),
    FanSetDirection(FanSetDirection),
    FanSetPresetMode(FanPresetMode),
    ValveOpen,
    ValveClose,
    ValveStop,
    ValveSetPosition(SetPosition),
    SirenTurnOn(SirenTurnOn),
    SirenTurnOff,
    ClimateSetHvacMode(ClimateHvacMode),
    ClimateSetTemperature(ClimateSetTemperature),
    ClimateSetHumidity(SetHumidity),
    ClimateSetFanMode(ClimateFanMode),
    ClimateSetSwingMode(ClimateSwingMode),
    ClimateSetPresetMode(ClimatePresetMode),
    ClimateTurnOn,
    ClimateTurnOff,
    WaterHeaterSetTemperature(WaterHeaterSetTemperature),
    WaterHeaterSetOperationMode(WaterHeaterOperationMode),
    WaterHeaterTurnOn,
    WaterHeaterTurnOff,
    HumidifierTurnOn,
    HumidifierTurnOff,
    HumidifierSetHumidity(SetHumidity),
    HumidifierSetMode(HumidifierMode),
    MediaPlayerTurnOn,
    MediaPlayerTurnOff,
    MediaPlayerVolumeSet(VolumeSet),
    MediaPlayerVolumeMute(VolumeMute),
    MediaPlayerPlay,
    MediaPlayerPause,
    MediaPlayerPlayPause,
    MediaPlayerStop,
    MediaPlayerSeek(MediaSeek),
    MediaPlayerNextTrack,
    MediaPlayerPreviousTrack,
    MediaPlayerPlayMedia(Box<PlayMedia>),
    UpdateInstall,
    UpdateCheck,
    UpdateSkip,
    UpdateClearSkipped,
    AlarmArmHome(LockCode),
    AlarmArmAway(LockCode),
    AlarmArmNight(LockCode),
    AlarmArmVacation(LockCode),
    AlarmArmCustomBypass(LockCode),
    AlarmDisarm(LockCode),
    AlarmTrigger(LockCode),
    DateSetValue(DateSetValue),
    TimeSetValue(TimeSetValue),
    DatetimeSetValue(DatetimeSetValue),
    VacuumStart,
    VacuumPause,
    VacuumStop,
    VacuumReturnToBase,
    VacuumLocate,
    VacuumCleanSpot,
    VacuumSetFanSpeed(VacuumFanSpeed),
    LawnMowerStartMowing,
    LawnMowerPause,
    LawnMowerDock,
    SceneTurnOn,
    CameraTurnOn,
    CameraTurnOff,
    CameraEnableMotionDetection,
    CameraDisableMotionDetection,
    /// Turns it for a moment (`docs/specs/entities.md`), then it stops on its own.
    CameraMove(CameraMove),
    CameraStop,
    CameraGoToPreset(CameraGoToPreset),
    TimerStart(TimerStart),
    TimerPause,
    TimerCancel,
    TimerFinish,
    TimerChange(TimerChange),
    NotifySendMessage(NotifySendMessage),
    RemoteTurnOn(RemoteTurnOn),
    RemoteTurnOff,
    RemoteSendCommand(RemoteSendCommand),
    TodoAddItem(TodoAddItem),
    TodoUpdateItem(TodoUpdateItem),
    TodoRemoveItem(TodoRemoveItem),
    TodoRemoveCompletedItems,
}

impl Service {
    pub fn name(&self) -> ServiceName {
        match self {
            Self::LightTurnOn(_) => ServiceName::LightTurnOn,
            Self::LightTurnOff => ServiceName::LightTurnOff,
            Self::SwitchTurnOn => ServiceName::SwitchTurnOn,
            Self::SwitchTurnOff => ServiceName::SwitchTurnOff,
            Self::NumberSetValue(_) => ServiceName::NumberSetValue,
            Self::NumberIncrement(_) => ServiceName::NumberIncrement,
            Self::NumberDecrement(_) => ServiceName::NumberDecrement,
            Self::SelectSelectOption(_) => ServiceName::SelectSelectOption,
            Self::TextSetValue(_) => ServiceName::TextSetValue,
            Self::ButtonPress => ServiceName::ButtonPress,
            Self::CoverOpen => ServiceName::CoverOpen,
            Self::CoverClose => ServiceName::CoverClose,
            Self::CoverStop => ServiceName::CoverStop,
            Self::CoverSetPosition(_) => ServiceName::CoverSetPosition,
            Self::CoverSetTilt(_) => ServiceName::CoverSetTilt,
            Self::LockLock(_) => ServiceName::LockLock,
            Self::LockUnlock(_) => ServiceName::LockUnlock,
            Self::LockOpen(_) => ServiceName::LockOpen,
            Self::FanTurnOn(_) => ServiceName::FanTurnOn,
            Self::FanTurnOff => ServiceName::FanTurnOff,
            Self::FanSetPercentage(_) => ServiceName::FanSetPercentage,
            Self::FanOscillate(_) => ServiceName::FanOscillate,
            Self::FanSetDirection(_) => ServiceName::FanSetDirection,
            Self::FanSetPresetMode(_) => ServiceName::FanSetPresetMode,
            Self::ValveOpen => ServiceName::ValveOpen,
            Self::ValveClose => ServiceName::ValveClose,
            Self::ValveStop => ServiceName::ValveStop,
            Self::ValveSetPosition(_) => ServiceName::ValveSetPosition,
            Self::SirenTurnOn(_) => ServiceName::SirenTurnOn,
            Self::SirenTurnOff => ServiceName::SirenTurnOff,
            Self::ClimateSetHvacMode(_) => ServiceName::ClimateSetHvacMode,
            Self::ClimateSetTemperature(_) => ServiceName::ClimateSetTemperature,
            Self::ClimateSetHumidity(_) => ServiceName::ClimateSetHumidity,
            Self::ClimateSetFanMode(_) => ServiceName::ClimateSetFanMode,
            Self::ClimateSetSwingMode(_) => ServiceName::ClimateSetSwingMode,
            Self::ClimateSetPresetMode(_) => ServiceName::ClimateSetPresetMode,
            Self::ClimateTurnOn => ServiceName::ClimateTurnOn,
            Self::ClimateTurnOff => ServiceName::ClimateTurnOff,
            Self::WaterHeaterSetTemperature(_) => ServiceName::WaterHeaterSetTemperature,
            Self::WaterHeaterSetOperationMode(_) => ServiceName::WaterHeaterSetOperationMode,
            Self::WaterHeaterTurnOn => ServiceName::WaterHeaterTurnOn,
            Self::WaterHeaterTurnOff => ServiceName::WaterHeaterTurnOff,
            Self::HumidifierTurnOn => ServiceName::HumidifierTurnOn,
            Self::HumidifierTurnOff => ServiceName::HumidifierTurnOff,
            Self::HumidifierSetHumidity(_) => ServiceName::HumidifierSetHumidity,
            Self::HumidifierSetMode(_) => ServiceName::HumidifierSetMode,
            Self::MediaPlayerTurnOn => ServiceName::MediaPlayerTurnOn,
            Self::MediaPlayerTurnOff => ServiceName::MediaPlayerTurnOff,
            Self::MediaPlayerVolumeSet(_) => ServiceName::MediaPlayerVolumeSet,
            Self::MediaPlayerVolumeMute(_) => ServiceName::MediaPlayerVolumeMute,
            Self::MediaPlayerPlay => ServiceName::MediaPlayerPlay,
            Self::MediaPlayerPause => ServiceName::MediaPlayerPause,
            Self::MediaPlayerPlayPause => ServiceName::MediaPlayerPlayPause,
            Self::MediaPlayerStop => ServiceName::MediaPlayerStop,
            Self::MediaPlayerSeek(_) => ServiceName::MediaPlayerSeek,
            Self::MediaPlayerNextTrack => ServiceName::MediaPlayerNextTrack,
            Self::MediaPlayerPreviousTrack => ServiceName::MediaPlayerPreviousTrack,
            Self::MediaPlayerPlayMedia(_) => ServiceName::MediaPlayerPlayMedia,
            Self::UpdateInstall => ServiceName::UpdateInstall,
            Self::UpdateCheck => ServiceName::UpdateCheck,
            Self::UpdateSkip => ServiceName::UpdateSkip,
            Self::UpdateClearSkipped => ServiceName::UpdateClearSkipped,
            Self::AlarmArmHome(_) => ServiceName::AlarmArmHome,
            Self::AlarmArmAway(_) => ServiceName::AlarmArmAway,
            Self::AlarmArmNight(_) => ServiceName::AlarmArmNight,
            Self::AlarmArmVacation(_) => ServiceName::AlarmArmVacation,
            Self::AlarmArmCustomBypass(_) => ServiceName::AlarmArmCustomBypass,
            Self::AlarmDisarm(_) => ServiceName::AlarmDisarm,
            Self::AlarmTrigger(_) => ServiceName::AlarmTrigger,
            Self::DateSetValue(_) => ServiceName::DateSetValue,
            Self::TimeSetValue(_) => ServiceName::TimeSetValue,
            Self::DatetimeSetValue(_) => ServiceName::DatetimeSetValue,
            Self::VacuumStart => ServiceName::VacuumStart,
            Self::VacuumPause => ServiceName::VacuumPause,
            Self::VacuumStop => ServiceName::VacuumStop,
            Self::VacuumReturnToBase => ServiceName::VacuumReturnToBase,
            Self::VacuumLocate => ServiceName::VacuumLocate,
            Self::VacuumCleanSpot => ServiceName::VacuumCleanSpot,
            Self::VacuumSetFanSpeed(_) => ServiceName::VacuumSetFanSpeed,
            Self::LawnMowerStartMowing => ServiceName::LawnMowerStartMowing,
            Self::LawnMowerPause => ServiceName::LawnMowerPause,
            Self::LawnMowerDock => ServiceName::LawnMowerDock,
            Self::SceneTurnOn => ServiceName::SceneTurnOn,
            Self::CameraTurnOn => ServiceName::CameraTurnOn,
            Self::CameraTurnOff => ServiceName::CameraTurnOff,
            Self::CameraEnableMotionDetection => ServiceName::CameraEnableMotionDetection,
            Self::CameraDisableMotionDetection => ServiceName::CameraDisableMotionDetection,
            Self::CameraMove(_) => ServiceName::CameraMove,
            Self::CameraStop => ServiceName::CameraStop,
            Self::CameraGoToPreset(_) => ServiceName::CameraGoToPreset,
            Self::TimerStart(_) => ServiceName::TimerStart,
            Self::TimerPause => ServiceName::TimerPause,
            Self::TimerCancel => ServiceName::TimerCancel,
            Self::TimerFinish => ServiceName::TimerFinish,
            Self::TimerChange(_) => ServiceName::TimerChange,
            Self::NotifySendMessage(_) => ServiceName::NotifySendMessage,
            Self::RemoteTurnOn(_) => ServiceName::RemoteTurnOn,
            Self::RemoteTurnOff => ServiceName::RemoteTurnOff,
            Self::RemoteSendCommand(_) => ServiceName::RemoteSendCommand,
            Self::TodoAddItem(_) => ServiceName::TodoAddItem,
            Self::TodoUpdateItem(_) => ServiceName::TodoUpdateItem,
            Self::TodoRemoveItem(_) => ServiceName::TodoRemoveItem,
            Self::TodoRemoveCompletedItems => ServiceName::TodoRemoveCompletedItems,
        }
    }
}

/// The name of a standard service: `<kind>.<action>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ServiceName {
    #[serde(rename = "light.turn_on")]
    LightTurnOn,
    #[serde(rename = "light.turn_off")]
    LightTurnOff,
    #[serde(rename = "switch.turn_on")]
    SwitchTurnOn,
    #[serde(rename = "switch.turn_off")]
    SwitchTurnOff,
    #[serde(rename = "number.set_value")]
    NumberSetValue,
    #[serde(rename = "number.increment")]
    NumberIncrement,
    #[serde(rename = "number.decrement")]
    NumberDecrement,
    #[serde(rename = "select.select_option")]
    SelectSelectOption,
    #[serde(rename = "text.set_value")]
    TextSetValue,
    #[serde(rename = "button.press")]
    ButtonPress,
    #[serde(rename = "cover.open")]
    CoverOpen,
    #[serde(rename = "cover.close")]
    CoverClose,
    #[serde(rename = "cover.stop")]
    CoverStop,
    #[serde(rename = "cover.set_position")]
    CoverSetPosition,
    #[serde(rename = "cover.set_tilt")]
    CoverSetTilt,
    #[serde(rename = "lock.lock")]
    LockLock,
    #[serde(rename = "lock.unlock")]
    LockUnlock,
    #[serde(rename = "lock.open")]
    LockOpen,
    #[serde(rename = "fan.turn_on")]
    FanTurnOn,
    #[serde(rename = "fan.turn_off")]
    FanTurnOff,
    #[serde(rename = "fan.set_percentage")]
    FanSetPercentage,
    #[serde(rename = "fan.oscillate")]
    FanOscillate,
    #[serde(rename = "fan.set_direction")]
    FanSetDirection,
    #[serde(rename = "fan.set_preset_mode")]
    FanSetPresetMode,
    #[serde(rename = "valve.open")]
    ValveOpen,
    #[serde(rename = "valve.close")]
    ValveClose,
    #[serde(rename = "valve.stop")]
    ValveStop,
    #[serde(rename = "valve.set_position")]
    ValveSetPosition,
    #[serde(rename = "siren.turn_on")]
    SirenTurnOn,
    #[serde(rename = "siren.turn_off")]
    SirenTurnOff,
    #[serde(rename = "climate.set_hvac_mode")]
    ClimateSetHvacMode,
    #[serde(rename = "climate.set_temperature")]
    ClimateSetTemperature,
    #[serde(rename = "climate.set_humidity")]
    ClimateSetHumidity,
    #[serde(rename = "climate.set_fan_mode")]
    ClimateSetFanMode,
    #[serde(rename = "climate.set_swing_mode")]
    ClimateSetSwingMode,
    #[serde(rename = "climate.set_preset_mode")]
    ClimateSetPresetMode,
    #[serde(rename = "climate.turn_on")]
    ClimateTurnOn,
    #[serde(rename = "climate.turn_off")]
    ClimateTurnOff,
    #[serde(rename = "water_heater.set_temperature")]
    WaterHeaterSetTemperature,
    #[serde(rename = "water_heater.set_operation_mode")]
    WaterHeaterSetOperationMode,
    #[serde(rename = "water_heater.turn_on")]
    WaterHeaterTurnOn,
    #[serde(rename = "water_heater.turn_off")]
    WaterHeaterTurnOff,
    #[serde(rename = "humidifier.turn_on")]
    HumidifierTurnOn,
    #[serde(rename = "humidifier.turn_off")]
    HumidifierTurnOff,
    #[serde(rename = "humidifier.set_humidity")]
    HumidifierSetHumidity,
    #[serde(rename = "humidifier.set_mode")]
    HumidifierSetMode,
    #[serde(rename = "media_player.turn_on")]
    MediaPlayerTurnOn,
    #[serde(rename = "media_player.turn_off")]
    MediaPlayerTurnOff,
    #[serde(rename = "media_player.volume_set")]
    MediaPlayerVolumeSet,
    #[serde(rename = "media_player.volume_mute")]
    MediaPlayerVolumeMute,
    #[serde(rename = "media_player.media_play")]
    MediaPlayerPlay,
    #[serde(rename = "media_player.media_pause")]
    MediaPlayerPause,
    #[serde(rename = "media_player.media_play_pause")]
    MediaPlayerPlayPause,
    #[serde(rename = "media_player.media_stop")]
    MediaPlayerStop,
    #[serde(rename = "media_player.media_seek")]
    MediaPlayerSeek,
    #[serde(rename = "media_player.media_next_track")]
    MediaPlayerNextTrack,
    #[serde(rename = "media_player.media_previous_track")]
    MediaPlayerPreviousTrack,
    #[serde(rename = "media_player.play_media")]
    MediaPlayerPlayMedia,
    #[serde(rename = "update.install")]
    UpdateInstall,
    #[serde(rename = "update.check")]
    UpdateCheck,
    #[serde(rename = "update.skip")]
    UpdateSkip,
    #[serde(rename = "update.clear_skipped")]
    UpdateClearSkipped,
    #[serde(rename = "alarm_control_panel.alarm_arm_home")]
    AlarmArmHome,
    #[serde(rename = "alarm_control_panel.alarm_arm_away")]
    AlarmArmAway,
    #[serde(rename = "alarm_control_panel.alarm_arm_night")]
    AlarmArmNight,
    #[serde(rename = "alarm_control_panel.alarm_arm_vacation")]
    AlarmArmVacation,
    #[serde(rename = "alarm_control_panel.alarm_arm_custom_bypass")]
    AlarmArmCustomBypass,
    #[serde(rename = "alarm_control_panel.alarm_disarm")]
    AlarmDisarm,
    #[serde(rename = "alarm_control_panel.alarm_trigger")]
    AlarmTrigger,
    #[serde(rename = "date.set_value")]
    DateSetValue,
    #[serde(rename = "time.set_value")]
    TimeSetValue,
    #[serde(rename = "datetime.set_value")]
    DatetimeSetValue,
    #[serde(rename = "vacuum.start")]
    VacuumStart,
    #[serde(rename = "vacuum.pause")]
    VacuumPause,
    #[serde(rename = "vacuum.stop")]
    VacuumStop,
    #[serde(rename = "vacuum.return_to_base")]
    VacuumReturnToBase,
    #[serde(rename = "vacuum.locate")]
    VacuumLocate,
    #[serde(rename = "vacuum.clean_spot")]
    VacuumCleanSpot,
    #[serde(rename = "vacuum.set_fan_speed")]
    VacuumSetFanSpeed,
    #[serde(rename = "lawn_mower.start_mowing")]
    LawnMowerStartMowing,
    #[serde(rename = "lawn_mower.pause")]
    LawnMowerPause,
    #[serde(rename = "lawn_mower.dock")]
    LawnMowerDock,
    #[serde(rename = "scene.turn_on")]
    SceneTurnOn,
    #[serde(rename = "camera.turn_on")]
    CameraTurnOn,
    #[serde(rename = "camera.turn_off")]
    CameraTurnOff,
    #[serde(rename = "camera.enable_motion_detection")]
    CameraEnableMotionDetection,
    #[serde(rename = "camera.disable_motion_detection")]
    CameraDisableMotionDetection,
    #[serde(rename = "camera.move")]
    CameraMove,
    #[serde(rename = "camera.stop")]
    CameraStop,
    #[serde(rename = "camera.go_to_preset")]
    CameraGoToPreset,
    #[serde(rename = "timer.start")]
    TimerStart,
    #[serde(rename = "timer.pause")]
    TimerPause,
    #[serde(rename = "timer.cancel")]
    TimerCancel,
    #[serde(rename = "timer.finish")]
    TimerFinish,
    #[serde(rename = "timer.change")]
    TimerChange,
    #[serde(rename = "notify.send_message")]
    NotifySendMessage,
    #[serde(rename = "remote.turn_on")]
    RemoteTurnOn,
    #[serde(rename = "remote.turn_off")]
    RemoteTurnOff,
    #[serde(rename = "remote.send_command")]
    RemoteSendCommand,
    #[serde(rename = "todo.add_item")]
    TodoAddItem,
    #[serde(rename = "todo.update_item")]
    TodoUpdateItem,
    #[serde(rename = "todo.remove_item")]
    TodoRemoveItem,
    #[serde(rename = "todo.remove_completed_items")]
    TodoRemoveCompletedItems,
}

impl ServiceName {
    pub const ALL: &'static [ServiceName] = &[
        Self::LightTurnOn,
        Self::LightTurnOff,
        Self::SwitchTurnOn,
        Self::SwitchTurnOff,
        Self::NumberSetValue,
        Self::NumberIncrement,
        Self::NumberDecrement,
        Self::SelectSelectOption,
        Self::TextSetValue,
        Self::ButtonPress,
        Self::CoverOpen,
        Self::CoverClose,
        Self::CoverStop,
        Self::CoverSetPosition,
        Self::CoverSetTilt,
        Self::LockLock,
        Self::LockUnlock,
        Self::LockOpen,
        Self::FanTurnOn,
        Self::FanTurnOff,
        Self::FanSetPercentage,
        Self::FanOscillate,
        Self::FanSetDirection,
        Self::FanSetPresetMode,
        Self::ValveOpen,
        Self::ValveClose,
        Self::ValveStop,
        Self::ValveSetPosition,
        Self::SirenTurnOn,
        Self::SirenTurnOff,
        Self::ClimateSetHvacMode,
        Self::ClimateSetTemperature,
        Self::ClimateSetHumidity,
        Self::ClimateSetFanMode,
        Self::ClimateSetSwingMode,
        Self::ClimateSetPresetMode,
        Self::ClimateTurnOn,
        Self::ClimateTurnOff,
        Self::WaterHeaterSetTemperature,
        Self::WaterHeaterSetOperationMode,
        Self::WaterHeaterTurnOn,
        Self::WaterHeaterTurnOff,
        Self::HumidifierTurnOn,
        Self::HumidifierTurnOff,
        Self::HumidifierSetHumidity,
        Self::HumidifierSetMode,
        Self::MediaPlayerTurnOn,
        Self::MediaPlayerTurnOff,
        Self::MediaPlayerVolumeSet,
        Self::MediaPlayerVolumeMute,
        Self::MediaPlayerPlay,
        Self::MediaPlayerPause,
        Self::MediaPlayerPlayPause,
        Self::MediaPlayerStop,
        Self::MediaPlayerSeek,
        Self::MediaPlayerNextTrack,
        Self::MediaPlayerPreviousTrack,
        Self::MediaPlayerPlayMedia,
        Self::UpdateInstall,
        Self::UpdateCheck,
        Self::UpdateSkip,
        Self::UpdateClearSkipped,
        Self::AlarmArmHome,
        Self::AlarmArmAway,
        Self::AlarmArmNight,
        Self::AlarmArmVacation,
        Self::AlarmArmCustomBypass,
        Self::AlarmDisarm,
        Self::AlarmTrigger,
        Self::DateSetValue,
        Self::TimeSetValue,
        Self::DatetimeSetValue,
        Self::VacuumStart,
        Self::VacuumPause,
        Self::VacuumStop,
        Self::VacuumReturnToBase,
        Self::VacuumLocate,
        Self::VacuumCleanSpot,
        Self::VacuumSetFanSpeed,
        Self::LawnMowerStartMowing,
        Self::LawnMowerPause,
        Self::LawnMowerDock,
        Self::SceneTurnOn,
        Self::CameraTurnOn,
        Self::CameraTurnOff,
        Self::CameraEnableMotionDetection,
        Self::CameraDisableMotionDetection,
        Self::CameraMove,
        Self::CameraStop,
        Self::CameraGoToPreset,
        Self::TimerStart,
        Self::TimerPause,
        Self::TimerCancel,
        Self::TimerFinish,
        Self::TimerChange,
        Self::NotifySendMessage,
        Self::RemoteTurnOn,
        Self::RemoteTurnOff,
        Self::RemoteSendCommand,
        Self::TodoAddItem,
        Self::TodoUpdateItem,
        Self::TodoRemoveItem,
        Self::TodoRemoveCompletedItems,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LightTurnOn => "light.turn_on",
            Self::LightTurnOff => "light.turn_off",
            Self::SwitchTurnOn => "switch.turn_on",
            Self::SwitchTurnOff => "switch.turn_off",
            Self::NumberSetValue => "number.set_value",
            Self::NumberIncrement => "number.increment",
            Self::NumberDecrement => "number.decrement",
            Self::SelectSelectOption => "select.select_option",
            Self::TextSetValue => "text.set_value",
            Self::ButtonPress => "button.press",
            Self::CoverOpen => "cover.open",
            Self::CoverClose => "cover.close",
            Self::CoverStop => "cover.stop",
            Self::CoverSetPosition => "cover.set_position",
            Self::CoverSetTilt => "cover.set_tilt",
            Self::LockLock => "lock.lock",
            Self::LockUnlock => "lock.unlock",
            Self::LockOpen => "lock.open",
            Self::FanTurnOn => "fan.turn_on",
            Self::FanTurnOff => "fan.turn_off",
            Self::FanSetPercentage => "fan.set_percentage",
            Self::FanOscillate => "fan.oscillate",
            Self::FanSetDirection => "fan.set_direction",
            Self::FanSetPresetMode => "fan.set_preset_mode",
            Self::ValveOpen => "valve.open",
            Self::ValveClose => "valve.close",
            Self::ValveStop => "valve.stop",
            Self::ValveSetPosition => "valve.set_position",
            Self::SirenTurnOn => "siren.turn_on",
            Self::SirenTurnOff => "siren.turn_off",
            Self::ClimateSetHvacMode => "climate.set_hvac_mode",
            Self::ClimateSetTemperature => "climate.set_temperature",
            Self::ClimateSetHumidity => "climate.set_humidity",
            Self::ClimateSetFanMode => "climate.set_fan_mode",
            Self::ClimateSetSwingMode => "climate.set_swing_mode",
            Self::ClimateSetPresetMode => "climate.set_preset_mode",
            Self::ClimateTurnOn => "climate.turn_on",
            Self::ClimateTurnOff => "climate.turn_off",
            Self::WaterHeaterSetTemperature => "water_heater.set_temperature",
            Self::WaterHeaterSetOperationMode => "water_heater.set_operation_mode",
            Self::WaterHeaterTurnOn => "water_heater.turn_on",
            Self::WaterHeaterTurnOff => "water_heater.turn_off",
            Self::HumidifierTurnOn => "humidifier.turn_on",
            Self::HumidifierTurnOff => "humidifier.turn_off",
            Self::HumidifierSetHumidity => "humidifier.set_humidity",
            Self::HumidifierSetMode => "humidifier.set_mode",
            Self::MediaPlayerTurnOn => "media_player.turn_on",
            Self::MediaPlayerTurnOff => "media_player.turn_off",
            Self::MediaPlayerVolumeSet => "media_player.volume_set",
            Self::MediaPlayerVolumeMute => "media_player.volume_mute",
            Self::MediaPlayerPlay => "media_player.media_play",
            Self::MediaPlayerPause => "media_player.media_pause",
            Self::MediaPlayerPlayPause => "media_player.media_play_pause",
            Self::MediaPlayerStop => "media_player.media_stop",
            Self::MediaPlayerSeek => "media_player.media_seek",
            Self::MediaPlayerNextTrack => "media_player.media_next_track",
            Self::MediaPlayerPreviousTrack => "media_player.media_previous_track",
            Self::MediaPlayerPlayMedia => "media_player.play_media",
            Self::UpdateInstall => "update.install",
            Self::UpdateCheck => "update.check",
            Self::UpdateSkip => "update.skip",
            Self::UpdateClearSkipped => "update.clear_skipped",
            Self::AlarmArmHome => "alarm_control_panel.alarm_arm_home",
            Self::AlarmArmAway => "alarm_control_panel.alarm_arm_away",
            Self::AlarmArmNight => "alarm_control_panel.alarm_arm_night",
            Self::AlarmArmVacation => "alarm_control_panel.alarm_arm_vacation",
            Self::AlarmArmCustomBypass => "alarm_control_panel.alarm_arm_custom_bypass",
            Self::AlarmDisarm => "alarm_control_panel.alarm_disarm",
            Self::AlarmTrigger => "alarm_control_panel.alarm_trigger",
            Self::DateSetValue => "date.set_value",
            Self::TimeSetValue => "time.set_value",
            Self::DatetimeSetValue => "datetime.set_value",
            Self::VacuumStart => "vacuum.start",
            Self::VacuumPause => "vacuum.pause",
            Self::VacuumStop => "vacuum.stop",
            Self::VacuumReturnToBase => "vacuum.return_to_base",
            Self::VacuumLocate => "vacuum.locate",
            Self::VacuumCleanSpot => "vacuum.clean_spot",
            Self::VacuumSetFanSpeed => "vacuum.set_fan_speed",
            Self::LawnMowerStartMowing => "lawn_mower.start_mowing",
            Self::LawnMowerPause => "lawn_mower.pause",
            Self::LawnMowerDock => "lawn_mower.dock",
            Self::SceneTurnOn => "scene.turn_on",
            Self::CameraTurnOn => "camera.turn_on",
            Self::CameraTurnOff => "camera.turn_off",
            Self::CameraEnableMotionDetection => "camera.enable_motion_detection",
            Self::CameraDisableMotionDetection => "camera.disable_motion_detection",
            Self::CameraMove => "camera.move",
            Self::CameraStop => "camera.stop",
            Self::CameraGoToPreset => "camera.go_to_preset",
            Self::TimerStart => "timer.start",
            Self::TimerPause => "timer.pause",
            Self::TimerCancel => "timer.cancel",
            Self::TimerFinish => "timer.finish",
            Self::TimerChange => "timer.change",
            Self::NotifySendMessage => "notify.send_message",
            Self::RemoteTurnOn => "remote.turn_on",
            Self::RemoteTurnOff => "remote.turn_off",
            Self::RemoteSendCommand => "remote.send_command",
            Self::TodoAddItem => "todo.add_item",
            Self::TodoUpdateItem => "todo.update_item",
            Self::TodoRemoveItem => "todo.remove_item",
            Self::TodoRemoveCompletedItems => "todo.remove_completed_items",
        }
    }

    /// The kind of entity it acts on.
    pub fn kind(self) -> EntityKind {
        match self {
            Self::LightTurnOn | Self::LightTurnOff => EntityKind::Light,
            Self::SwitchTurnOn | Self::SwitchTurnOff => EntityKind::Switch,
            Self::NumberSetValue | Self::NumberIncrement | Self::NumberDecrement => {
                EntityKind::Number
            }
            Self::SelectSelectOption => EntityKind::Select,
            Self::TextSetValue => EntityKind::Text,
            Self::ButtonPress => EntityKind::Button,
            Self::CoverOpen
            | Self::CoverClose
            | Self::CoverStop
            | Self::CoverSetPosition
            | Self::CoverSetTilt => EntityKind::Cover,
            Self::LockLock | Self::LockUnlock | Self::LockOpen => EntityKind::Lock,
            Self::FanTurnOn
            | Self::FanTurnOff
            | Self::FanSetPercentage
            | Self::FanOscillate
            | Self::FanSetDirection
            | Self::FanSetPresetMode => EntityKind::Fan,
            Self::ValveOpen | Self::ValveClose | Self::ValveStop | Self::ValveSetPosition => {
                EntityKind::Valve
            }
            Self::SirenTurnOn | Self::SirenTurnOff => EntityKind::Siren,
            Self::ClimateSetHvacMode
            | Self::ClimateSetTemperature
            | Self::ClimateSetHumidity
            | Self::ClimateSetFanMode
            | Self::ClimateSetSwingMode
            | Self::ClimateSetPresetMode
            | Self::ClimateTurnOn
            | Self::ClimateTurnOff => EntityKind::Climate,
            Self::WaterHeaterSetTemperature
            | Self::WaterHeaterSetOperationMode
            | Self::WaterHeaterTurnOn
            | Self::WaterHeaterTurnOff => EntityKind::WaterHeater,
            Self::HumidifierTurnOn
            | Self::HumidifierTurnOff
            | Self::HumidifierSetHumidity
            | Self::HumidifierSetMode => EntityKind::Humidifier,
            Self::MediaPlayerTurnOn
            | Self::MediaPlayerTurnOff
            | Self::MediaPlayerVolumeSet
            | Self::MediaPlayerVolumeMute
            | Self::MediaPlayerPlay
            | Self::MediaPlayerPause
            | Self::MediaPlayerPlayPause
            | Self::MediaPlayerStop
            | Self::MediaPlayerSeek
            | Self::MediaPlayerNextTrack
            | Self::MediaPlayerPreviousTrack
            | Self::MediaPlayerPlayMedia => EntityKind::MediaPlayer,
            Self::UpdateInstall
            | Self::UpdateCheck
            | Self::UpdateSkip
            | Self::UpdateClearSkipped => EntityKind::Update,
            Self::AlarmArmHome
            | Self::AlarmArmAway
            | Self::AlarmArmNight
            | Self::AlarmArmVacation
            | Self::AlarmArmCustomBypass
            | Self::AlarmDisarm
            | Self::AlarmTrigger => EntityKind::AlarmControlPanel,
            Self::DateSetValue => EntityKind::Date,
            Self::TimeSetValue => EntityKind::Time,
            Self::DatetimeSetValue => EntityKind::Datetime,
            Self::VacuumStart
            | Self::VacuumPause
            | Self::VacuumStop
            | Self::VacuumReturnToBase
            | Self::VacuumLocate
            | Self::VacuumCleanSpot
            | Self::VacuumSetFanSpeed => EntityKind::Vacuum,
            Self::LawnMowerStartMowing | Self::LawnMowerPause | Self::LawnMowerDock => {
                EntityKind::LawnMower
            }
            Self::SceneTurnOn => EntityKind::Scene,
            Self::CameraTurnOn
            | Self::CameraTurnOff
            | Self::CameraEnableMotionDetection
            | Self::CameraDisableMotionDetection
            | Self::CameraMove
            | Self::CameraStop
            | Self::CameraGoToPreset => EntityKind::Camera,
            Self::TimerStart
            | Self::TimerPause
            | Self::TimerCancel
            | Self::TimerFinish
            | Self::TimerChange => EntityKind::Timer,
            Self::NotifySendMessage => EntityKind::Notify,
            Self::RemoteTurnOn | Self::RemoteTurnOff | Self::RemoteSendCommand => {
                EntityKind::Remote
            }
            Self::TodoAddItem
            | Self::TodoUpdateItem
            | Self::TodoRemoveItem
            | Self::TodoRemoveCompletedItems => EntityKind::Todo,
        }
    }
}

impl fmt::Display for ServiceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The JSON shape of a [`ServiceCall`]: the service's data sits next to its name.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServiceCall {
    service: ServiceName,
    unique_id: UniqueId,
    // Present-but-null is an error, not "no data": the schema says `data` is an object.
    #[serde(
        default,
        deserialize_with = "some_object",
        skip_serializing_if = "Option::is_none"
    )]
    data: Option<serde_json::Map<String, serde_json::Value>>,
    context: Context,
}

fn some_object<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde_json::Map<String, serde_json::Value>>, D::Error> {
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Object(map) => Ok(Some(map)),
        other => Err(serde::de::Error::custom(format!(
            "`data` must be an object, not {}; leave `data` out when there is nothing to send",
            json_type(&other)
        ))),
    }
}

fn json_type(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

impl Serialize for ServiceCall {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        RawServiceCall {
            service: self.service.name(),
            unique_id: self.unique_id.clone(),
            data: self.service.data(),
            context: self.context.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ServiceCall {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let raw = RawServiceCall::deserialize(deserializer)?;
        let service = Service::from_data(raw.service, raw.data.unwrap_or_default())
            .map_err(D::Error::custom)?;
        let call = ServiceCall {
            unique_id: raw.unique_id,
            service,
            context: raw.context,
        };
        call.validate().map_err(D::Error::custom)?;
        Ok(call)
    }
}

impl ServiceCall {
    /// Deserialization runs this; call it yourself when building a call in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        self.service.validate()
    }
}

impl JsonSchema for ServiceCall {
    fn schema_name() -> Cow<'static, str> {
        "ServiceCall".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let no_data = json_schema!({ "type": "object", "maxProperties": 0 });
        let light_turn_on = generator.subschema_for::<LightTurnOn>();
        let number_set_value = generator.subschema_for::<NumberSetValue>();
        let number_step = generator.subschema_for::<NumberStep>();
        let select_option = generator.subschema_for::<SelectOption>();
        let text_set_value = generator.subschema_for::<TextSetValue>();
        let set_position = generator.subschema_for::<SetPosition>();
        let set_tilt = generator.subschema_for::<SetTilt>();
        let lock_code = generator.subschema_for::<LockCode>();
        let timer_start = generator.subschema_for::<TimerStart>();
        let timer_change = generator.subschema_for::<TimerChange>();
        let vacuum_fan_speed = generator.subschema_for::<VacuumFanSpeed>();
        let date_set = generator.subschema_for::<DateSetValue>();
        let time_set = generator.subschema_for::<TimeSetValue>();
        let datetime_set = generator.subschema_for::<DatetimeSetValue>();
        let fan_turn_on = generator.subschema_for::<FanTurnOn>();
        let fan_percentage = generator.subschema_for::<FanPercentage>();
        let fan_oscillate = generator.subschema_for::<FanOscillate>();
        let fan_direction = generator.subschema_for::<FanSetDirection>();
        let fan_preset = generator.subschema_for::<FanPresetMode>();
        let siren_turn_on = generator.subschema_for::<SirenTurnOn>();
        let camera_move = generator.subschema_for::<CameraMove>();
        let camera_preset = generator.subschema_for::<CameraGoToPreset>();
        let climate_mode = generator.subschema_for::<ClimateHvacMode>();
        let climate_temperature = generator.subschema_for::<ClimateSetTemperature>();
        let set_humidity = generator.subschema_for::<SetHumidity>();
        let climate_fan = generator.subschema_for::<ClimateFanMode>();
        let climate_swing = generator.subschema_for::<ClimateSwingMode>();
        let climate_preset = generator.subschema_for::<ClimatePresetMode>();
        let heater_temperature = generator.subschema_for::<WaterHeaterSetTemperature>();
        let heater_mode = generator.subschema_for::<WaterHeaterOperationMode>();
        let humidifier_mode = generator.subschema_for::<HumidifierMode>();
        let volume_set = generator.subschema_for::<VolumeSet>();
        let volume_mute = generator.subschema_for::<VolumeMute>();
        let media_seek = generator.subschema_for::<MediaSeek>();
        let play_media = generator.subschema_for::<PlayMedia>();
        let notify_send = generator.subschema_for::<NotifySendMessage>();
        let remote_turn_on = generator.subschema_for::<RemoteTurnOn>();
        let remote_send = generator.subschema_for::<RemoteSendCommand>();
        let todo_add = generator.subschema_for::<TodoAddItem>();
        let todo_update = generator.subschema_for::<TodoUpdateItem>();
        let todo_remove = generator.subschema_for::<TodoRemoveItem>();
        // Per service: the shape of `data`.
        let rules: Vec<_> = ServiceName::ALL
            .iter()
            .map(|name| {
                let data = match name {
                    ServiceName::LightTurnOn => light_turn_on.clone(),
                    ServiceName::NumberSetValue => number_set_value.clone(),
                    ServiceName::NumberIncrement | ServiceName::NumberDecrement => {
                        number_step.clone()
                    }
                    ServiceName::SelectSelectOption => select_option.clone(),
                    ServiceName::TextSetValue => text_set_value.clone(),
                    ServiceName::CoverSetPosition | ServiceName::ValveSetPosition => {
                        set_position.clone()
                    }
                    ServiceName::CoverSetTilt => set_tilt.clone(),
                    ServiceName::LockLock
                    | ServiceName::LockUnlock
                    | ServiceName::LockOpen
                    | ServiceName::AlarmArmHome
                    | ServiceName::AlarmArmAway
                    | ServiceName::AlarmArmNight
                    | ServiceName::AlarmArmVacation
                    | ServiceName::AlarmArmCustomBypass
                    | ServiceName::AlarmDisarm
                    | ServiceName::AlarmTrigger => lock_code.clone(),
                    ServiceName::DateSetValue => date_set.clone(),
                    ServiceName::TimeSetValue => time_set.clone(),
                    ServiceName::DatetimeSetValue => datetime_set.clone(),
                    ServiceName::VacuumSetFanSpeed => vacuum_fan_speed.clone(),
                    ServiceName::TimerChange => timer_change.clone(),
                    ServiceName::TimerStart => timer_start.clone(),
                    ServiceName::FanTurnOn => fan_turn_on.clone(),
                    ServiceName::FanSetPercentage => fan_percentage.clone(),
                    ServiceName::FanOscillate => fan_oscillate.clone(),
                    ServiceName::FanSetDirection => fan_direction.clone(),
                    ServiceName::FanSetPresetMode => fan_preset.clone(),
                    ServiceName::SirenTurnOn => siren_turn_on.clone(),
                    ServiceName::CameraMove => camera_move.clone(),
                    ServiceName::CameraGoToPreset => camera_preset.clone(),
                    ServiceName::ClimateSetHvacMode => climate_mode.clone(),
                    ServiceName::ClimateSetTemperature => climate_temperature.clone(),
                    ServiceName::ClimateSetHumidity => set_humidity.clone(),
                    ServiceName::ClimateSetFanMode => climate_fan.clone(),
                    ServiceName::ClimateSetSwingMode => climate_swing.clone(),
                    ServiceName::ClimateSetPresetMode => climate_preset.clone(),
                    ServiceName::WaterHeaterSetTemperature => heater_temperature.clone(),
                    ServiceName::WaterHeaterSetOperationMode => heater_mode.clone(),
                    ServiceName::HumidifierSetHumidity => set_humidity.clone(),
                    ServiceName::HumidifierSetMode => humidifier_mode.clone(),
                    ServiceName::MediaPlayerVolumeSet => volume_set.clone(),
                    ServiceName::MediaPlayerVolumeMute => volume_mute.clone(),
                    ServiceName::MediaPlayerSeek => media_seek.clone(),
                    ServiceName::MediaPlayerPlayMedia => play_media.clone(),
                    ServiceName::NotifySendMessage => notify_send.clone(),
                    ServiceName::RemoteTurnOn => remote_turn_on.clone(),
                    ServiceName::RemoteSendCommand => remote_send.clone(),
                    ServiceName::TodoAddItem => todo_add.clone(),
                    ServiceName::TodoUpdateItem => todo_update.clone(),
                    ServiceName::TodoRemoveItem => todo_remove.clone(),
                    _ => no_data.clone(),
                };
                json_schema!({
                    "if": {
                        "properties": { "service": { "const": name.as_str() } },
                        "required": ["service"],
                    },
                    "then": if name.requires_data() {
                        json_schema!({ "properties": { "data": data }, "required": ["data"] })
                    } else {
                        json_schema!({ "properties": { "data": data } })
                    },
                })
            })
            .collect();
        json_schema!({
            "type": "object",
            "description": "The core asking a protocol to act on one of its entities.",
            "properties": {
                "service": generator.subschema_for::<ServiceName>(),
                "unique_id": generator.subschema_for::<UniqueId>(),
                "data": { "type": "object", "description": "The service's parameters. Leave out when there are none." },
                "context": generator.subschema_for::<Context>(),
            },
            "required": ["service", "unique_id", "context"],
            "additionalProperties": false,
            "allOf": rules,
        })
    }
}

#[cfg(test)]
mod secret_request_tests {
    use super::*;

    #[test]
    fn an_empty_secret_path_is_refused() {
        let empty = SecretRequest {
            path: vec![],
            label: "Key".into(),
            hint: None,
            username: None,
        };
        assert!(empty.validate().is_err());
        let blank_key = SecretRequest {
            path: vec!["keys".into(), "".into()],
            label: "Key".into(),
            hint: None,
            username: None,
        };
        assert!(blank_key.validate().is_err());
        let ok = SecretRequest {
            path: vec!["keys".into(), "aa:bb".into()],
            label: "Key".into(),
            hint: None,
            username: None,
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn deserializing_an_empty_secret_path_fails() {
        let err = serde_json::from_value::<SecretRequest>(serde_json::json!({
            "path": [],
            "label": "Key"
        }));
        assert!(err.is_err(), "{err:?}");
    }
}

#[cfg(test)]
mod waiting_tests {
    use super::*;

    fn waiting(extra: serde_json::Value) -> Result<Waiting, serde_json::Error> {
        let mut value = serde_json::json!({
            "unique_id": "account",
            "name": "Tesla account",
            "reason": "Sign in to Tesla",
        });
        for (key, field) in extra.as_object().expect("an object") {
            value[key] = field.clone();
        }
        serde_json::from_value(value)
    }

    #[test]
    fn a_step_done_elsewhere_carries_a_link_and_text_to_copy() {
        let item = waiting(serde_json::json!({
            "link": { "label": "Sign in to Tesla", "url": "https://auth.tesla.com/oauth2/v3/authorize?x=1" },
            "copy": { "label": "Public key", "text": "-----BEGIN PUBLIC KEY-----\nMFkw\n-----END PUBLIC KEY-----\n" },
        }))
        .expect("valid");
        assert_eq!(item.link.expect("a link").label, "Sign in to Tesla");
        assert!(
            item.copy.expect("text").text.contains('\n'),
            "line breaks are kept"
        );
    }

    #[test]
    fn a_setup_step_says_which_it_is_and_what_finishes_it() {
        let item = waiting(serde_json::json!({ "step": 3, "action": "sign_in" })).expect("valid");
        assert_eq!(
            (item.step, item.action.as_deref()),
            (Some(3), Some("sign_in"))
        );
        let plain = serde_json::to_value(waiting(serde_json::json!({})).expect("valid"));
        assert!(plain.expect("json").get("step").is_none());
    }

    #[test]
    fn a_step_can_be_put_off_and_says_when_it_was() {
        let offered = waiting(serde_json::json!({ "later": { "action": "car_later" } }));
        let later = offered.expect("valid").later.expect("can wait");
        assert_eq!((later.action.as_str(), later.chosen), ("car_later", false));
        let put_off = serde_json::json!({ "later": { "action": "car_later", "chosen": true } });
        assert!(
            waiting(put_off)
                .expect("valid")
                .later
                .expect("waits")
                .chosen
        );
    }

    #[test]
    fn a_link_is_one_https_address_and_text_to_copy_is_small() {
        for url in [
            "http://example.com",
            "javascript:alert(1)",
            "https://",
            "https:///path",
            "https://a b",
        ] {
            assert!(
                waiting(serde_json::json!({ "link": { "label": "Go", "url": url } })).is_err(),
                "{url}"
            );
        }
        assert!(
            waiting(serde_json::json!({ "link": { "label": " ", "url": "https://x.y" } })).is_err()
        );
        let big = "k".repeat(MAX_WAITING_COPY + 1);
        assert!(waiting(serde_json::json!({ "copy": { "label": "Key", "text": big } })).is_err());
        assert!(
            waiting(serde_json::json!({ "copy": { "label": "Key", "text": "k".repeat(MAX_WAITING_COPY) } }))
                .is_ok()
        );
    }
}

#[cfg(test)]
mod connection_tests {
    use super::*;

    fn value(kind: &str, value: &str) -> Result<String, serde_json::Error> {
        serde_json::from_value::<Connection>(serde_json::json!({"kind": kind, "value": value}))
            .map(|connection| connection.value().to_owned())
    }

    #[test]
    fn every_spelling_of_an_address_is_one_value() {
        for spelling in [
            "AA:BB:CC:DD:EE:FF",
            "aa-bb-cc-dd-ee-ff",
            "aabb.ccdd.eeff",
            "0xAABBCCDDEEFF",
            " AA BB CC DD EE FF ",
        ] {
            assert_eq!(
                value("mac", spelling).expect("valid"),
                "aabbccddeeff",
                "{spelling}"
            );
        }
        assert_eq!(
            value("ieee", "0x00124b0022AABBCC").expect("valid"),
            "00124b0022aabbcc"
        );
        assert_eq!(
            value("ieee", "00:12:4b:00:22:aa:bb:cc").expect("valid"),
            "00124b0022aabbcc"
        );
    }

    #[test]
    fn a_serial_is_only_trimmed() {
        assert_eq!(value("serial", "  Ab-12:34 ").expect("valid"), "Ab-12:34");
    }

    #[test]
    fn an_empty_connection_is_refused() {
        assert!(value("mac", "").is_err());
        assert!(value("mac", " : - ").is_err());
        assert!(value("ieee", "0x").is_err());
        assert!(value("serial", "   ").is_err());
        assert!(value("bluetooth", "aa:bb").is_err(), "an unknown kind");
    }

    /// An extension that names no connections says what it always said.
    #[test]
    fn a_device_without_connections_is_written_as_before() {
        let device: DeviceDescription =
            serde_json::from_value(serde_json::json!({"unique_id": "plug", "name": "Plug"}))
                .expect("valid");
        assert!(device.connections.is_empty());
        assert_eq!(
            serde_json::to_value(&device).expect("valid"),
            serde_json::json!({"unique_id": "plug", "name": "Plug"})
        );
        let bridged: DeviceDescription = serde_json::from_value(serde_json::json!({
            "unique_id": "plug",
            "name": "Plug",
            "connections": [{"kind": "mac", "value": "AA:BB:CC:DD:EE:FF"}],
        }))
        .expect("valid");
        assert_eq!(
            serde_json::to_value(&bridged).expect("valid")["connections"],
            serde_json::json!([{"kind": "mac", "value": "aabbccddeeff"}])
        );
    }

    /// `new` leaves out the same things a message may leave out, so an extension built with it
    /// says nothing it didn't mean to.
    #[test]
    fn new_is_the_shortest_message() -> anyhow::Result<()> {
        let id = |text: &str| UniqueId::try_from(text.to_owned());
        let device = DeviceDescription::new(id("lamp")?, Name::try_from("Lamp".to_owned())?);
        assert_eq!(
            device,
            serde_json::from_value(serde_json::json!({"unique_id": "lamp", "name": "Lamp"}))?
        );

        let light = Capabilities::Light(crate::LightCapabilities::default());
        let entity =
            EntityDescription::new(id("light")?, light).with_device_unique_id(Some(id("lamp")?));
        assert_eq!(
            entity,
            serde_json::from_value(serde_json::json!({
                "unique_id": "light",
                "device_unique_id": "lamp",
                "capabilities": {"kind": "light"},
            }))?
        );

        let report = StateReport::new(id("light")?, None);
        assert_eq!(
            report,
            serde_json::from_value(serde_json::json!({"unique_id": "light", "state": null}))?
        );
        Ok(())
    }
}
