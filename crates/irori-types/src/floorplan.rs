//! The plan of the home: its walls, the openings in them, and where the devices sit.
//!
//! This is drawing, not discovery. No protocol can tell Irori where a wall is, so a floorplan
//! is authored intent through and through and lives in the config directory with the rest of it
//! (`docs/specs/config.md` §3.7).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use std::collections::BTreeMap;

use crate::{AreaId, DeviceId, EntityId, FloorId};

/// A point on the plan, in whole centimetres: `x` rightwards, `y` downwards, from an origin that
/// is wherever the person who drew it started.
///
/// Whole centimetres rather than fractions for two reasons. A plan has to compare equal to
/// itself — [`crate::Settings`] is `Eq`, and the core skips work when nothing changed — which
/// floats can't promise. And a file of round numbers diffs cleanly in the git repository the
/// config directory is meant to live in. A centimetre is finer than anyone draws a house.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "[i32; 2]", into = "[i32; 2]")]
#[schemars(
    with = "[i32; 2]",
    description = "A point on the plan: [x, y] in centimetres."
)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// How far it is from another point, in centimetres.
    ///
    /// Each coordinate becomes a `f64` before anything is subtracted. A plan is whatever
    /// somebody typed into the file, so two points really can sit at opposite ends of `i32`,
    /// and subtracting those first would overflow — a panic where the answer wanted was
    /// "very far apart", on the path [`Floorplan::check`] uses to *reject* such a plan.
    pub fn distance_to(self, other: Point) -> f64 {
        let dx = f64::from(other.x) - f64::from(self.x);
        let dy = f64::from(other.y) - f64::from(self.y);
        dx.hypot(dy)
    }
}

impl From<[i32; 2]> for Point {
    fn from([x, y]: [i32; 2]) -> Self {
        Self { x, y }
    }
}

impl From<Point> for [i32; 2] {
    fn from(point: Point) -> Self {
        [point.x, point.y]
    }
}

/// Everything drawn, a floor at a time.
///
/// Keyed by the floor's id, because a plan **is** the plan of a floor — a house with an upstairs
/// has two of them, drawn one over the other, and the floors are already a thing the home knows
/// about (`docs/specs/config.md` §3.1). A home nobody has divided into floors has nowhere to
/// draw until it has one, which is a question with an obvious answer rather than a reason for a
/// second shape of plan.
///
/// Empty is the ordinary state of a home nobody has drawn yet, not a missing value.
///
/// A floor that has since been removed keeps its plan here, unshown, the same as every other
/// entry that outlives what it points at (`docs/specs/config.md` §4): making the floor again
/// brings the drawing back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Floorplan {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub floors: BTreeMap<FloorId, Level>,
}

impl Floorplan {
    /// Whether nothing has been drawn yet, anywhere.
    pub fn is_empty(&self) -> bool {
        self.floors.values().all(Level::is_empty)
    }

    /// What's drawn on one floor, if anything is.
    pub fn level(&self, floor: &FloorId) -> Option<&Level> {
        self.floors.get(floor)
    }

    /// What's drawn on one floor, making an empty one to draw on if this is the first thing.
    pub fn level_mut(&mut self, floor: &FloorId) -> &mut Level {
        self.floors.entry(floor.clone()).or_default()
    }

    /// Makes a copy the original wherever the original has gone: taking away the marker that
    /// stood for a device mustn't leave its copies speaking for nothing. The first copy found —
    /// floors in order, then the order they were put down — takes its place.
    pub fn keep_originals(&mut self) {
        let originals: std::collections::BTreeSet<Marked> = self
            .floors
            .values()
            .flat_map(|level| &level.devices)
            .filter(|placed| !placed.copy)
            .filter_map(PlacedDevice::marked)
            .collect();
        let mut promoted = std::collections::BTreeSet::new();
        for level in self.floors.values_mut() {
            for placed in level.devices.iter_mut().filter(|placed| placed.copy) {
                let Some(marked) = placed.marked() else {
                    continue;
                };
                if !originals.contains(&marked) && promoted.insert(marked) {
                    placed.copy = false;
                }
            }
        }
    }

    /// Forgets floors that have nothing on them, so cancelling out of an edit that touched a
    /// floor and then undid it doesn't leave a heading behind in the file.
    pub fn tidy(&mut self) {
        self.floors.retain(|_, level| !level.is_empty());
    }
}

/// One floor of the home as it is drawn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Level {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub walls: Vec<Wall>,
    /// The rooms of this floor, as shapes. An area with no shape here simply isn't drawn; an
    /// area is a thing the home knows about whether or not anybody has traced it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub areas: Vec<PlacedArea>,
    /// Where a device is, for the ones that have been put somewhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<PlacedDevice>,
}

impl Level {
    pub fn is_empty(&self) -> bool {
        self.walls.is_empty() && self.areas.is_empty() && self.devices.is_empty()
    }
}

/// A room traced out on the plan: which area it is, and the shape of it.
///
/// The shape is a closed run of corners — the last joins back to the first, so the file doesn't
/// carry the first point twice and can't disagree with itself about where the room closes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlacedArea {
    pub area: AreaId,
    /// At least [`PlacedArea::FEWEST_POINTS`] of them: fewer is a line, not a room, and
    /// [`Level::check`] turns it down — so the schema does too.
    #[schemars(length(min = 3))]
    pub points: Vec<Point>,
    /// Where the room's name is drawn, as an offset from [`PlacedArea::middle`]. Dragged to move
    /// the label, and kept as an offset rather than a place of its own so the label travels with
    /// the room: stretch a wall and the name stays where it was put, relative to the room.
    #[serde(
        default = "default_label",
        skip_serializing_if = "PlacedArea::label_is_middle"
    )]
    pub label: Point,
    /// The colour its floor is washed with. Absent, the room gets one picked from its id, as
    /// every room did before this could be said — so a plan nobody has coloured writes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint: Option<Tint>,
}

fn default_label() -> Point {
    Point::new(0, 0)
}

/// A colour a room's floor can be washed with.
///
/// A name rather than a colour value, because the plan is drawn on paper by day and on slate by
/// night and no single value reads on both: the page decides what each name looks like on the
/// surface it is drawing on. A short list rather than a free choice for the same reason — and
/// because rooms side by side only need telling apart, not matching the curtains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Tint {
    Ember,
    Moss,
    Slate,
    Sand,
    Plum,
    Teal,
    Rose,
    Sky,
    Olive,
    Stone,
}

impl Tint {
    /// Every tint, in the order a palette shows them.
    pub const ALL: [Tint; 10] = [
        Tint::Ember,
        Tint::Moss,
        Tint::Slate,
        Tint::Sand,
        Tint::Plum,
        Tint::Teal,
        Tint::Rose,
        Tint::Sky,
        Tint::Olive,
        Tint::Stone,
    ];

    /// The word it is written as in the file, which is also what the page calls it.
    pub fn name(self) -> &'static str {
        match self {
            Tint::Ember => "ember",
            Tint::Moss => "moss",
            Tint::Slate => "slate",
            Tint::Sand => "sand",
            Tint::Plum => "plum",
            Tint::Teal => "teal",
            Tint::Rose => "rose",
            Tint::Sky => "sky",
            Tint::Olive => "olive",
            Tint::Stone => "stone",
        }
    }

    /// The tint a room has until somebody picks one: chosen from its id, so the same room is
    /// the same colour every time and two rooms side by side are almost never alike. A sum of
    /// the id's bytes rather than a hash with a random seed, which would differ between the
    /// server and the page. From the first six only, which are the ones every plan drawn before
    /// tints could be chosen already wears.
    pub fn of(area: &AreaId) -> Tint {
        const FIRST: u32 = 6;
        let sum = area.as_str().bytes().fold(0u32, |sum, byte| {
            sum.wrapping_mul(31).wrapping_add(u32::from(byte))
        });
        Tint::ALL[(sum % FIRST) as usize]
    }
}

impl PlacedArea {
    /// The colour this room is drawn in: the one picked for it, or its own.
    pub fn shade(&self) -> Tint {
        self.tint.unwrap_or_else(|| Tint::of(&self.area))
    }
}

impl PlacedArea {
    /// The fewest corners a shape can have and still be one.
    pub const FEWEST_POINTS: usize = 3;

    /// Whether a point falls inside the shape.
    ///
    /// By the crossing-number rule: count the edges a ray cast from the point crosses, and an
    /// odd count means inside. Not a bounding box, because the L-shaped and worse rooms real
    /// homes have would swallow half the hallway. Lives here rather than in the editor because
    /// the server asks the same question when it works out which room a device is standing in.
    pub fn contains(&self, point: Point) -> bool {
        let (x, y) = (f64::from(point.x), f64::from(point.y));
        let mut within = false;
        let Some(last) = self.points.last() else {
            return false;
        };
        let mut previous = (f64::from(last.x), f64::from(last.y));
        for corner in &self.points {
            let current = (f64::from(corner.x), f64::from(corner.y));
            if (current.1 > y) != (previous.1 > y) {
                let span = previous.1 - current.1;
                if span.abs() > f64::EPSILON {
                    let crossing = current.0 + (y - current.1) / span * (previous.0 - current.0);
                    if x < crossing {
                        within = !within;
                    }
                }
            }
            previous = current;
        }
        within
    }

    /// The middle of it, for putting the room's name. The average of the corners rather than the
    /// true centroid: it is where a label looks right, and for the rectangles and L-shapes rooms
    /// actually are, the two are close enough that nobody could tell them apart.
    pub fn middle(&self) -> Option<Point> {
        if self.points.is_empty() {
            return None;
        }
        let count = self.points.len() as f64;
        let (x, y) = self.points.iter().fold((0.0, 0.0), |(x, y), point| {
            (x + f64::from(point.x), y + f64::from(point.y))
        });
        Some(Point::new((x / count) as i32, (y / count) as i32))
    }

    /// Whether the name hasn't been moved: a label at the middle is the default and needn't be
    /// written to the file.
    fn label_is_middle(label: &Point) -> bool {
        label.x == 0 && label.y == 0
    }
}

/// A straight run of wall between two points.
///
/// Openings live **inside** the wall they are cut into rather than pointing at it by id. A door
/// is a hole in a wall and has nowhere else to be, so this way a wall can't be deleted out from
/// under its own doors and no id has to be handed out to make the link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Wall {
    pub from: Point,
    pub to: Point,
    /// How thick it is, in centimetres. Drawn, not structural: it only decides how heavy the
    /// line looks.
    ///
    /// At least one: a wall with no thickness isn't drawable, and [`Level::check`] turns it
    /// down — so the schema has to turn it down too, or a document could pass validation and
    /// still be refused on load.
    #[serde(default = "default_thickness")]
    #[schemars(range(min = 1))]
    pub thickness: u32,
    /// The doors and windows cut into it, in no particular order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub openings: Vec<Opening>,
}

fn default_thickness() -> u32 {
    Wall::DEFAULT_THICKNESS
}

impl Wall {
    /// What a wall is drawn as until somebody says otherwise: an interior wall in a home is
    /// about 10 cm, and an exterior one more.
    pub const DEFAULT_THICKNESS: u32 = 10;

    /// How thin and how thick a wall may be drawn, in centimetres. A wall thinner than a
    /// centimetre wouldn't be visible at any zoom; one thicker than a metre isn't a wall.
    pub const THICKNESS_RANGE: std::ops::RangeInclusive<u32> = 1..=100;

    pub fn new(from: Point, to: Point) -> Self {
        Self {
            from,
            to,
            thickness: default_thickness(),
            openings: Vec::new(),
        }
    }

    /// How long it is, in centimetres.
    pub fn length(&self) -> f64 {
        self.from.distance_to(self.to)
    }
}

/// A hole in a wall, placed by how far along that wall it is.
///
/// Along the wall rather than at a point of its own, so moving a wall carries its doors with it
/// and a door can never end up floating beside the wall it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Opening {
    pub kind: OpeningKind,
    /// Centimetres from the wall's `from` end to the middle of the opening.
    pub at: i32,
    /// How wide it is, in centimetres. At least one, for the reason [`Wall::thickness`] gives.
    #[schemars(range(min = 1))]
    pub width: u32,
    /// Which side of the wall it opens towards, looking along the wall from `from` to `to`.
    /// For a window that is the side its sashes swing out to, which is normally outside.
    #[serde(default, skip_serializing_if = "is_default")]
    pub side: Side,
    /// Which end of the gap a door is hung from. A window is hinged at both jambs, so this
    /// says nothing about one.
    #[serde(default, skip_serializing_if = "is_default")]
    pub hinge: Hinge,
    /// What says whether it's open: a contact sensor on the door or window itself (a binary
    /// sensor, where `on` means open), or the cover that drives it (a garage door's opener,
    /// open unless it says closed). Without one it is drawn shut. Like every other reference
    /// in the config, one that points at an entity no longer in the home is kept and not obeyed
    /// (`docs/specs/config.md` §4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensor: Option<EntityId>,
}

impl Opening {
    /// A hole of one kind, somewhere along a wall: opening to the left, hung from the near end,
    /// and with nothing to say whether it's open.
    pub fn new(kind: OpeningKind, at: i32, width: u32) -> Self {
        Self {
            kind,
            at,
            width,
            side: Side::default(),
            hinge: Hinge::default(),
            sensor: None,
        }
    }
}

/// Which side of its wall an opening swings to, looking along the wall from `from` to `to`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    #[default]
    Left,
    Right,
}

/// Which end of its gap a door is hung from: the one nearer the wall's `from` end, or the other.
/// Or neither: an overhead door — a garage's sectional or up-and-over door — runs up into the
/// room on tracks, towards the side it [opens to](Side), rather than swinging on a hinge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Hinge {
    #[default]
    Near,
    Far,
    Overhead,
}

/// Whether a value is the one it would have been given anyway, and so needn't be written.
fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OpeningKind {
    Door,
    Window,
}

impl OpeningKind {
    /// What one of these is usually called, for the editor to say.
    pub fn label(self) -> &'static str {
        match self {
            OpeningKind::Door => "Door",
            OpeningKind::Window => "Window",
        }
    }

    /// How wide one starts out, in centimetres: a doorway, and a window that isn't a slit.
    pub fn default_width(self) -> u32 {
        match self {
            OpeningKind::Door => 80,
            OpeningKind::Window => 100,
        }
    }
}

/// A device put somewhere on the plan — or a single entity that has no device, such as a
/// helper.
///
/// The device may not be in the home right now — unplugged, or its extension uninstalled — and
/// the entry stays anyway, as every other config entry does (`docs/specs/config.md` §4). It
/// simply isn't drawn until the device is back.
///
/// Exactly one of `device` and `entity` is set; [`Floorplan::check`] turns down anything else.
/// Two optional fields rather than one tagged value so that every plan written before a helper
/// could be put down (`device = "…"`) still reads as it did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlacedDevice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceId>,
    /// An entity on its own: a helper, which belongs to no device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<EntityId>,
    pub at: Point,
    /// Which way a directional sensor points, in degrees clockwise from the plan's +x axis:
    /// 0 is rightwards, 90 is down the page. Authored, because nothing a radar reports says
    /// which wall it was screwed to. Absent for a device that looks every way at once, and for
    /// one nobody has aimed yet.
    ///
    /// Under a full turn: [`Level::check`] turns down 360 and over, so the schema does too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 359))]
    pub facing: Option<u16>,
    /// How wide it sees, in degrees, inside [`PlacedDevice::FIELD_OF_VIEW_RANGE`].
    /// [`PlacedDevice::DEFAULT_FIELD_OF_VIEW`] when `facing` is set and this isn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 20, max = 180))]
    pub field_of_view: Option<u16>,
    /// A second (or third…) marker for the same thing: a switch that drives several ceiling
    /// lights, drawn once over each of them. A copy controls and shows what the original does,
    /// but it is never where the device *is* — only the one that isn't a copy decides which room
    /// the device is in when the plan is saved.
    #[serde(default, skip_serializing_if = "is_default")]
    pub copy: bool,
    /// The glyph drawn instead of the one the device's kind would get: a switch shown as the
    /// lamp it powers. Absent, the plan picks one from what the device can do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<Glyph>,
}

/// What a marker on the plan stands for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Marked {
    Device(DeviceId),
    Entity(EntityId),
}

impl std::fmt::Display for Marked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Marked::Device(device) => device.fmt(f),
            Marked::Entity(entity) => entity.fmt(f),
        }
    }
}

impl PlacedDevice {
    /// How wide a directional sensor sees until somebody says otherwise: about what a
    /// wall-mounted mmWave radar covers.
    pub const DEFAULT_FIELD_OF_VIEW: u16 = 100;

    /// How narrow and how wide a field of view may be, in degrees. Narrower than 20° is a
    /// line, not a field; wider than a half turn is looking through the wall it's mounted on.
    pub const FIELD_OF_VIEW_RANGE: std::ops::RangeInclusive<u16> = 20..=180;

    /// A device put down at a point, not aimed anywhere.
    pub fn new(device: DeviceId, at: Point) -> Self {
        Self {
            device: Some(device),
            entity: None,
            at,
            facing: None,
            field_of_view: None,
            copy: false,
            icon: None,
        }
    }

    /// One entity put down on its own: a helper.
    pub fn entity(entity: EntityId, at: Point) -> Self {
        Self {
            device: None,
            entity: Some(entity),
            at,
            facing: None,
            field_of_view: None,
            copy: false,
            icon: None,
        }
    }

    /// What it stands for: `None` only for an entry that names neither or both, which
    /// [`Floorplan::check`] refuses.
    pub fn marked(&self) -> Option<Marked> {
        match (&self.device, &self.entity) {
            (Some(device), None) => Some(Marked::Device(device.clone())),
            (None, Some(entity)) => Some(Marked::Entity(entity.clone())),
            _ => None,
        }
    }

    /// Whether this marker is for `device`, original or copy.
    pub fn is_device(&self, device: &DeviceId) -> bool {
        self.entity.is_none() && self.device.as_ref() == Some(device)
    }

    /// How wide it sees: what was set, or the default.
    pub fn view_angle(&self) -> u16 {
        self.field_of_view.unwrap_or(Self::DEFAULT_FIELD_OF_VIEW)
    }
}

/// A glyph a marker can be given in place of the one its kind would get.
///
/// A name rather than a drawing, for the reason [`Tint`] is one: the page decides how each is
/// drawn. A short list of the things that are actually found in a home.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Glyph {
    Bulb,
    Lamp,
    CeilingLight,
    LightStrip,
    Spotlight,
    Chandelier,
    OutdoorLight,
    Plug,
    Switch,
    Outlet,
    Fan,
    Tv,
    Speaker,
    Remote,
    Computer,
    Router,
    GameConsole,
    Camera,
    Doorbell,
    Bell,
    Lock,
    Alarm,
    Siren,
    Motion,
    Person,
    Vibration,
    Door,
    Window,
    GarageDoor,
    Gate,
    Blind,
    Curtain,
    Thermostat,
    Temperature,
    Humidity,
    Radiator,
    AirConditioner,
    Air,
    Smoke,
    Leak,
    Valve,
    WaterHeater,
    Sprinkler,
    Plant,
    Washer,
    Dishwasher,
    Fridge,
    Oven,
    Kettle,
    Coffee,
    Vacuum,
    Mower,
    Battery,
    Solar,
    Car,
    Charger,
    Energy,
    Sun,
    Bed,
    Pet,
    Button,
    Dot,
}

impl Glyph {
    /// Every glyph, in the order a picker shows them: lights, power and media, security,
    /// openings, climate, water, appliances, energy, and the rest.
    pub const ALL: &[Glyph] = &[
        Glyph::Bulb,
        Glyph::Lamp,
        Glyph::CeilingLight,
        Glyph::LightStrip,
        Glyph::Spotlight,
        Glyph::Chandelier,
        Glyph::OutdoorLight,
        Glyph::Plug,
        Glyph::Switch,
        Glyph::Outlet,
        Glyph::Fan,
        Glyph::Tv,
        Glyph::Speaker,
        Glyph::Remote,
        Glyph::Computer,
        Glyph::Router,
        Glyph::GameConsole,
        Glyph::Camera,
        Glyph::Doorbell,
        Glyph::Bell,
        Glyph::Lock,
        Glyph::Alarm,
        Glyph::Siren,
        Glyph::Motion,
        Glyph::Person,
        Glyph::Vibration,
        Glyph::Door,
        Glyph::Window,
        Glyph::GarageDoor,
        Glyph::Gate,
        Glyph::Blind,
        Glyph::Curtain,
        Glyph::Thermostat,
        Glyph::Temperature,
        Glyph::Humidity,
        Glyph::Radiator,
        Glyph::AirConditioner,
        Glyph::Air,
        Glyph::Smoke,
        Glyph::Leak,
        Glyph::Valve,
        Glyph::WaterHeater,
        Glyph::Sprinkler,
        Glyph::Plant,
        Glyph::Washer,
        Glyph::Dishwasher,
        Glyph::Fridge,
        Glyph::Oven,
        Glyph::Kettle,
        Glyph::Coffee,
        Glyph::Vacuum,
        Glyph::Mower,
        Glyph::Battery,
        Glyph::Solar,
        Glyph::Car,
        Glyph::Charger,
        Glyph::Energy,
        Glyph::Sun,
        Glyph::Bed,
        Glyph::Pet,
        Glyph::Button,
        Glyph::Dot,
    ];

    /// What it's called, for a picker to say.
    pub fn label(self) -> &'static str {
        match self {
            Glyph::Bulb => "Bulb",
            Glyph::Lamp => "Lamp",
            Glyph::CeilingLight => "Ceiling light",
            Glyph::LightStrip => "Light strip",
            Glyph::Spotlight => "Spotlight",
            Glyph::Chandelier => "Chandelier",
            Glyph::OutdoorLight => "Outdoor light",
            Glyph::Plug => "Plug",
            Glyph::Switch => "Switch",
            Glyph::Outlet => "Outlet",
            Glyph::Fan => "Fan",
            Glyph::Tv => "TV",
            Glyph::Speaker => "Speaker",
            Glyph::Remote => "Remote",
            Glyph::Computer => "Computer",
            Glyph::Router => "Router",
            Glyph::GameConsole => "Game console",
            Glyph::Camera => "Camera",
            Glyph::Doorbell => "Doorbell",
            Glyph::Bell => "Bell",
            Glyph::Lock => "Lock",
            Glyph::Alarm => "Alarm",
            Glyph::Siren => "Siren",
            Glyph::Motion => "Motion",
            Glyph::Person => "Person",
            Glyph::Vibration => "Vibration",
            Glyph::Door => "Door",
            Glyph::Window => "Window",
            Glyph::GarageDoor => "Garage door",
            Glyph::Gate => "Gate",
            Glyph::Blind => "Blind",
            Glyph::Curtain => "Curtain",
            Glyph::Thermostat => "Thermostat",
            Glyph::Temperature => "Thermometer",
            Glyph::Humidity => "Humidity",
            Glyph::Radiator => "Radiator",
            Glyph::AirConditioner => "Air conditioner",
            Glyph::Air => "Air",
            Glyph::Smoke => "Smoke",
            Glyph::Leak => "Leak",
            Glyph::Valve => "Valve",
            Glyph::WaterHeater => "Water heater",
            Glyph::Sprinkler => "Sprinkler",
            Glyph::Plant => "Plant",
            Glyph::Washer => "Washing machine",
            Glyph::Dishwasher => "Dishwasher",
            Glyph::Fridge => "Fridge",
            Glyph::Oven => "Oven",
            Glyph::Kettle => "Kettle",
            Glyph::Coffee => "Coffee machine",
            Glyph::Vacuum => "Robot vacuum",
            Glyph::Mower => "Mower",
            Glyph::Battery => "Battery",
            Glyph::Solar => "Solar",
            Glyph::Car => "Car",
            Glyph::Charger => "Car charger",
            Glyph::Energy => "Energy",
            Glyph::Sun => "Light level",
            Glyph::Bed => "Bed",
            Glyph::Pet => "Pet",
            Glyph::Button => "Button",
            Glyph::Dot => "Dot",
        }
    }
}

/// Why a plan was refused. Checked where the plan is saved, so a file edited by hand and a page
/// that sends nonsense are judged by the same rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanError(String);

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PlanError {}

impl Floorplan {
    /// Checks the things that would make a plan impossible to draw rather than merely odd.
    ///
    /// Deliberately short. A wall crossing another one, a device in the garden, two doors on top
    /// of each other — all of those are somebody's house, or somebody mid-edit, and none of them
    /// stop the plan being drawn. What does: a wall with no length (it has no direction, so its
    /// openings have nowhere to sit), an opening that doesn't fit in its wall, and a room shape
    /// with too few corners to be a shape.
    pub fn check(&self) -> Result<(), PlanError> {
        for (floor, level) in &self.floors {
            level
                .check()
                .map_err(|PlanError(why)| PlanError(format!("on floor `{floor}`, {why}")))?;
        }
        // A device is one object and is in one place, so it is on the plan once — across every
        // floor, not once per floor as a room's shape is. A room can honestly be traced on two
        // floors (a stairwell, a double-height hall); a lamp cannot be in two of them, and a
        // plan that said so would leave whoever read it to pick, which is not a thing a reader
        // should have to do. Copies are the exception, and say so: a switch drawn again over
        // each light it drives is still in one room, the original's.
        let mut placed = BTreeMap::new();
        for (floor, level) in &self.floors {
            for device in level.devices.iter().filter(|device| !device.copy) {
                let Some(marked) = device.marked() else {
                    continue;
                };
                if let Some(already) = placed.insert(marked.clone(), floor) {
                    return Err(PlanError(if already == floor {
                        format!(
                            "`{marked}` is drawn twice on floor `{floor}`; a device is in one \
                             place, and any other marker for it is a copy"
                        )
                    } else {
                        format!(
                            "`{marked}` is drawn on two floors, `{already}` and `{floor}`; a \
                             device is in one place"
                        )
                    }));
                }
            }
        }
        Ok(())
    }
}

impl Level {
    fn check(&self) -> Result<(), PlanError> {
        for (index, wall) in self.walls.iter().enumerate() {
            let which = index + 1;
            if wall.from == wall.to {
                return Err(PlanError(format!(
                    "wall {which} starts and ends in the same place, so it is not a wall"
                )));
            }
            if wall.thickness == 0 {
                return Err(PlanError(format!("wall {which} has no thickness")));
            }
            let length = wall.length();
            for opening in &wall.openings {
                if opening.width == 0 {
                    return Err(PlanError(format!(
                        "a {} in wall {which} has no width",
                        opening.kind.label().to_lowercase()
                    )));
                }
                let half = f64::from(opening.width) / 2.0;
                let at = f64::from(opening.at);
                if at - half < -0.5 || at + half > length + 0.5 {
                    return Err(PlanError(format!(
                        "a {} in wall {which} hangs off the end of it",
                        opening.kind.label().to_lowercase()
                    )));
                }
            }
        }
        for placed in &self.devices {
            if placed.marked().is_none() {
                return Err(PlanError(match &placed.device {
                    Some(device) => format!(
                        "`{device}` is placed as a device and as an entity at once; a marker is \
                         one or the other"
                    ),
                    None => format!(
                        "a marker at [{}, {}] names neither a device nor an entity",
                        placed.at.x, placed.at.y
                    ),
                }));
            }
            if let Some(facing) = placed.facing
                && facing >= 360
            {
                return Err(PlanError(format!(
                    "`{}` faces {facing}°; a direction is 0 to 359",
                    placed.marked().expect("checked above")
                )));
            }
            if let Some(view) = placed.field_of_view
                && !PlacedDevice::FIELD_OF_VIEW_RANGE.contains(&view)
            {
                return Err(PlanError(format!(
                    "`{}` has a field of view of {view}°; it has to be {} to {}",
                    placed.marked().expect("checked above"),
                    PlacedDevice::FIELD_OF_VIEW_RANGE.start(),
                    PlacedDevice::FIELD_OF_VIEW_RANGE.end()
                )));
            }
        }
        let mut traced = std::collections::BTreeSet::new();
        for placed in &self.areas {
            if placed.points.len() < PlacedArea::FEWEST_POINTS {
                return Err(PlanError(format!(
                    "the shape of `{}` has {} corner(s); a room needs at least {}",
                    placed.area,
                    placed.points.len(),
                    PlacedArea::FEWEST_POINTS
                )));
            }
            // One shape per room per floor. A room in two pieces on one floor is a room somebody
            // drew twice, and letting it through would leave the editor with no way to say which
            // of them a click meant.
            if !traced.insert(&placed.area) {
                return Err(PlanError(format!(
                    "`{}` is drawn twice on this floor",
                    placed.area
                )));
            }
        }
        Ok(())
    }
}

/// One change to a floor's drawing, said in words rather than made with a pointer: what the
/// assistant asks for when it is asked to draw.
///
/// Walls and openings are named by **number**, counted from one, as a description of the plan
/// lists them — the same numbers [`Floorplan::check`] uses when it says which wall is wrong. A
/// batch of these is read against the plan as it stood before the batch: nothing is taken away
/// until everything has been added, so removing wall 2 doesn't turn wall 3 into wall 2 halfway
/// through, and the walls a batch adds are numbered on from the last one that was there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlanOp {
    AddWall {
        from: Point,
        to: Point,
        #[serde(default)]
        thickness: Option<u32>,
    },
    /// Cuts a door or a window into a wall, `at` centimetres along it from its `from` end.
    AddOpening {
        wall: usize,
        kind: OpeningKind,
        at: i32,
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        side: Option<Side>,
        #[serde(default)]
        hinge: Option<Hinge>,
    },
    /// Gives a room its shape, in place of the one it had on this floor if it had one.
    TraceArea {
        area: AreaId,
        points: Vec<Point>,
        #[serde(default)]
        tint: Option<Tint>,
    },
    RemoveWall {
        wall: usize,
    },
    RemoveOpening {
        wall: usize,
        opening: usize,
    },
    RemoveArea {
        area: AreaId,
    },
}

impl Level {
    /// Makes a batch of changes to this floor, all of them or none: a batch that asks for
    /// something that can't be done leaves the floor as it was and says which change it was.
    ///
    /// Only what a single floor can know is judged here — that a numbered wall exists, that a
    /// door fits. Whether a room is one the home has is the caller's to ask, and whether the
    /// result can be drawn is [`Floorplan::check`]'s.
    pub fn apply(&mut self, ops: &[PlanOp]) -> Result<(), PlanError> {
        let mut next = self.clone();
        let mut walls_gone = std::collections::BTreeSet::new();
        let mut openings_gone = std::collections::BTreeSet::new();
        let numbered = |count: usize, number: usize, what: &str| -> Result<usize, PlanError> {
            number
                .checked_sub(1)
                .filter(|index| *index < count)
                .ok_or_else(|| PlanError(format!("there is no {what} {number}")))
        };
        for (step, op) in ops.iter().enumerate() {
            let said = |PlanError(why): PlanError| PlanError(format!("change {}: {why}", step + 1));
            match op {
                PlanOp::AddWall {
                    from,
                    to,
                    thickness,
                } => {
                    let thickness = thickness.unwrap_or(Wall::DEFAULT_THICKNESS);
                    if !Wall::THICKNESS_RANGE.contains(&thickness) {
                        return Err(said(PlanError(format!(
                            "a wall is {} to {} cm thick, not {thickness}",
                            Wall::THICKNESS_RANGE.start(),
                            Wall::THICKNESS_RANGE.end()
                        ))));
                    }
                    next.walls.push(Wall {
                        thickness,
                        ..Wall::new(*from, *to)
                    });
                }
                PlanOp::AddOpening {
                    wall,
                    kind,
                    at,
                    width,
                    side,
                    hinge,
                } => {
                    let index = numbered(next.walls.len(), *wall, "wall").map_err(said)?;
                    next.walls[index].openings.push(Opening {
                        side: side.unwrap_or_default(),
                        hinge: hinge.unwrap_or_default(),
                        ..Opening::new(*kind, *at, width.unwrap_or(kind.default_width()))
                    });
                }
                PlanOp::TraceArea { area, points, tint } => {
                    // The name stays where it was dragged to, and the colour stays unless a
                    // new one is asked for: both belong to the room, not to its outline.
                    let before = next.areas.iter().find(|placed| &placed.area == area);
                    let label = before.map_or(default_label(), |placed| placed.label);
                    let tint = tint.or(before.and_then(|placed| placed.tint));
                    next.areas.retain(|placed| &placed.area != area);
                    next.areas.push(PlacedArea {
                        area: area.clone(),
                        points: points.clone(),
                        label,
                        tint,
                    });
                }
                PlanOp::RemoveWall { wall } => {
                    let index = numbered(next.walls.len(), *wall, "wall").map_err(said)?;
                    walls_gone.insert(index);
                }
                PlanOp::RemoveOpening { wall, opening } => {
                    let index = numbered(next.walls.len(), *wall, "wall").map_err(said)?;
                    let hole = numbered(next.walls[index].openings.len(), *opening, "opening")
                        .map_err(|PlanError(why)| PlanError(format!("{why} in wall {wall}")))
                        .map_err(said)?;
                    openings_gone.insert((index, hole));
                }
                PlanOp::RemoveArea { area } => {
                    if !next.areas.iter().any(|placed| &placed.area == area) {
                        return Err(said(PlanError(format!(
                            "`{area}` is not drawn on this floor"
                        ))));
                    }
                    next.areas.retain(|placed| &placed.area != area);
                }
            }
        }
        // From the far end back, so taking one away doesn't renumber the ones still to go.
        for (wall, opening) in openings_gone.into_iter().rev() {
            next.walls[wall].openings.remove(opening);
        }
        for wall in walls_gone.into_iter().rev() {
            next.walls.remove(wall);
        }
        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wall(from: (i32, i32), to: (i32, i32)) -> Wall {
        Wall::new(Point::new(from.0, from.1), Point::new(to.0, to.1))
    }

    fn ground() -> FloorId {
        "ground".parse().expect("a valid floor id")
    }

    fn on_ground(level: Level) -> Floorplan {
        Floorplan {
            floors: [(ground(), level)].into(),
        }
    }

    fn area(id: &str, points: &[(i32, i32)]) -> PlacedArea {
        PlacedArea {
            area: id.parse().expect("a valid area id"),
            points: points.iter().map(|(x, y)| Point::new(*x, *y)).collect(),
            label: Point::new(0, 0),
            tint: None,
        }
    }

    #[test]
    fn a_point_is_written_as_a_pair_of_whole_centimetres() {
        let point = Point::new(120, -30);
        assert_eq!(serde_json::to_string(&point).expect("json"), "[120,-30]");
        assert_eq!(
            serde_json::from_str::<Point>("[120,-30]").expect("json"),
            point
        );
    }

    /// A plan is whatever somebody typed into the file, so two points really can sit at
    /// opposite ends of `i32`. Measuring that must answer "very far apart" rather than panic,
    /// because the measuring is what `check` uses to turn it down.
    #[test]
    fn two_points_at_the_ends_of_the_world_can_still_be_measured() {
        let far = Point::new(i32::MIN, i32::MIN).distance_to(Point::new(i32::MAX, i32::MAX));
        assert!(far.is_finite() && far > 6e9, "{far}");

        let plan = on_ground(Level {
            walls: vec![Wall {
                openings: vec![Opening::new(OpeningKind::Door, 0, 80)],
                ..Wall::new(Point::new(i32::MIN, 0), Point::new(i32::MAX, 0))
            }],
            ..Level::default()
        });
        assert!(
            plan.check().is_err(),
            "a door at one end of a wall that long"
        );
    }

    #[test]
    fn a_wall_with_no_length_is_refused_because_its_doors_would_have_nowhere_to_go() {
        let plan = on_ground(Level {
            walls: vec![wall((0, 0), (0, 0))],
            ..Level::default()
        });
        assert!(plan.check().is_err());
    }

    #[test]
    fn an_opening_has_to_fit_in_the_wall_it_is_cut_into() {
        let fits = |at, width| {
            let mut wall = wall((0, 0), (400, 0));
            wall.openings
                .push(Opening::new(OpeningKind::Door, at, width));
            on_ground(Level {
                walls: vec![wall],
                ..Level::default()
            })
            .check()
            .is_ok()
        };

        assert!(fits(200, 80), "in the middle");
        assert!(fits(40, 80), "flush with the near end");
        assert!(fits(360, 80), "flush with the far end");
        assert!(!fits(20, 80), "hanging off the near end");
        assert!(!fits(380, 80), "hanging off the far end");
        assert!(!fits(200, 0), "no width at all");
    }

    /// Which floor is wrong is the first thing anyone needs to know about a plan that won't
    /// load, because it says which part of the file to go and look at.
    #[test]
    fn a_refusal_says_which_floor_it_is_about() {
        let plan = Floorplan {
            floors: [
                (ground(), Level::default()),
                (
                    "upstairs".parse().expect("a valid floor id"),
                    Level {
                        walls: vec![wall((0, 0), (0, 0))],
                        ..Level::default()
                    },
                ),
            ]
            .into(),
        };
        let error = plan.check().expect_err("a wall with no length").to_string();
        assert!(error.contains("upstairs"), "{error}");
    }

    #[test]
    fn a_room_needs_enough_corners_to_be_a_shape_and_may_only_be_drawn_once() {
        let square = &[(0, 0), (400, 0), (400, 300), (0, 300)][..];
        assert!(
            on_ground(Level {
                areas: vec![area("kitchen", square)],
                ..Level::default()
            })
            .check()
            .is_ok()
        );
        assert!(
            on_ground(Level {
                areas: vec![area("kitchen", &[(0, 0), (400, 0)])],
                ..Level::default()
            })
            .check()
            .is_err(),
            "two corners is a line, not a room"
        );
        assert!(
            on_ground(Level {
                areas: vec![area("kitchen", square), area("kitchen", square)],
                ..Level::default()
            })
            .check()
            .is_err(),
            "the same room drawn twice on one floor"
        );
    }

    /// The counterpart of the rule above: a room can honestly be in two places, a device
    /// cannot. Whoever read a plan that said otherwise would have to pick one.
    #[test]
    fn a_device_is_drawn_once_in_the_whole_home() {
        let lamp = || {
            PlacedDevice::new(
                "demo_lamp".parse().expect("a valid device id"),
                Point::new(120, 90),
            )
        };
        let level = Level {
            devices: vec![lamp()],
            ..Level::default()
        };
        assert!(on_ground(level.clone()).check().is_ok(), "once is fine");

        let twice = Floorplan {
            floors: [
                (ground(), level.clone()),
                ("upstairs".parse().expect("a valid floor id"), level),
            ]
            .into(),
        };
        let error = twice.check().expect_err("the same lamp on two floors");
        assert!(error.to_string().contains("demo_lamp"), "{error}");

        let same_floor = Floorplan {
            floors: [(
                ground(),
                Level {
                    devices: vec![lamp(), lamp()],
                    ..Level::default()
                },
            )]
            .into(),
        };
        assert!(same_floor.check().is_err(), "or twice on one floor");
    }

    /// A switch that drives three ceiling lights can be drawn over each of them: every marker
    /// after the first is a copy, on this floor or another, and only the original is where the
    /// device is.
    #[test]
    fn a_device_may_have_copies_anywhere() {
        let lamp = PlacedDevice::new(
            "demo_lamp".parse().expect("a valid device id"),
            Point::new(120, 90),
        );
        let copy = PlacedDevice {
            copy: true,
            ..lamp.clone()
        };
        let plan = Floorplan {
            floors: [
                (
                    ground(),
                    Level {
                        devices: vec![lamp, copy.clone(), copy.clone()],
                        ..Level::default()
                    },
                ),
                (
                    "upstairs".parse().expect("a valid floor id"),
                    Level {
                        devices: vec![copy],
                        ..Level::default()
                    },
                ),
            ]
            .into(),
        };
        assert!(plan.check().is_ok(), "{:?}", plan.check());
    }

    /// Taking the original away hands its place to a copy, once.
    #[test]
    fn the_first_copy_becomes_the_original_when_it_goes() {
        let copy = PlacedDevice {
            copy: true,
            ..PlacedDevice::new(
                "demo_lamp".parse().expect("a valid device id"),
                Point::new(0, 0),
            )
        };
        let mut plan = on_ground(Level {
            devices: vec![copy.clone(), copy],
            ..Level::default()
        });
        plan.keep_originals();
        let copies: Vec<bool> = plan.floors[&ground()]
            .devices
            .iter()
            .map(|placed| placed.copy)
            .collect();
        assert_eq!(copies, [false, true]);
        assert!(plan.check().is_ok());
    }

    /// A helper has no device, so it is put down as the entity it is. A marker is one or the
    /// other: neither, or both, is refused.
    #[test]
    fn a_helper_is_placed_as_its_entity() {
        let entity: EntityId = "switch.guests_over".parse().expect("a valid entity id");
        let helper = PlacedDevice::entity(entity.clone(), Point::new(10, 10));
        let text = toml::to_string(&helper).expect("toml");
        assert!(text.contains("entity = \"switch.guests_over\""), "{text}");
        assert!(!text.contains("device"), "{text}");
        assert_eq!(helper.marked(), Some(Marked::Entity(entity.clone())));
        assert!(
            on_ground(Level {
                devices: vec![helper.clone()],
                ..Level::default()
            })
            .check()
            .is_ok()
        );

        let both = PlacedDevice {
            device: Some("demo_lamp".parse().expect("a valid device id")),
            ..helper.clone()
        };
        let neither = PlacedDevice {
            entity: None,
            ..helper
        };
        for wrong in [both, neither] {
            let plan = on_ground(Level {
                devices: vec![wrong],
                ..Level::default()
            });
            assert!(plan.check().is_err());
        }
    }

    /// A chosen glyph is written by name, and a plan without one writes nothing.
    #[test]
    fn a_chosen_glyph_is_written_by_name() {
        let lamp = PlacedDevice::new(
            "demo_switch".parse().expect("a valid device id"),
            Point::new(0, 0),
        );
        assert!(!toml::to_string(&lamp).expect("toml").contains("icon"));
        let shown = PlacedDevice {
            icon: Some(Glyph::CeilingLight),
            ..lamp
        };
        let text = toml::to_string(&shown).expect("toml");
        assert!(text.contains("icon = \"ceiling_light\""), "{text}");
        let back: PlacedDevice = toml::from_str(&text).expect("toml");
        assert_eq!(back, shown);
    }

    /// Every glyph is listed once and reads back as itself, since its name is what a file keeps.
    #[test]
    fn every_glyph_is_listed_once_and_reads_back() {
        let mut seen = std::collections::BTreeSet::new();
        for glyph in Glyph::ALL {
            let name = serde_json::to_string(glyph).expect("json");
            assert!(seen.insert(name.clone()), "{name} twice");
            assert_eq!(serde_json::from_str::<Glyph>(&name).expect("json"), *glyph);
        }
    }

    /// An overhead door is written as one, and a door that says nothing is still hung near.
    #[test]
    fn an_overhead_door_is_written_as_one() {
        let door = Opening {
            hinge: Hinge::Overhead,
            ..Opening::new(OpeningKind::Door, 150, 240)
        };
        let text = toml::to_string(&door).expect("toml");
        assert!(text.contains("hinge = \"overhead\""), "{text}");
        assert_eq!(toml::from_str::<Opening>(&text).expect("toml"), door);
    }

    /// The same room may be traced on two floors — a stairwell, a double-height hall — because
    /// the rule is one shape per floor, not one shape in the home.
    #[test]
    fn a_room_may_be_traced_on_more_than_one_floor() {
        let square = &[(0, 0), (400, 0), (400, 300), (0, 300)][..];
        let level = Level {
            areas: vec![area("stairs", square)],
            ..Level::default()
        };
        let plan = Floorplan {
            floors: [
                (ground(), level.clone()),
                ("upstairs".parse().expect("a valid floor id"), level),
            ]
            .into(),
        };
        assert!(plan.check().is_ok());
    }

    /// An L-shaped room is why this counts crossings rather than testing a box: the notch has
    /// to be outside the room even though it's inside its bounds.
    #[test]
    fn what_is_inside_a_room_counts_crossings() {
        let ell = area(
            "hall",
            &[
                (0, 0),
                (400, 0),
                (400, 200),
                (200, 200),
                (200, 400),
                (0, 400),
            ],
        );
        assert!(ell.contains(Point::new(100, 100)), "the top-left");
        assert!(ell.contains(Point::new(300, 100)), "the arm");
        assert!(ell.contains(Point::new(100, 300)), "the leg");
        assert!(!ell.contains(Point::new(300, 300)), "the notch is outside");
        assert!(!ell.contains(Point::new(500, 100)), "and so is the garden");
        assert!(
            !area("empty", &[]).contains(Point::new(0, 0)),
            "a shape with no corners holds nothing"
        );
    }

    #[test]
    fn a_rooms_label_goes_in_the_middle_of_it() {
        let square = area("kitchen", &[(0, 0), (400, 0), (400, 300), (0, 300)]);
        assert_eq!(square.middle(), Some(Point::new(200, 150)));
        assert_eq!(area("empty", &[]).middle(), None);
    }

    /// A label somebody moved is written next to the middle, as the offset it was dragged to; a
    /// label nobody touched is the default and doesn't clutter the file.
    #[test]
    fn a_moved_label_is_written_and_a_middle_one_is_not() {
        let moved = PlacedArea {
            label: Point::new(30, -40),
            ..area("kitchen", &[(0, 0), (400, 0), (400, 300), (0, 300)])
        };
        let json = serde_json::to_string(&moved).expect("json");
        assert!(json.contains("\"label\":[30,-40]"), "{json}");
        let back: PlacedArea = serde_json::from_str(&json).expect("json");
        assert_eq!(back.label, Point::new(30, -40));

        let at_the_middle = area("kitchen", &[(0, 0), (400, 0), (400, 300), (0, 300)]);
        let json = serde_json::to_string(&at_the_middle).expect("json");
        assert!(!json.contains("label"), "{json}");
        let from_file: PlacedArea = serde_json::from_str(
            r#"{"area":"kitchen","points":[[0,0],[400,0],[400,300],[0,300]]}"#,
        )
        .expect("an old plan, without a label");
        assert_eq!(from_file.label, Point::new(0, 0));
    }

    /// A room keeps the colour it was given, says it by name, and a room nobody coloured says
    /// nothing and wears the colour its id picks — the same one every time.
    #[test]
    fn a_room_wears_the_colour_it_was_given_or_its_own() {
        let square = &[(0, 0), (400, 0), (400, 300), (0, 300)][..];
        let plain = area("kitchen", square);
        assert!(
            !serde_json::to_string(&plain)
                .expect("json")
                .contains("tint")
        );
        assert_eq!(plain.shade(), Tint::of(&plain.area));
        assert_eq!(plain.shade(), area("kitchen", square).shade());

        let painted = PlacedArea {
            tint: Some(Tint::Sky),
            ..plain
        };
        let json = serde_json::to_string(&painted).expect("json");
        assert!(json.contains(r#""tint":"sky""#), "{json}");
        let back: PlacedArea = serde_json::from_str(&json).expect("json");
        assert_eq!(back.shade(), Tint::Sky);

        for tint in Tint::ALL {
            let written = serde_json::to_string(&tint).expect("json");
            assert_eq!(written, format!("\"{}\"", tint.name()));
        }
        assert!(serde_json::from_str::<Tint>(r##""#c4552b""##).is_err());
    }

    /// A door drawn before it could be told which way it swings reads as it always did, and
    /// writes nothing new; one that has been told keeps what it was told.
    #[test]
    fn an_opening_only_writes_what_was_said_about_it() {
        let plain = r#"{"kind":"door","at":200,"width":80}"#;
        let door: Opening = serde_json::from_str(plain).expect("an old door");
        assert_eq!(door, Opening::new(OpeningKind::Door, 200, 80));
        assert_eq!(
            (door.side, door.hinge, &door.sensor),
            (Side::Left, Hinge::Near, &None)
        );
        assert_eq!(serde_json::to_string(&door).expect("json"), plain);

        let told = Opening {
            side: Side::Right,
            hinge: Hinge::Far,
            sensor: Some(
                "binary_sensor.front_door_contact"
                    .parse()
                    .expect("a valid entity id"),
            ),
            ..Opening::new(OpeningKind::Door, 200, 80)
        };
        let json = serde_json::to_string(&told).expect("json");
        assert!(
            json.contains(
                r#""side":"right","hinge":"far","sensor":"binary_sensor.front_door_contact""#
            ),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<Opening>(&json).expect("json"), told);
    }

    /// A radar is aimed somewhere on the compass and sees a sensible width, and a plan drawn
    /// before either could be said still loads and still writes the same file.
    #[test]
    fn a_device_faces_a_real_direction_and_sees_a_sensible_width() {
        let aimed = |facing, field_of_view| {
            on_ground(Level {
                devices: vec![PlacedDevice {
                    facing,
                    field_of_view,
                    ..PlacedDevice::new(
                        "demo_mmwave".parse().expect("a valid device id"),
                        Point::new(0, 0),
                    )
                }],
                ..Level::default()
            })
            .check()
        };
        assert!(aimed(Some(0), None).is_ok());
        assert!(aimed(Some(359), Some(20)).is_ok());
        assert!(aimed(Some(90), Some(180)).is_ok());
        assert!(
            aimed(None, Some(100)).is_ok(),
            "a width with nowhere to point is only unused"
        );
        let error = aimed(Some(400), None).expect_err("more than a full turn");
        assert!(error.to_string().contains("demo_mmwave"), "{error}");
        assert!(aimed(Some(360), None).is_err(), "a full turn is 0");
        assert!(aimed(Some(90), Some(5)).is_err(), "a line, not a field");
        assert!(aimed(Some(90), Some(181)).is_err(), "through its own wall");

        let old: PlacedDevice =
            serde_json::from_str(r#"{"device":"demo_lamp","at":[120,90]}"#).expect("an old plan");
        assert_eq!(old.facing, None);
        assert_eq!(old.view_angle(), PlacedDevice::DEFAULT_FIELD_OF_VIEW);
        assert_eq!(
            serde_json::to_string(&old).expect("json"),
            r#"{"device":"demo_lamp","at":[120,90]}"#,
            "and nothing new is written for it"
        );
    }

    fn ops(json: &str) -> Vec<PlanOp> {
        serde_json::from_str(json).expect("a batch of changes")
    }

    /// A room is four walls, a door and an outline, asked for in one go — which is how the
    /// assistant asks, because it gets few goes.
    #[test]
    fn a_batch_of_changes_draws_a_room() {
        let mut level = Level::default();
        level
            .apply(&ops(
                r#"[
                    {"op":"add_wall","from":[0,0],"to":[400,0],"thickness":20},
                    {"op":"add_wall","from":[400,0],"to":[400,300]},
                    {"op":"add_wall","from":[400,300],"to":[0,300]},
                    {"op":"add_wall","from":[0,300],"to":[0,0]},
                    {"op":"add_opening","wall":3,"kind":"door","at":200},
                    {"op":"add_opening","wall":1,"kind":"window","at":200,"width":120,"side":"right"},
                    {"op":"trace_area","area":"kitchen","points":[[0,0],[400,0],[400,300],[0,300]],"tint":"sky"}
                ]"#,
            ))
            .expect("a room");
        assert_eq!(level.walls.len(), 4);
        assert_eq!(
            (level.walls[0].thickness, level.walls[1].thickness),
            (20, Wall::DEFAULT_THICKNESS)
        );
        assert_eq!(
            level.walls[2].openings,
            vec![Opening::new(OpeningKind::Door, 200, 80)]
        );
        assert_eq!(level.walls[0].openings[0].side, Side::Right);
        assert_eq!(level.areas[0].shade(), Tint::Sky);
        assert!(on_ground(level).check().is_ok());
    }

    /// Numbers mean the plan as it was described, all the way through a batch.
    #[test]
    fn what_a_batch_removes_is_named_by_the_numbers_it_was_read_with() {
        let mut level = Level {
            walls: vec![
                wall((0, 0), (400, 0)),
                wall((400, 0), (400, 300)),
                wall((400, 300), (0, 300)),
            ],
            ..Level::default()
        };
        level.walls[2].openings = vec![
            Opening::new(OpeningKind::Door, 100, 80),
            Opening::new(OpeningKind::Window, 300, 100),
        ];
        level
            .apply(&ops(r#"[
                    {"op":"remove_wall","wall":1},
                    {"op":"remove_wall","wall":2},
                    {"op":"remove_opening","wall":3,"opening":1},
                    {"op":"add_wall","from":[0,300],"to":[0,0]},
                    {"op":"add_opening","wall":4,"kind":"door","at":150}
                ]"#))
            .expect("changes that can all be made");
        assert_eq!(
            level
                .walls
                .iter()
                .map(|wall| (wall.from, wall.openings.len()))
                .collect::<Vec<_>>(),
            vec![(Point::new(400, 300), 1), (Point::new(0, 300), 1)]
        );
        assert_eq!(level.walls[0].openings[0].kind, OpeningKind::Window);
    }

    /// A room traced again keeps what was said about the room, and a batch that can't be made
    /// in full isn't made at all.
    #[test]
    fn a_batch_is_all_or_nothing_and_says_which_change_was_wrong() {
        let square = &[(0, 0), (400, 0), (400, 300), (0, 300)][..];
        let mut level = Level {
            walls: vec![wall((0, 0), (400, 0))],
            areas: vec![PlacedArea {
                label: Point::new(30, -40),
                tint: Some(Tint::Moss),
                ..area("kitchen", square)
            }],
            ..Level::default()
        };
        let before = level.clone();

        let refused = |level: &mut Level, json: &str| {
            let error = level
                .apply(&ops(json))
                .expect_err("a change that cannot be made");
            error.to_string()
        };
        let why = refused(
            &mut level,
            r#"[{"op":"add_wall","from":[0,0],"to":[0,300]},{"op":"remove_wall","wall":7}]"#,
        );
        assert!(why.contains("change 2") && why.contains("wall 7"), "{why}");
        assert_eq!(level, before, "the wall before it was not added either");
        let why = refused(
            &mut level,
            r#"[{"op":"remove_opening","wall":1,"opening":1}]"#,
        );
        assert!(why.contains("opening 1 in wall 1"), "{why}");
        let why = refused(&mut level, r#"[{"op":"remove_area","area":"hall"}]"#);
        assert!(why.contains("hall"), "{why}");
        let why = refused(
            &mut level,
            r#"[{"op":"add_wall","from":[0,0],"to":[0,300],"thickness":0}]"#,
        );
        assert!(why.contains("thick"), "{why}");
        assert!(serde_json::from_str::<Vec<PlanOp>>(r#"[{"op":"paint_wall","wall":1}]"#).is_err());
        assert_eq!(level, before);

        level
            .apply(&ops(
                r#"[{"op":"trace_area","area":"kitchen","points":[[0,0],[500,0],[500,300],[0,300]]}]"#,
            ))
            .expect("a room traced again");
        assert_eq!(level.areas.len(), 1);
        assert_eq!(
            (level.areas[0].label, level.areas[0].tint),
            (Point::new(30, -40), Some(Tint::Moss))
        );
        assert_eq!(level.areas[0].points[1], Point::new(500, 0));
    }

    /// The plan a first run has: one that says nothing, and writes nothing.
    #[test]
    fn an_empty_plan_is_fine_and_knows_it_is_empty() {
        let plan = Floorplan::default();
        assert!(plan.is_empty());
        assert!(plan.check().is_ok());
        assert_eq!(serde_json::to_string(&plan).expect("json"), "{}");
    }

    /// A floor somebody drew on and then cleared is not a floor with a plan.
    #[test]
    fn a_floor_with_nothing_on_it_is_tidied_away() {
        let mut plan = Floorplan::default();
        plan.level_mut(&ground());
        assert!(plan.is_empty(), "nothing has been drawn on it");
        plan.tidy();
        assert!(plan.floors.is_empty());
        assert_eq!(serde_json::to_string(&plan).expect("json"), "{}");
    }
}
