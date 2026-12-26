//! The TOML shape of each file, and the translation to and from [`Settings`].
//!
//! The files are deliberately not a mirror of the Rust types: a settings key is one quoted
//! string in TOML (`"esphome/34:98:7a:2b:09:00"`) and a pair of ids in Rust, and an area's id is
//! the table key rather than a field. Keeping the translation here means the rest of Irori never
//! sees the file format.

use std::collections::BTreeMap;

use irori_types::{
    Area, AreaId, Description, DeviceId, DeviceSettings, EntityId, EntitySettings, ExtensionId,
    ExtensionSettings, Floor, FloorId, Floorplan, GoneDevice, Handover, HomeSettings, Name,
    Placement, ProtocolId, Role, Settings, SettingsKey, Timestamp, UniqueId, User, UserId,
};
use serde::{Deserialize, Serialize};

/// A file this crate reads and writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum File {
    Irori,
    Areas,
    Floorplan,
    Devices,
    Entities,
    Secrets,
    Home,
    Users,
    Gone,
    Handovers,
}

impl File {
    /// Every file, in the order they're read.
    pub const ALL: [File; 10] = [
        File::Irori,
        File::Areas,
        File::Floorplan,
        File::Devices,
        File::Entities,
        File::Secrets,
        File::Home,
        File::Users,
        File::Gone,
        File::Handovers,
    ];

    /// The files that make up [`Settings`], which are saved together. `gone.toml` and
    /// `handovers.toml` are among them, but only written once there is something to say in
    /// them ([`File::only_when_needed`]).
    pub const SETTINGS: [File; 6] = [
        File::Areas,
        File::Floorplan,
        File::Devices,
        File::Entities,
        File::Gone,
        File::Handovers,
    ];

    /// Whether this file is left uncreated while it would say nothing: a home where no device
    /// has gone or been handed over has no `gone.toml` or `handovers.toml`, as before.
    pub fn only_when_needed(self) -> bool {
        matches!(self, File::Gone | File::Handovers)
    }

    pub fn name(self) -> &'static str {
        match self {
            File::Irori => "irori.toml",
            File::Areas => "areas.toml",
            File::Floorplan => "floorplan.toml",
            File::Devices => "devices.toml",
            File::Entities => "entities.toml",
            File::Secrets => "secrets.toml",
            File::Home => "home.toml",
            File::Users => "users.toml",
            File::Gone => "gone.toml",
            File::Handovers => "handovers.toml",
        }
    }
}

impl std::fmt::Display for File {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AreasFile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    floors: BTreeMap<FloorId, RawFloor>,
    #[serde(default)]
    areas: BTreeMap<AreaId, RawArea>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFloor {
    name: Name,
    /// 0 is the entrance level; negative is below ground.
    #[serde(default)]
    level: i8,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArea {
    name: Name,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    floor: Option<FloorId>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DevicesFile {
    #[serde(default)]
    devices: BTreeMap<DeviceId, RawDevice>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDevice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<Name>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<Description>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    area: Option<RawPlacement>,
    /// Read, never written: devices were once ignored rather than removed. Such a row is left
    /// out of what Irori reads, so the device is simply not in the home — it's listed under
    /// "+ Add device" like any other found device — and the next write drops the row.
    #[serde(default, skip_serializing)]
    ignored: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    added: bool,
}

/// `area = "hall"` for a room, `area = false` for "not in one, and don't ask the device".
///
/// A word like `"none"` would have been friendlier to read, but `none` is a perfectly good area
/// id — somebody's room could be called that — so the two have to be different types rather than
/// different strings.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum RawPlacement {
    In(AreaId),
    Nowhere(bool),
}

impl RawPlacement {
    fn of(placement: &Placement) -> Option<Self> {
        match placement {
            Placement::Unsaid => None,
            Placement::Nowhere => Some(RawPlacement::Nowhere(false)),
            Placement::In(area) => Some(RawPlacement::In(area.clone())),
        }
    }

    /// `area = true` has no meaning — "yes, a room" doesn't say which — so it's an error rather
    /// than a guess.
    fn placement(self) -> Result<Placement, String> {
        match self {
            RawPlacement::In(area) => Ok(Placement::In(area)),
            RawPlacement::Nowhere(false) => Ok(Placement::Nowhere),
            RawPlacement::Nowhere(true) => Err(
                "`area = true` does not say which room; use a room's id, or `false` for none"
                    .to_owned(),
            ),
        }
    }
}

/// `handovers.toml`: which devices stepped aside for another way of reaching the same hardware
/// (`docs/specs/config.md` §3.11). Its own file, so an Irori from before handovers, reading this
/// directory after a rollback, finds `devices.toml` as it understands it.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoversFile {
    #[serde(default)]
    handovers: BTreeMap<DeviceId, RawHandover>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHandover {
    to: DeviceId,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    entities: BTreeMap<EntityId, EntityId>,
    at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    unique_ids: BTreeMap<EntityId, irori_types::UniqueId>,
}

pub fn read_handovers(text: &str) -> Result<BTreeMap<DeviceId, Handover>, String> {
    let file: HandoversFile = toml::from_str(text).map_err(|e| e.to_string())?;
    file.handovers
        .into_iter()
        .map(|(id, raw)| {
            if raw.to == id {
                return Err(format!("`{id}` is handed over to itself"));
            }
            Ok((
                id,
                Handover {
                    to: raw.to,
                    entities: raw.entities,
                    at: raw.at,
                    since: raw.since,
                    unique_ids: raw.unique_ids,
                },
            ))
        })
        .collect()
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EntitiesFile {
    #[serde(default)]
    entities: BTreeMap<String, RawEntity>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<Name>,
}

/// `gone.toml`: devices their own protocol said were gone, kept until they come back
/// (`docs/specs/config.md` §3.2). A file of its own rather than a field in `devices.toml`, whose
/// unknown fields an older Irori refuses: going back a version leaves this file unread, and
/// the devices simply stay out of the home.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoneFile {
    #[serde(default)]
    devices: BTreeMap<DeviceId, RawGone>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGone {
    protocol: ProtocolId,
    name: Name,
    /// When its protocol said so, in RFC 3339.
    removed: String,
    /// Each entity's id, with the protocol's own id for it.
    #[serde(default)]
    entities: BTreeMap<EntityId, UniqueId>,
}

pub fn read_gone(text: &str) -> Result<BTreeMap<DeviceId, GoneDevice>, String> {
    let file: GoneFile = toml::from_str(text).map_err(|e| e.to_string())?;
    file.devices
        .into_iter()
        .map(|(id, raw)| {
            let removed = raw
                .removed
                .parse()
                .map_err(|e| format!("`{id}`: `removed`: {e}"))?;
            Ok((
                id,
                GoneDevice {
                    protocol: raw.protocol,
                    name: raw.name,
                    removed,
                    entities: raw.entities,
                },
            ))
        })
        .collect()
}

/// The plan in `floorplan.toml`: the shape of the home, as somebody drew it.
///
/// The file is the type — walls with their openings inside them, and placed devices — so there
/// is no separate TOML shape to keep in step, unlike the files whose ids are table keys. The one
/// rule beyond parsing is [`Floorplan::check`]: a hand-edited plan is held to what the editor
/// would have refused to draw.
pub fn read_floorplan(text: &str) -> Result<Floorplan, String> {
    let plan: Floorplan = toml::from_str(text).map_err(|e| e.to_string())?;
    plan.check().map_err(|e| e.to_string())?;
    Ok(plan)
}

/// The floors and rooms in `areas.toml`, each ordered by id.
pub fn read_areas(text: &str) -> Result<(Vec<Floor>, Vec<Area>), String> {
    let file: AreasFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let floors = file
        .floors
        .into_iter()
        .map(|(id, raw)| Floor {
            id,
            name: raw.name,
            level: raw.level,
        })
        .collect();
    let areas = file
        .areas
        .into_iter()
        .map(|(id, raw)| Area {
            id,
            name: raw.name,
            floor_id: raw.floor,
        })
        .collect();
    Ok((floors, areas))
}

pub fn read_devices(text: &str) -> Result<BTreeMap<DeviceId, DeviceSettings>, String> {
    let file: DevicesFile = toml::from_str(text).map_err(|e| e.to_string())?;
    file.devices
        .into_iter()
        .filter(|(_, raw)| !raw.ignored)
        .map(|(id, raw)| {
            let area = match raw.area {
                Some(raw) => raw.placement().map_err(|e| format!("`{id}`: {e}"))?,
                None => Placement::Unsaid,
            };
            Ok((
                id,
                DeviceSettings {
                    name: raw.name,
                    description: raw.description,
                    area,
                    added: raw.added,
                },
            ))
        })
        .collect()
}

pub fn read_entities(text: &str) -> Result<BTreeMap<SettingsKey, EntitySettings>, String> {
    let file: EntitiesFile = toml::from_str(text).map_err(|e| e.to_string())?;
    file.entities
        .into_iter()
        .map(|(key, raw)| {
            let key: SettingsKey = key.parse().map_err(|e| format!("`{key}`: {e}"))?;
            Ok((key, EntitySettings { name: raw.name }))
        })
        .collect()
}

/// Where the home is and its time zone, from `home.toml` (`docs/specs/config.md` §3.9). The
/// file is the type, so there is no separate TOML shape.
pub fn read_home(text: &str) -> Result<HomeSettings, String> {
    toml::from_str(text).map_err(|e| e.to_string())
}

/// `home.toml`'s text, ready to write.
pub fn write_home(home: &HomeSettings) -> String {
    format!(
        "# Where your home is, and its time zone. Automations use these: a time of day needs\n\
         # the time zone, sunrise and sunset need the location as well.\n\
         #\n\
         # Written by Irori, and yours to edit: changes are picked up within a couple of seconds.\n\
         # Comments and ordering do not survive a rewrite. See docs/specs/config.md.\n\n{}",
        toml::to_string_pretty(home).unwrap_or_default()
    )
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UsersFile {
    #[serde(default)]
    users: BTreeMap<UserId, RawUser>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUser {
    name: Name,
    role: Role,
    /// Absent: the whole home (`docs/specs/access.md` §1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    areas: Option<Vec<AreaId>>,
}

/// The people in `users.toml`, ordered by id (`docs/specs/config.md` §3.10). A file with people
/// in it and no owner is refused whole: nobody could then change it from the page.
pub fn read_users(text: &str) -> Result<Vec<User>, String> {
    let file: UsersFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let users: Vec<User> = file
        .users
        .into_iter()
        .map(|(id, raw)| User {
            id,
            name: raw.name,
            role: raw.role,
            areas: raw.areas,
        })
        .collect();
    irori_types::check_users(&users).map_err(|e| e.to_string())?;
    Ok(users)
}

/// `users.toml`'s text, ready to write.
pub fn write_users(users: &[User]) -> String {
    let file = UsersFile {
        users: users
            .iter()
            .map(|user| {
                (
                    user.id.clone(),
                    RawUser {
                        name: user.name.clone(),
                        role: user.role,
                        areas: user.areas.clone(),
                    },
                )
            })
            .collect(),
    };
    format!(
        "# The people allowed into your home. An owner runs it; a user sees and controls devices,\n\
         # in the whole home or, with `areas = [\"hall\"]`, only in those rooms. Passwords are not\n\
         # here: they are kept, hashed, in secrets.toml.\n\
         #\n\
         # Written by Irori, and yours to edit: changes are picked up within a couple of seconds.\n\
         # Comments and ordering do not survive a rewrite. See docs/specs/config.md.\n\n{}",
        toml::to_string_pretty(&file).unwrap_or_default()
    )
}

/// Settings for Irori itself, from `irori.toml` (`docs/specs/config.md` §3.5).
///
/// The page may rewrite the `[recorder]` section and nothing else in this file.
/// `allow_unauthenticated_lan` lives in `[server]`, and a page that could set it would let anyone
/// who can reach Irori open it to the whole network. The general writer still refuses the file
/// for that reason; history retention goes through [`upsert_recorder`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IroriSettings {
    #[serde(default)]
    pub server: ServerSettings,
    #[serde(default)]
    pub extensions: ExtensionsSection,
    #[serde(default)]
    pub devices: DevicesSection,
    #[serde(default)]
    pub recorder: RecorderSection,
    #[serde(default)]
    pub audit: AuditSection,
    #[serde(default)]
    pub updates: UpdatesSection,
}

/// `[devices]`. Nothing in it is used any more: a device joins the home only when a person adds
/// it from "+ Add device" (`docs/specs/config.md` §3.5).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevicesSection {
    /// `new = "ask"` or `"add"`, from when a found device could join on its own. Still read, so
    /// an old `irori.toml` isn't refused over it, and Irori says once that it does nothing.
    #[serde(default)]
    pub new: Option<String>,
}

/// `[server]`: what command-line flags also say. A flag, or its environment variable, wins over
/// the file; the file wins over the default. Read at startup only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSettings {
    pub bind: Option<std::net::SocketAddr>,
    /// Tried only if `bind` is in use: a fallback address to listen on instead of failing.
    /// Also auto-stepped past (see `crates/irori/src/main.rs`).
    pub bind_fallback: Option<std::net::SocketAddr>,
    /// Relative to the config directory.
    pub data: Option<std::path::PathBuf>,
    pub allow_unauthenticated_lan: Option<bool>,
    /// Serve over https, with the certificate in the data directory (made the first time if
    /// there is none).
    pub tls: Option<bool>,
    pub log_level: Option<LogLevel>,
    /// Who can open the terminal. Missing is [`TerminalAccess::Local`].
    pub terminal: Option<TerminalAccess>,
}

/// From where an owner can open the terminal in Irori's page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalAccess {
    /// Only from this machine, or over HTTPS.
    #[default]
    Local,
    /// Also over plain HTTP from the network.
    Any,
    /// Nobody.
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

/// `[updates]`. Whether Irori looks for newer releases of itself and its extensions. Read at
/// startup.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatesSection {
    /// Look on its own: once after starting and twice a day, one request to GitHub for each. A
    /// missing value is `true`. Off, Irori still looks when asked to (`update.check`).
    #[serde(default = "default_check")]
    pub check: bool,
}

fn default_check() -> bool {
    true
}

impl Default for UpdatesSection {
    fn default() -> Self {
        Self {
            check: default_check(),
        }
    }
}

/// `[recorder]`. How long entity history is kept. Applied while Irori runs: the Settings page
/// rewrites this section, and an edit of the file is picked up within a couple of seconds.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecorderSection {
    /// Days of detailed history to keep: every change, and a five-minute summary for a sensor
    /// that measures or counts. A day is 24 hours. At least 1; a missing value is 10.
    #[serde(default = "default_retain_days")]
    pub retain_days: u32,
    /// Days of hourly summaries to keep. Absent means they are kept. When set, at least 1 and
    /// at least `retain_days`.
    #[serde(default)]
    pub summary_days: Option<u32>,
}

fn default_retain_days() -> u32 {
    10
}

/// `[audit]`. How long the activity log is kept and how large it may grow
/// (`docs/specs/access.md` §3.2). Applied while Irori runs, like `[recorder]`; the page does not
/// rewrite it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditSection {
    /// Days to keep a row. At least 1; a missing value is 90. Never shorter than
    /// `[recorder] retain_days`, which a state change's "who" is read back from: a shorter
    /// value is raised to it where the log is pruned.
    #[serde(default = "default_audit_days")]
    pub retain_days: u32,
    /// The most rows to keep, oldest going first. At least 1000; a missing value is 100000.
    #[serde(default = "default_audit_rows")]
    pub max_rows: u32,
}

fn default_audit_days() -> u32 {
    90
}

fn default_audit_rows() -> u32 {
    100_000
}

impl Default for AuditSection {
    fn default() -> Self {
        Self {
            retain_days: default_audit_days(),
            max_rows: default_audit_rows(),
        }
    }
}

impl AuditSection {
    /// The fewest rows a log may be held to: less than this would drop a day's ordinary use.
    pub const LEAST_ROWS: u32 = 1000;

    pub fn check(&self) -> Result<(), String> {
        if self.retain_days == 0 {
            return Err("audit.retain_days must be at least 1".to_owned());
        }
        if self.max_rows < Self::LEAST_ROWS {
            return Err(format!(
                "audit.max_rows must be at least {}",
                Self::LEAST_ROWS
            ));
        }
        Ok(())
    }

    /// The days a row is kept for, given how long history is: never fewer.
    pub fn days_given(&self, recorder: &RecorderSection) -> u32 {
        self.retain_days.max(recorder.retain_days)
    }
}

impl Default for RecorderSection {
    fn default() -> Self {
        Self {
            retain_days: default_retain_days(),
            summary_days: None,
        }
    }
}

impl RecorderSection {
    /// Whether these settings can be stored. `0` is refused. Hourly summaries are kept at least
    /// as long as the detailed history, or forever when `summary_days` is left out.
    pub fn check(&self) -> Result<(), String> {
        if self.retain_days == 0 {
            return Err("recorder.retain_days must be at least 1".to_owned());
        }
        if let Some(days) = self.summary_days {
            if days == 0 {
                return Err(
                    "recorder.summary_days must be at least 1, or be left out to keep hourly summaries"
                        .to_owned(),
                );
            }
            if days < self.retain_days {
                return Err(
                    "recorder.summary_days must be at least retain_days. Leave it out to keep hourly summaries"
                        .to_owned(),
                );
            }
        }
        Ok(())
    }
}

/// Replaces the `[recorder]` section of `text`, or appends one. Every other line is kept,
/// including comments: this file also holds `[server]`, and rewriting it whole would drop those.
pub fn upsert_recorder(text: &str, section: &RecorderSection) -> String {
    let mut block = format!("[recorder]\nretain_days = {}\n", section.retain_days);
    if let Some(days) = section.summary_days {
        block.push_str(&format!("summary_days = {days}\n"));
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let start = lines
        .iter()
        .position(|line| section_name(line) == Some("recorder"));
    let Some(start) = start else {
        let mut out = text.to_owned();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(&block);
        return out;
    };
    let end = lines
        .iter()
        .skip(start + 1)
        .position(|line| section_name(line).is_some())
        .map_or(lines.len(), |offset| start + 1 + offset);
    let mut out = String::new();
    for line in &lines[..start] {
        out.push_str(line);
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if out.ends_with("\n") && !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(&block);
    if end < lines.len() && !out.ends_with('\n') {
        out.push('\n');
    }
    for line in &lines[end..] {
        out.push_str(line);
    }
    out
}

/// The TOML table a line opens, when the line is a section header. A comment is not one.
fn section_name(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.starts_with('#') {
        return None;
    }
    let rest = trimmed.strip_prefix('[')?;
    let (name, _) = rest.split_once(']')?;
    let name = name.trim();
    if name.is_empty() || name.contains('[') || name.contains(']') {
        return None;
    }
    Some(name)
}

/// `[extensions]`. Applied while Irori runs: disabling one stops it, enabling it starts it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionsSection {
    /// Extensions that stay off. Every built-in extension is on unless it's named here.
    #[serde(default)]
    pub disabled: std::collections::BTreeSet<ExtensionId>,
}

pub fn read_irori(text: &str) -> Result<IroriSettings, String> {
    let settings: IroriSettings = toml::from_str(text).map_err(|e| e.to_string())?;
    settings.recorder.check()?;
    settings.audit.check()?;
    Ok(settings)
}

/// Each extension's table in `secrets.toml`.
///
/// Parse errors say where, never what: TOML's own messages quote the offending line, and in
/// this file that line is somebody's key, on its way to a log.
pub fn read_secrets(text: &str) -> Result<ExtensionSettings, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| {
        let at = e.span().map_or_else(String::new, |span| {
            let line = text[..span.start.min(text.len())].lines().count().max(1);
            format!(" on line {line}")
        });
        format!("is not valid TOML{at}: {}", e.message())
    })?;
    let mut tables = std::collections::BTreeMap::new();
    for (extension, value) in table {
        let id: ExtensionId = extension
            .parse()
            .map_err(|e| format!("`[{extension}]` is not an extension id: {e}"))?;
        let toml::Value::Table(inner) = value else {
            return Err(format!(
                "`{extension}` has to be a table (`[{extension}]`), holding that extension's secrets"
            ));
        };
        // TOML's types all have a JSON form apart from dates, which no secret is.
        let serde_json::Value::Object(inner) = serde_json::to_value(inner)
            .map_err(|_| format!("`[{extension}]` holds something that is not a plain value"))?
        else {
            unreachable!("a TOML table becomes a JSON object");
        };
        tables.insert(id, inner);
    }
    Ok(ExtensionSettings::new(tables))
}

/// One extension's `extensions/<id>.toml`: its settings that aren't secret.
pub fn read_extension(text: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    match serde_json::to_value(table) {
        Ok(serde_json::Value::Object(map)) => Ok(map),
        _ => Err("holds something that is not a plain value".to_owned()),
    }
}

/// An `extensions/<id>.toml` file's text, ready to write. `Err` if `settings` holds something
/// TOML can't represent (a JSON `null`, most likely — a schema-valid value for any `Option<T>`
/// field, but one TOML has no way to write down) — the caller must not fall back to writing an
/// empty body in that case, which would silently erase every other setting already saved.
pub fn write_extension(
    extension: &ExtensionId,
    settings: &serde_json::Map<String, serde_json::Value>,
) -> Result<String, String> {
    let body = toml::to_string_pretty(settings).map_err(|e| e.to_string())?;
    Ok(format!(
        "# Settings for the `{extension}` extension that are not secret. Secrets for it go in\n\
         # secrets.toml, under [{extension}].\n\
         #\n\
         # Written by Irori, and yours to edit: changes are picked up within a couple of seconds, and\n\
         # the extension restarts with them. See docs/specs/config.md.\n\n{body}"
    ))
}

/// `secrets.toml`'s text, ready to write.
pub fn write_secrets(secrets: &ExtensionSettings) -> String {
    let body = toml::to_string_pretty(secrets.tables()).unwrap_or_default();
    format!(
        "# Secrets for extensions: encryption keys, passwords, tokens. One table per extension.\n\
         #\n\
         # Keep this file out of git, and out of anywhere else it could be read. Irori creates it\n\
         # readable by its own user only.\n\
         # Written by Irori, and yours to edit: changes are picked up within a couple of seconds.\n\
         # See docs/specs/config.md.\n\n{body}"
    )
}

/// One file's text, ready to write. Entries that say nothing are left out rather than written as
/// empty tables.
pub fn write(file: File, settings: &Settings) -> String {
    let body = match file {
        File::Areas => toml::to_string_pretty(&AreasFile {
            floors: settings
                .floors
                .iter()
                .map(|floor| {
                    (
                        floor.id.clone(),
                        RawFloor {
                            name: floor.name.clone(),
                            level: floor.level,
                        },
                    )
                })
                .collect(),
            areas: settings
                .areas
                .iter()
                .map(|area| {
                    (
                        area.id.clone(),
                        RawArea {
                            name: area.name.clone(),
                            floor: area.floor_id.clone(),
                        },
                    )
                })
                .collect(),
        }),
        File::Devices => toml::to_string_pretty(&DevicesFile {
            devices: settings
                .devices
                .iter()
                .filter(|(_, device)| !device.is_empty())
                .map(|(id, device)| {
                    (
                        id.clone(),
                        RawDevice {
                            name: device.name.clone(),
                            description: device.description.clone(),
                            area: RawPlacement::of(&device.area),
                            ignored: false,
                            added: device.added,
                        },
                    )
                })
                .collect(),
        }),
        // Not `to_string_pretty`, which puts every number of a coordinate on its own line: a
        // plan is nothing but coordinates, and `from = [0, 0]` is the point of writing it in
        // whole centimetres in the first place.
        File::Floorplan => toml::to_string(&settings.floorplan),
        File::Handovers => toml::to_string_pretty(&HandoversFile {
            handovers: settings
                .handovers
                .iter()
                .map(|(id, handover)| {
                    (
                        id.clone(),
                        RawHandover {
                            to: handover.to.clone(),
                            entities: handover.entities.clone(),
                            at: handover.at,
                            since: handover.since,
                            unique_ids: handover.unique_ids.clone(),
                        },
                    )
                })
                .collect(),
        }),
        File::Secrets => unreachable!("secrets are written by `write_secrets`"),
        File::Irori => unreachable!("irori.toml is only ever read"),
        File::Home => unreachable!("home.toml is written by `write_home`"),
        File::Users => unreachable!("users.toml is written by `write_users`"),
        File::Gone => toml::to_string_pretty(&GoneFile {
            devices: settings
                .gone
                .iter()
                .map(|(id, gone)| {
                    (
                        id.clone(),
                        RawGone {
                            protocol: gone.protocol.clone(),
                            name: gone.name.clone(),
                            removed: gone.removed.to_string(),
                            entities: gone.entities.clone(),
                        },
                    )
                })
                .collect(),
        }),
        File::Entities => toml::to_string_pretty(&EntitiesFile {
            entities: settings
                .entities
                .iter()
                .filter(|(_, entity)| !entity.is_empty())
                .map(|(key, entity)| {
                    (
                        key.to_string(),
                        RawEntity {
                            name: entity.name.clone(),
                        },
                    )
                })
                .collect(),
        }),
    };
    // These types are maps of plain strings and options; serialization can't fail. An empty
    // string rather than a panic if it somehow did: losing one file beats taking the server down.
    format!("{}{}", preamble(file), body.unwrap_or_default())
}

fn preamble(file: File) -> String {
    let what = match file {
        File::Areas => "The floors and rooms of your home.",
        File::Floorplan => {
            "The plan of your home, a floor at a time: the walls, the doors and windows in\n\
             # them, the rooms traced out, and where your devices sit. Floor and room ids are\n\
             # the ones in areas.toml.\n\
             #\n\
             # Every measurement is in whole centimetres, and a point is written `[x, y]` —\n\
             # x rightwards, y downwards. A door's `at` is how far along its wall the middle\n\
             # of it is, measured from the wall's `from` end. A room's `points` are its\n\
             # corners in order; the last joins back to the first."
        }
        File::Devices => {
            "What you have said about your devices: what each is called, what it is for, and which\n\
             # room it is in. Each key is the device's id, the same one its page and the API use."
        }
        File::Entities => {
            "What you have said about individual entities.\n\
             # Each key is `<protocol>/<the protocol's own id for the entity>`."
        }
        File::Gone => {
            "Devices removed by their extension, not by a user. Each retains its name, room,\n\
             # floorplan position and history until it is reported again, a user selects Forget\n\
             # now on the Devices page, or 30 days pass. Deleting a table here deletes nothing:\n\
             # the device is no longer listed, and its settings and history remain."
        }
        File::Handovers => {
            "Devices handed over to another way of reaching the same hardware, usually from a\n\
             # bridge to Irori's own extension. Each key is the device that stepped aside, `to` the\n\
             # one that took over, and `entities` which entity stands for which. Hand a device\n\
             # back from its page rather than by editing this: the page rewrites the automations\n\
             # that use it too."
        }
        File::Secrets | File::Home | File::Users => {
            unreachable!("this file has its own preamble")
        }
        File::Irori => unreachable!("irori.toml is only ever read"),
    };
    format!(
        "# {what}\n\
         #\n\
         # Written by Irori, and yours to edit: changes are picked up within a couple of seconds.\n\
         # Comments and ordering do not survive a rewrite. See docs/specs/config.md.\n\n"
    )
}

#[cfg(test)]
mod tests {
    use irori_types::{Opening, OpeningKind, PlacedDevice, Point, Wall};

    use super::*;

    fn key(s: &str) -> SettingsKey {
        s.parse().expect("a valid settings key")
    }

    fn name(s: &str) -> Name {
        s.parse().expect("a valid name")
    }

    fn area_id(s: &str) -> AreaId {
        s.parse().expect("a valid area id")
    }

    #[test]
    fn a_users_rooms_are_read_and_written_and_absent_means_the_whole_home() {
        let users = read_users(
            "[users.nico]\nname = \"Nico\"\nrole = \"owner\"\n\n\
             [users.leo]\nname = \"Leo\"\nrole = \"user\"\nareas = [\"leos_room\", \"hall\"]\n\n\
             [users.guest]\nname = \"A guest\"\nrole = \"user\"\n\n\
             [users.visitor]\nname = \"A visitor\"\nrole = \"user\"\nareas = []\n",
        )
        .expect("valid");
        let rooms = |id: &str| {
            users
                .iter()
                .find(|user| user.id.as_str() == id)
                .and_then(|user| user.areas.clone())
        };
        assert_eq!(rooms("nico"), None);
        assert_eq!(rooms("guest"), None, "absent is the whole home");
        assert_eq!(rooms("visitor"), Some(vec![]), "empty is no rooms at all");
        assert_eq!(
            rooms("leo"),
            Some(vec![area_id("leos_room"), area_id("hall")]),
            "the order a person gave is the order kept"
        );
        // Written and read again: the same people, and no `areas` line for those without one.
        let text = write_users(&users);
        assert_eq!(read_users(&text).expect("round trip"), users);
        assert_eq!(
            text.lines()
                .filter(|line| line.starts_with("areas = "))
                .count(),
            2,
            "{text}"
        );
        // A file that gives an owner some rooms, or one room twice, is refused whole.
        let why =
            read_users("[users.nico]\nname = \"Nico\"\nrole = \"owner\"\nareas = [\"hall\"]\n")
                .expect_err("an owner");
        assert!(why.contains("take `areas` out"), "{why}");
        let why = read_users(
            "[users.nico]\nname = \"Nico\"\nrole = \"owner\"\n\n\
             [users.leo]\nname = \"Leo\"\nrole = \"user\"\nareas = [\"hall\", \"hall\"]\n",
        )
        .expect_err("twice");
        assert!(why.contains("`hall` twice"), "{why}");
    }

    #[test]
    fn irori_toml_reads_the_shape_the_spec_shows() {
        let settings = read_irori(
            "[server]\nbind = \"0.0.0.0:8480\"\nbind_fallback = \"0.0.0.0:8481\"\n\
             log_level = \"debug\"\nallow_unauthenticated_lan = true\ndata = \"/var/lib/irori\"\n\n\
             [extensions]\ndisabled = [\"demo\"]\n",
        )
        .expect("valid");
        assert_eq!(
            settings.server.bind,
            Some("0.0.0.0:8480".parse().expect("valid"))
        );
        assert_eq!(
            settings.server.bind_fallback,
            Some("0.0.0.0:8481".parse().expect("valid"))
        );
        assert_eq!(settings.server.log_level, Some(LogLevel::Debug));
        assert!(
            settings
                .extensions
                .disabled
                .contains(&"demo".parse().expect("valid"))
        );
        assert_eq!(read_irori("").expect("empty"), IroriSettings::default());
        assert!(read_irori("[server]\nlog_level = \"loud\"\n").is_err());
        assert!(read_irori("[server]\nport = 80\n").is_err());
        // From when a found device could join on its own: still read, so the file isn't
        // refused, but it no longer decides anything.
        let adding = read_irori("[devices]\nnew = \"add\"\n").expect("still valid");
        assert_eq!(adding.devices.new.as_deref(), Some("add"));
        assert_eq!(IroriSettings::default().devices.new, None);
        assert_eq!(settings.recorder.retain_days, 10);
        assert_eq!(settings.recorder.summary_days, None);
    }

    #[test]
    fn recorder_retention_defaults_to_ten_days_and_refuses_zero() {
        let empty = read_irori("").expect("empty").recorder;
        assert_eq!(empty.retain_days, 10);
        assert_eq!(empty.summary_days, None);
        assert_eq!(
            read_irori("[recorder]\nretain_days = 30\n")
                .expect("valid")
                .recorder
                .retain_days,
            30
        );
        assert_eq!(
            read_irori("[recorder]\nretain_days = 30\nsummary_days = 365\n")
                .expect("valid")
                .recorder
                .summary_days,
            Some(365)
        );
        assert!(read_irori("[recorder]\nretain_days = 0\n").is_err());
        assert!(read_irori("[recorder]\nretain_days = \"week\"\n").is_err());
        assert!(read_irori("[recorder]\nretain_days = 30\nsummary_days = 0\n").is_err());
        assert!(read_irori("[recorder]\nretain_days = 30\nsummary_days = 7\n").is_err());
    }

    #[test]
    fn the_activity_log_is_kept_ninety_days_and_a_hundred_thousand_rows_unless_told() {
        let empty = read_irori("").expect("empty").audit;
        assert_eq!((empty.retain_days, empty.max_rows), (90, 100_000));
        let told = read_irori("[audit]\nretain_days = 365\nmax_rows = 5000\n")
            .expect("valid")
            .audit;
        assert_eq!((told.retain_days, told.max_rows), (365, 5000));
        assert!(read_irori("[audit]\nretain_days = 0\n").is_err());
        assert!(read_irori("[audit]\nmax_rows = 999\n").is_err());
        assert!(read_irori("[audit]\nkeep = 3\n").is_err());
    }

    /// History is read back to say who did what, so the log is never kept for less time.
    #[test]
    fn the_log_is_kept_at_least_as_long_as_history() {
        let settings = read_irori("[recorder]\nretain_days = 120\n[audit]\nretain_days = 30\n")
            .expect("valid");
        assert_eq!(settings.audit.days_given(&settings.recorder), 120);
        let longer = read_irori("[audit]\nretain_days = 365\n").expect("valid");
        assert_eq!(longer.audit.days_given(&longer.recorder), 365);
    }

    #[test]
    fn rewriting_recorder_keeps_the_rest_of_irori_toml() {
        let text = "# keep me\n[server]\nbind = \"127.0.0.1:8480\"\n\n[extensions]\ndisabled = [\"demo\"]\n";
        let written = upsert_recorder(
            text,
            &RecorderSection {
                retain_days: 14,
                summary_days: Some(365),
            },
        );
        assert!(written.contains("# keep me\n"), "{written}");
        assert!(written.contains("bind = \"127.0.0.1:8480\""), "{written}");
        assert!(written.contains("[extensions]"), "{written}");
        assert!(written.contains("retain_days = 14\n"), "{written}");
        assert!(written.contains("summary_days = 365\n"), "{written}");
        let again = upsert_recorder(
            &written,
            &RecorderSection {
                retain_days: 10,
                summary_days: None,
            },
        );
        assert!(!again.contains("summary_days"), "{again}");
        assert!(again.contains("# keep me\n"), "{again}");
        assert!(again.contains("disabled = [\"demo\"]"), "{again}");
        let settings = read_irori(&again).expect("still valid");
        assert_eq!(settings.recorder.retain_days, 10);
        assert_eq!(settings.recorder.summary_days, None);
        assert_eq!(
            settings.server.bind,
            Some("127.0.0.1:8480".parse().expect("the bind survived"))
        );
    }

    #[test]
    fn secrets_are_one_table_per_extension() {
        let secrets =
            read_secrets("[esphome.keys]\n\"00:11:22:33:44:55\" = \"c2VjcmV0\"\n").expect("valid");
        assert_eq!(
            secrets.of(&"esphome".parse().expect("a valid id")),
            serde_json::json!({"keys": {"00:11:22:33:44:55": "c2VjcmV0"}})
        );
        assert_eq!(
            read_secrets(&write_secrets(&secrets)).expect("valid"),
            secrets
        );
    }

    #[test]
    fn a_secret_outside_a_table_or_under_a_bad_id_is_refused() {
        assert!(read_secrets("key = \"abc\"\n").is_err());
        assert!(read_secrets("[Not_An_Id]\nkey = \"abc\"\n").is_err());
    }

    /// TOML's errors quote the line they're about, and in this file that line is a secret.
    #[test]
    fn a_broken_secrets_file_is_described_without_quoting_it() {
        let error = read_secrets("[esphome.keys]\nmac = \"c2VjcmV0LWtleQ\n").expect_err("broken");
        assert!(!error.contains("c2VjcmV0"), "{error}");
        assert!(error.contains("line 2"), "{error}");
    }

    #[test]
    fn areas_read_from_the_shape_the_spec_shows() {
        let (floors, areas) = read_areas(
            "[floors.ground]\nname = \"Ground floor\"\nlevel = 0\n\n\
             [floors.cellar]\nname = \"Cellar\"\nlevel = -1\n\n\
             [areas.hall]\nname = \"Hall\"\nfloor = \"ground\"\n\n\
             [areas.kitchen]\nname = \"Kitchen\"\n",
        )
        .expect("valid");
        assert_eq!(floors.len(), 2);
        assert_eq!(floors[0].id.as_str(), "cellar");
        assert_eq!(floors[0].level, -1);
        assert_eq!(
            areas[0].floor_id.as_ref().map(FloorId::as_str),
            Some("ground")
        );
        assert_eq!(areas.len(), 2);
        assert_eq!(areas[0].id.as_str(), "hall");
        assert_eq!(areas[1].name.as_str(), "Kitchen");
    }

    #[test]
    fn devices_read_from_the_shape_the_spec_shows() {
        let devices = read_devices(
            "[devices.esphome_34_98_7a_2b_09_00]\nname = \"Hallway radar\"\ndescription = \"By the door\"\narea = \"hall\"\n",
        )
        .expect("valid");
        let settings = devices
            .get(
                &"esphome_34_98_7a_2b_09_00"
                    .parse::<DeviceId>()
                    .expect("valid"),
            )
            .expect("the device");
        assert_eq!(
            settings.name.as_ref().map(Name::as_str),
            Some("Hallway radar")
        );
        assert_eq!(settings.area.area().map(AreaId::as_str), Some("hall"));
    }

    #[test]
    fn a_missing_file_and_an_empty_one_say_the_same_thing() {
        assert_eq!(read_areas("").expect("valid"), (vec![], vec![]));
        assert!(read_devices("").expect("valid").is_empty());
        assert!(read_entities("").expect("valid").is_empty());
    }

    /// A typo shouldn't be read as "you said nothing": `deny_unknown_fields` is what makes
    /// `nme = "Hall"` an error a person can see rather than a silent no-op.
    #[test]
    fn a_misspelled_field_is_an_error_rather_than_silence() {
        assert!(read_areas("[areas.hall]\nnme = \"Hall\"\n").is_err());
        assert!(read_devices("[devices.\"demo/lamp\"]\nroom = \"hall\"\n").is_err());
        assert!(read_devices("[device.\"demo/lamp\"]\nname = \"Lamp\"\n").is_err());
    }

    /// A device is written under its id, which is a slug; the old `<protocol>/<handle>` form
    /// isn't one, and says so rather than being read as a device nobody has.
    #[test]
    fn a_device_key_that_isnt_a_device_id_names_itself_in_the_error() {
        let error = read_devices("[devices.\"esphome/34:98:7a\"]\nname = \"Lamp\"\n")
            .expect_err("not a device id");
        assert!(error.contains("esphome/34:98:7a"), "{error}");
        let error = read_entities("[entities.lamp]\nname = \"Lamp\"\n").expect_err("no protocol");
        assert!(error.contains("lamp"), "{error}");
    }

    /// Devices were once ignored rather than removed. Such a row still reads — refusing the file
    /// would throw away every other device's name — but the device isn't in the home: it's
    /// listed as found, to be added again, and the next write drops the row.
    #[test]
    fn a_row_from_when_devices_could_be_ignored_leaves_the_device_out() {
        let devices = read_devices(
            "[devices.demo_plug]\nname = \"Plug\"\nignored = true\nadded = true\n\n\
             [devices.demo_lamp]\nadded = true\n",
        )
        .expect("still valid");
        let plug: DeviceId = "demo_plug".parse().expect("valid");
        assert!(!devices.contains_key(&plug), "{devices:?}");
        assert!(devices.contains_key(&"demo_lamp".parse::<DeviceId>().expect("valid")));
        let written = write(
            File::Devices,
            &Settings {
                devices,
                ..Settings::default()
            },
        );
        assert!(!written.contains("ignored"), "{written}");
        assert!(!written.contains("demo_plug"), "{written}");
    }

    #[test]
    fn what_is_written_reads_back_the_same() {
        let settings = Settings {
            gone: Default::default(),
            ask_before_adding: false,
            floors: vec![Floor {
                id: "ground".parse().expect("valid"),
                name: name("Ground floor"),
                level: 0,
            }],
            areas: vec![Area {
                id: area_id("hall"),
                name: name("Hall"),
                floor_id: Some("ground".parse().expect("valid")),
            }],
            floorplan: a_plan(),
            devices: [(
                "esphome_34_98_7a_2b_09_00"
                    .parse::<DeviceId>()
                    .expect("valid"),
                DeviceSettings {
                    added: false,
                    name: Some(name("Hallway radar")),
                    description: Some("By the door".parse().expect("valid")),
                    area: Placement::In(area_id("hall")),
                },
            )]
            .into(),
            entities: [(
                key("esphome/34:98:7a:2b:09:00-binary_sensor-1594977085"),
                EntitySettings {
                    name: Some(name("Hallway occupancy")),
                },
            )]
            .into(),
            handovers: [(
                "homeassistant_0f1e2d3c".parse::<DeviceId>().expect("valid"),
                Handover {
                    to: "esphome_34_98_7a_2b_09_00".parse().expect("valid"),
                    entities: [(
                        "binary_sensor.homeassistant_0f1e2d3c_occupancy"
                            .parse()
                            .expect("valid"),
                        "binary_sensor.esphome_34_98_7a_2b_09_00_occupancy"
                            .parse()
                            .expect("valid"),
                    )]
                    .into(),
                    at: "2026-11-20T09:30:00Z".parse().expect("valid"),
                    since: Some("2026-11-02T18:00:00Z".parse().expect("valid")),
                    unique_ids: [(
                        "binary_sensor.homeassistant_0f1e2d3c_occupancy"
                            .parse()
                            .expect("valid"),
                        "0f1e2d3c-occupancy".parse().expect("valid"),
                    )]
                    .into(),
                },
            )]
            .into(),
        };

        assert_eq!(
            read_areas(&write(File::Areas, &settings)).expect("valid"),
            (settings.floors.clone(), settings.areas.clone())
        );
        assert_eq!(
            read_devices(&write(File::Devices, &settings)).expect("valid"),
            settings.devices
        );
        assert_eq!(
            read_entities(&write(File::Entities, &settings)).expect("valid"),
            settings.entities
        );
        assert_eq!(
            read_floorplan(&write(File::Floorplan, &settings)).expect("valid"),
            settings.floorplan
        );
        assert_eq!(
            read_handovers(&write(File::Handovers, &settings)).expect("valid"),
            settings.handovers
        );
    }

    #[test]
    fn a_device_handed_over_to_itself_is_refused() {
        let refused = read_handovers("[handovers.demo_lamp]\nto = \"demo_lamp\"\n");
        assert!(refused.is_err(), "{refused:?}");
    }

    /// Two floors: a wall with a door in it, a wall without, a room traced out, and a device
    /// standing in it.
    fn a_plan() -> Floorplan {
        let mut front = Wall::new(Point::new(0, 0), Point::new(400, 0));
        front
            .openings
            .push(Opening::new(OpeningKind::Door, 200, 80));
        let ground = irori_types::Level {
            walls: vec![front, Wall::new(Point::new(400, 0), Point::new(400, 300))],
            areas: vec![irori_types::PlacedArea {
                area: "kitchen".parse().expect("valid"),
                points: vec![
                    Point::new(0, 0),
                    Point::new(400, 0),
                    Point::new(400, 300),
                    Point::new(0, 300),
                ],
                label: Point::new(0, 0),
                tint: Some(irori_types::Tint::Moss),
            }],
            devices: vec![PlacedDevice {
                facing: Some(90),
                ..PlacedDevice::new("demo_lamp".parse().expect("valid"), Point::new(120, 90))
            }],
        };
        // A door that has been told which way it swings and which sensor to follow.
        let mut landing = Wall::new(Point::new(0, 0), Point::new(400, 0));
        landing.openings.push(Opening {
            side: irori_types::Side::Right,
            hinge: irori_types::Hinge::Far,
            sensor: Some("binary_sensor.landing_door".parse().expect("valid")),
            ..Opening::new(OpeningKind::Door, 120, 80)
        });
        let upstairs = irori_types::Level {
            walls: vec![landing],
            ..Default::default()
        };
        Floorplan {
            floors: [
                ("ground".parse().expect("valid"), ground),
                ("upstairs".parse().expect("valid"), upstairs),
            ]
            .into(),
        }
    }

    /// The plan is the one file whose *written* shape is worth pinning down: it is the type
    /// serialized straight out, so a change to the type changes the file, and a person editing
    /// their home by hand has to be able to read it.
    #[test]
    fn a_plan_is_written_in_centimetres_a_person_can_read() {
        let settings = Settings {
            floorplan: a_plan(),
            ..Settings::default()
        };
        let written = write(File::Floorplan, &settings);
        for line in [
            "[[floors.ground.walls]]",
            "from = [0, 0]",
            "to = [400, 0]",
            "thickness = 10",
            "[[floors.ground.walls.openings]]",
            "kind = \"door\"",
            "at = 200",
            "width = 80",
            "[[floors.ground.areas]]",
            "area = \"kitchen\"",
            "points = [[0, 0], [400, 0], [400, 300], [0, 300]]",
            "[[floors.ground.devices]]",
            "device = \"demo_lamp\"",
            "at = [120, 90]",
            "[[floors.upstairs.walls]]",
            "side = \"right\"",
            "hinge = \"far\"",
            "sensor = \"binary_sensor.landing_door\"",
        ] {
            assert!(written.contains(line), "expected {line:?} in:\n{written}");
        }
        // The ground floor's door was told nothing, and nothing is written for it.
        for said_once in ["side =", "hinge =", "sensor ="] {
            assert_eq!(written.matches(said_once).count(), 1, "{written}");
        }
        assert_eq!(read_floorplan(&written).expect("valid"), a_plan());
    }

    /// A plan nobody has drawn is an empty file rather than an absent one, the same as every
    /// other settings file: the heading explains what would go in it.
    #[test]
    fn a_plan_nobody_has_drawn_writes_only_its_heading() {
        let written = write(File::Floorplan, &Settings::default());
        assert!(
            written
                .lines()
                .all(|line| line.trim().is_empty() || line.starts_with('#')),
            "{written}"
        );
        assert_eq!(
            read_floorplan(&written).expect("valid"),
            Floorplan::default()
        );
    }

    /// Hand-edited plans are held to the same rules the editor is, so a door that hangs off the
    /// end of its wall is a rejected file rather than something the page has to survive drawing.
    #[test]
    fn a_plan_whose_door_does_not_fit_its_wall_is_refused() {
        let error = read_floorplan(
            "[[floors.ground.walls]]\nfrom = [0, 0]\nto = [100, 0]\n\n\
             [[floors.ground.walls.openings]]\nkind = \"door\"\nat = 90\nwidth = 80\n",
        )
        .expect_err("a door hanging off the end");
        assert!(error.contains("hangs off the end"), "{error}");
        assert!(
            error.contains("ground"),
            "and which floor it is on: {error}"
        );
    }

    /// An entry left with nothing in it is the shape a rename-then-undo leaves behind. Writing
    /// it out would grow the file with lines that mean nothing.
    #[test]
    fn an_entry_that_says_nothing_is_not_written() {
        let settings = Settings {
            devices: [
                (
                    "demo_lamp".parse::<DeviceId>().expect("valid"),
                    DeviceSettings::default(),
                ),
                (
                    "demo_plug".parse::<DeviceId>().expect("valid"),
                    DeviceSettings {
                        added: false,
                        name: Some(name("Plug")),
                        description: None,
                        area: Placement::Unsaid,
                    },
                ),
            ]
            .into(),
            ..Settings::default()
        };
        let written = write(File::Devices, &settings);
        assert!(!written.contains("demo_lamp"), "{written}");
        assert!(written.contains("demo_plug"), "{written}");
    }

    /// A room naming a floor that isn't there is kept: warning, not rejection (config.md §3.1).
    #[test]
    fn a_room_on_a_missing_floor_is_kept() {
        let (floors, areas) =
            read_areas("[areas.hall]\nname = \"Hall\"\nfloor = \"upstairs\"\n").expect("valid");
        assert!(floors.is_empty());
        assert_eq!(areas.len(), 1);
        assert_eq!(
            areas[0].floor_id.as_ref().map(|id| id.as_str()),
            Some("upstairs")
        );
    }
}
