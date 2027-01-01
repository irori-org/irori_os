//! What one person can see and use (`docs/specs/access.md` §1).
//!
//! The answer for a person held to some rooms is a set of the things in them, worked out when
//! the registry or what was said about it changes, so asking is a lookup. This is the only place
//! that decides it: the page, the command line, the assistant and the engines all ask here.
//!
//! A device is in the room a person **saved** for it. One that only says where it would like to
//! be (`suggested_area`) is placed by name for the owner's view and doesn't count here: a device
//! doesn't join somebody's room by being plugged in. A thing with no device and no room of its
//! own (a helper, a computed value) is in no room.

use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use irori_types::{
    Area, AreaId, Device, DeviceId, Entity, EntityId, EntityState, Floor, FloorId, Floorplan,
    Origin, TokenId, UserId,
};

use crate::Core;
use crate::home::Home;

/// Who a person with only some rooms is told a change came from, when it was a person or a
/// program: that it was one, and not which (`docs/specs/access.md` §2).
static SOMEONE: LazyLock<UserId> =
    LazyLock::new(|| UserId::try_from("someone").expect("a valid id"));
static SOME_PROGRAM: LazyLock<TokenId> =
    LazyLock::new(|| TokenId::try_from("someone").expect("a valid id"));

/// The things in some rooms.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rooms {
    areas: BTreeSet<AreaId>,
    floors: BTreeSet<FloorId>,
    devices: BTreeSet<DeviceId>,
    entities: BTreeSet<EntityId>,
}

impl Rooms {
    #[cfg(test)]
    pub(crate) fn clone_of(other: &Rooms) -> Rooms {
        Rooms {
            areas: other.areas.clone(),
            floors: other.floors.clone(),
            devices: other.devices.clone(),
            entities: other.entities.clone(),
        }
    }

    /// What is in `wanted` right now. A room that isn't there is skipped: a name in `users.toml`
    /// for a room not made yet means nothing until it is.
    pub(crate) fn of(home: &Home, wanted: &[AreaId]) -> Self {
        let settings = home.settings();
        let areas: BTreeSet<AreaId> = wanted
            .iter()
            .filter(|id| settings.area(id).is_some())
            .cloned()
            .collect();
        let floors = areas
            .iter()
            .filter_map(|id| settings.area(id)?.floor_id.clone())
            .collect();
        let devices: BTreeSet<DeviceId> = home
            .devices()
            .filter(|device| {
                settings
                    .devices
                    .get(&device.id)
                    .and_then(|saved| saved.area.area())
                    .is_some_and(|room| areas.contains(room))
            })
            .map(|device| device.id.clone())
            .collect();
        // An entity a person put in a room of its own is there; any other is where its device
        // is. One that follows another's room (`room_of`) is theirs exactly when that other one
        // is: its own `area_id` is only the room it is shown in, which may be no more than what
        // the followed device suggested.
        let entities = home
            .entities()
            .filter(|entity| {
                let Some(entity) = home.stands_for(entity) else {
                    return false;
                };
                match &entity.area_id {
                    Some(room) => areas.contains(room),
                    None => entity
                        .device_id
                        .as_ref()
                        .is_some_and(|device| devices.contains(device)),
                }
            })
            .map(|entity| entity.id.clone())
            .collect();
        Self {
            areas,
            floors,
            devices,
            entities,
        }
    }
}

/// How much of the home a person has.
#[derive(Debug, Clone)]
pub enum Reach {
    /// All of it: an owner, a user with no rooms listed, and anybody in an open home.
    Whole,
    /// What is in some rooms, and nothing else.
    Rooms(Arc<Rooms>),
}

impl Reach {
    /// Nothing at all: somebody who isn't anybody. Where a request has no one behind it, this is
    /// what it gets, so a missing answer can't turn into the whole home.
    pub fn nothing() -> Self {
        Self::Rooms(Arc::new(Rooms::default()))
    }

    pub fn is_whole(&self) -> bool {
        matches!(self, Self::Whole)
    }

    /// The entities they have, or `None` for the whole home.
    pub fn entity_ids(&self) -> Option<Vec<EntityId>> {
        match self {
            Self::Whole => None,
            Self::Rooms(rooms) => Some(rooms.entities.iter().cloned().collect()),
        }
    }

    /// Everything they have (rooms, floors, devices, entities) as one list of tagged ids, or
    /// `None` for the whole home. For whoever must notice that something stopped being theirs:
    /// a room or a device with nothing in it is theirs too.
    pub fn marks(&self) -> Option<Vec<String>> {
        match self {
            Self::Whole => None,
            Self::Rooms(rooms) => Some(
                rooms
                    .areas
                    .iter()
                    .map(|id| format!("a:{id}"))
                    .chain(rooms.floors.iter().map(|id| format!("f:{id}")))
                    .chain(rooms.devices.iter().map(|id| format!("d:{id}")))
                    .chain(rooms.entities.iter().map(|id| format!("e:{id}")))
                    .collect(),
            ),
        }
    }

    pub fn sees_entity(&self, id: &EntityId) -> bool {
        match self {
            Self::Whole => true,
            Self::Rooms(rooms) => rooms.entities.contains(id),
        }
    }

    pub fn sees_device(&self, id: &DeviceId) -> bool {
        match self {
            Self::Whole => true,
            Self::Rooms(rooms) => rooms.devices.contains(id),
        }
    }

    pub fn sees_area(&self, id: &AreaId) -> bool {
        match self {
            Self::Whole => true,
            Self::Rooms(rooms) => rooms.areas.contains(id),
        }
    }

    /// A floor is theirs to see when one of their rooms is on it.
    pub fn sees_floor(&self, id: &FloorId) -> bool {
        match self {
            Self::Whole => true,
            Self::Rooms(rooms) => rooms.floors.contains(id),
        }
    }
}

/// What is shown of a list. Each takes the whole list and gives back what the person has; for
/// [`Reach::Whole`] that is the list itself, untouched, so the owner pays for nothing.
impl Reach {
    pub fn devices(&self, mut devices: Vec<Device>) -> Vec<Device> {
        if self.is_whole() {
            return devices;
        }
        devices.retain(|device| self.sees_device(&device.id));
        for device in &mut devices {
            // What it says about a hub or a room it isn't in would name a thing the person has
            // no room for. They see the device; the rest of the wiring is the owner's.
            if device
                .via_device_id
                .as_ref()
                .is_some_and(|via| !self.sees_device(via))
            {
                device.via_device_id = None;
            }
            device.suggested_area = None;
        }
        devices
    }

    pub fn entities(&self, mut entities: Vec<Entity>) -> Vec<Entity> {
        if !self.is_whole() {
            entities.retain(|entity| self.sees_entity(&entity.id));
        }
        entities
    }

    pub fn states(&self, mut states: Vec<EntityState>) -> Vec<EntityState> {
        if !self.is_whole() {
            states.retain(|state| self.sees_entity(&state.entity_id));
        }
        states.into_iter().map(|state| self.state(state)).collect()
    }

    /// One state as this person is told it, for a state that didn't come from [`Seen`]: a live
    /// change, or one a command made. Whoever has the whole home gets it untouched. For anybody
    /// else, the id of the person or the program it came from is taken out; that it came from
    /// one stays, and so does a flow or the device itself.
    pub fn state(&self, mut state: EntityState) -> EntityState {
        if !self.is_whole() {
            match &mut state.context.origin {
                Origin::User { user_id } => *user_id = SOMEONE.clone(),
                Origin::Api { token_id } => *token_id = SOME_PROGRAM.clone(),
                Origin::Device { .. } | Origin::Automation { .. } | Origin::System => {}
            }
        }
        state
    }

    pub fn areas(&self, mut areas: Vec<Area>) -> Vec<Area> {
        if !self.is_whole() {
            areas.retain(|area| self.sees_area(&area.id));
        }
        areas
    }

    pub fn floors(&self, mut floors: Vec<Floor>) -> Vec<Floor> {
        if !self.is_whole() {
            floors.retain(|floor| self.sees_floor(&floor.id));
        }
        floors
    }

    /// The plan with only their floors, their rooms' shapes, and their things on it. The walls of
    /// a floor they have a room on stay: a wall is structure, not a thing in the home, and a room
    /// drawn with no walls round it would be a label floating on a page.
    pub fn floorplan(&self, plan: Floorplan) -> Floorplan {
        if self.is_whole() {
            return plan;
        }
        let mut floors = plan.floors;
        floors.retain(|id, _| self.sees_floor(id));
        for level in floors.values_mut() {
            level.areas.retain(|placed| self.sees_area(&placed.area));
            level
                .devices
                .retain(|placed| match (&placed.device, &placed.entity) {
                    (Some(device), _) => self.sees_device(device),
                    (None, Some(entity)) => self.sees_entity(entity),
                    (None, None) => false,
                });
        }
        Floorplan { floors }
    }
}

/// The home as one person has it. Every way to read the home on somebody's behalf goes through
/// here: a list holds what is in their reach, and a lookup by id answers `None` for a thing that
/// is outside it, which is what a thing that was never there answers too. A handler given a
/// `Seen` has no whole-home list to forget to filter. (`Core`'s own getters are the whole home's,
/// and are for the code that runs it: a test fails when request-handling code calls one without
/// saying why.)
#[derive(Debug, Clone, Copy)]
pub struct Seen<'a> {
    core: &'a Core,
    reach: &'a Reach,
}

impl Core {
    /// The home as `reach` has it.
    pub fn seen<'a>(&'a self, reach: &'a Reach) -> Seen<'a> {
        Seen { core: self, reach }
    }
}

impl Seen<'_> {
    pub fn reach(&self) -> &Reach {
        self.reach
    }

    pub fn devices(&self) -> Vec<Device> {
        self.reach.devices(self.core.devices())
    }

    pub fn device(&self, id: &DeviceId) -> Option<Device> {
        self.devices().into_iter().find(|device| &device.id == id)
    }

    pub fn entities(&self) -> Vec<Entity> {
        self.reach.entities(self.core.entities())
    }

    pub fn entity(&self, id: &EntityId) -> Option<Entity> {
        self.reach
            .sees_entity(id)
            .then(|| self.core.entity(id))
            .flatten()
    }

    pub fn states(&self) -> Vec<EntityState> {
        self.reach.states(self.core.states())
    }

    pub fn state(&self, id: &EntityId) -> Option<EntityState> {
        self.reach
            .sees_entity(id)
            .then(|| self.core.state(id))
            .flatten()
            .map(|state| self.reach.state(state))
    }

    pub fn areas(&self) -> Vec<Area> {
        self.reach.areas(self.core.areas())
    }

    pub fn floors(&self) -> Vec<Floor> {
        self.reach.floors(self.core.floors())
    }

    pub fn floorplan(&self) -> Floorplan {
        self.reach.floorplan(self.core.floorplan())
    }
}
