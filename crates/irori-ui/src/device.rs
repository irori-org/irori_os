//! One device: everything Irori knows about it, everything it provides, and the two things
//! that are yours to decide — what to call it and which area it's in.
//!
//! The list pages answer "what's going on"; this one answers "what is this thing" — which
//! protocol brought it in, what it calls itself, what firmware it's running, and which
//! entities belong to it.

use std::sync::atomic::{AtomicUsize, Ordering};

use irori_types::{
    Area, AreaId, Availability, Capabilities, Device, Entity, EntityGroup, EntityId, EntityState,
    SensorValue, State, StateClass,
};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use leptos_router::hooks::use_params_map;

use crate::api::{self, DeviceEdit, Home};
use crate::chart;

/// The two picker choices that aren't an area. Neither can collide with an area id: one is empty
/// and the other has a space in it, and a slug can have neither.
const NOWHERE: &str = "";
const LET_THE_DEVICE_SAY: &str = "let the device say";
use crate::devices::{self, Controls};
use crate::settings::named;
use crate::timeline;

/// What this page shows that isn't a live reading: the device itself, the areas it could be in,
/// and which entities it has.
///
/// Kept apart from the readings on purpose. A chatty device — a presence sensor reports every
/// second — would otherwise rebuild the whole page that often, and a rebuilt page throws away
/// whatever half-typed name is in an open rename box. Everything a person can edit hangs off
/// this, so it only redraws when one of these things actually changes.
#[derive(Debug, Clone, PartialEq)]
struct Shape {
    device: Option<Device>,
    areas: Vec<Area>,
    entities: Vec<Entity>,
    /// What it has that Irori has no entity kind for yet, as its protocol says.
    unmodeled: Vec<irori_types::Unmodeled>,
    /// Whether any device is known at all, for telling "no such device" from "nothing yet".
    any_devices: bool,
    /// The device this one is a copy of: its name, and its page while it's in the home. Part
    /// of the shape so the line follows the twin being added, renamed or gone.
    twin: Option<(String, Option<String>)>,
    /// The other extensions that reach this same device, by their own names where the page
    /// knows them (`docs/specs/protocols.md` §6.1). In the shape for the same reason.
    also_through: Vec<String>,
    /// Whether it may be handed over to another way of reaching it, or back: it's a copy of
    /// another device, or another extension reaches it too. The card asks Irori which, and
    /// draws nothing when neither can be done.
    may_hand_over: bool,
}

#[component]
pub fn DevicePage() -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let controls = expect_context::<Controls>();
    let params = use_params_map();
    let trouble = RwSignal::new(None::<String>);
    provide_context(crate::device_activity::ShowHistory(RwSignal::new(None)));
    // Created here, once, rather than inside what redraws: a field being typed in has to
    // survive a reading arriving underneath it.
    let editing = Editing {
        field: RwSignal::new(None),
        draft: RwSignal::new(String::new()),
    };
    let choices = crate::device_activity::Choices::new();

    // Once a device is ignored it has no page any more: go back to the list, which says where it went.
    let navigate = leptos_router::hooks::use_navigate();
    let leave = Callback::new(move |()| navigate("/devices", Default::default()));

    // This device's name is the one that travels back to its row, whichever way it was reached.
    let travelling = expect_context::<crate::transition::Travelling>().0;
    Effect::new(move |_| travelling.set(params.read().get("id")));

    let shape = Memo::new(move |_| {
        shape_of(
            &live.home.get(),
            &params.read().get("id").unwrap_or_default(),
        )
    });

    move || {
        let shape = shape.get();
        match shape.device.clone() {
            None => missing(
                &params.read().get("id").unwrap_or_default(),
                shape.any_devices,
            )
            .into_any(),
            Some(device) => {
                page(device, shape, leave, controls, trouble, editing, choices).into_any()
            }
        }
    }
}

/// Everything this page draws from, except the readings.
///
/// A `Memo` over this is what keeps the page still: two homes that differ only in what the
/// sensors are saying produce the same `Shape`, so the page isn't rebuilt and an open rename box
/// keeps its text and its focus.
fn shape_of(home: &Home, id: &str) -> Shape {
    let device = home
        .devices
        .iter()
        .find(|device| device.id.as_str() == id)
        .cloned();
    let entities = device
        .as_ref()
        .map(|device| of_device(home, device))
        .unwrap_or_default();
    let unmodeled = device
        .as_ref()
        .map(|device| {
            home.extensions
                .iter()
                .filter(|(id, _)| id.as_str() == device.protocol.as_str())
                .flat_map(|(_, extension)| &extension.unmodeled)
                .filter(|entry| entry.device_unique_id.as_ref() == Some(&device.unique_id))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let twin = device
        .as_ref()
        .and_then(|device| device.duplicate_of.as_ref())
        .map(|twin| twin_of(home, twin));
    let also_through = device
        .as_ref()
        .map(|device| {
            device
                .also_through
                .iter()
                .map(|protocol| {
                    home.extensions
                        .iter()
                        .find(|(id, _)| id.as_str() == protocol.as_str())
                        .map(|(_, extension)| extension.name.clone())
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| protocol.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    // Whether the twin is in the home doesn't decide it: one handed over steps aside and
    // waits, and is handed back from here.
    let may_hand_over = device
        .as_ref()
        .is_some_and(|device| !device.also_through.is_empty() || device.duplicate_of.is_some());
    Shape {
        may_hand_over,
        device,
        areas: home.areas.clone(),
        entities,
        unmodeled,
        any_devices: !home.devices.is_empty(),
        twin,
        also_through,
    }
}

/// The device a copy is the same as, by name: a link when it's in the home, and only its name
/// while it waits to be added, since it has no page of its own yet.
fn twin_of(home: &Home, twin: &irori_types::DeviceId) -> (String, Option<String>) {
    if let Some(found) = home.devices.iter().find(|other| &other.id == twin) {
        (found.name.to_string(), Some(format!("/devices/{twin}")))
    } else if let Some(held) = home.held.iter().find(|other| &other.id == twin) {
        (format!("{} (waiting to be added)", held.name), None)
    } else {
        // Itself a hidden copy, or gone: there's nothing to show of it but an id.
        ("another device".to_owned(), None)
    }
}

/// The device's entities, in the order its page lists them: by group, then the device's own
/// entity, then by name. (The list pages keep their own order, by category and name.)
fn of_device(home: &Home, device: &Device) -> Vec<Entity> {
    let mut entities: Vec<Entity> = home
        .entities
        .iter()
        .filter(|entity| entity.device_id.as_ref() == Some(&device.id))
        .cloned()
        .collect();
    // By group, as the page lists them; in each, the device's own entity first (the one named
    // after it), then by name.
    let key = |entity: &Entity| {
        (
            group_of(entity),
            entity.name != device.name,
            entity.name.to_string(),
            entity.id.clone(),
        )
    };
    entities.sort_by_cached_key(key);
    entities
}

/// Where an entity is listed on its device's page.
fn group_of(entity: &Entity) -> EntityGroup {
    EntityGroup::of(entity.capabilities.kind(), entity.entity_category)
}

/// One thing in a group: an entity's row, or a table of the entities that share its title.
#[derive(Debug, Clone, PartialEq)]
enum Item {
    Row(Box<Entity>),
    Table(String, Vec<Entity>),
}

/// The device's entities in their groups, in the order given, each group with something in it.
/// Entities that share a table become one grid, in the group of the first of them and where it
/// would have been, so a table is never split between groups.
fn in_groups(entities: Vec<Entity>) -> Vec<(EntityGroup, Vec<Item>)> {
    let mut items: Vec<(EntityGroup, Item)> = Vec::new();
    for entity in entities {
        let title = entity.table.as_ref().map(|cell| cell.title.clone());
        let table = title.as_ref().and_then(|title| {
            items.iter_mut().find_map(|(_, item)| match item {
                Item::Table(t, members) if t == title => Some(members),
                _ => None,
            })
        });
        match (title, table) {
            (_, Some(members)) => members.push(entity),
            (Some(title), None) => {
                items.push((group_of(&entity), Item::Table(title, vec![entity])))
            }
            (None, None) => items.push((group_of(&entity), Item::Row(Box::new(entity)))),
        }
    }
    let mut groups: Vec<(EntityGroup, Vec<Item>)> = Vec::new();
    for (group, item) in items {
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, members)) => members.push(item),
            None => groups.push((group, vec![item])),
        }
    }
    groups.sort_by_key(|(group, _)| *group);
    groups
}

/// How many entities a group holds, counting each of a table's.
fn entity_count(items: &[Item]) -> usize {
    items
        .iter()
        .map(|item| match item {
            Item::Row(_) => 1,
            Item::Table(_, members) => members.len(),
        })
        .sum()
}

/// What a group has above it on the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Heading {
    /// Nothing: the page's only group is its Controls or its Sensors.
    None,
    /// The group's title.
    Plain,
    /// A fold, closed until clicked, with the title and how many entities are in it.
    Folded(usize),
}

/// The heading of `group`, given whether it is the page's only group.
fn heading(group: EntityGroup, items: &[Item], only: bool) -> Heading {
    match group {
        EntityGroup::Controls | EntityGroup::Sensors if only => Heading::None,
        EntityGroup::Diagnostics if !only => Heading::Folded(entity_count(items)),
        _ => Heading::Plain,
    }
}

/// Which of the things on this page that are a person's to decide is being changed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Field {
    Name,
    Description,
    Area,
    Entity(EntityId),
}

/// What's being changed, and what has been typed for it. One at a time: opening another puts
/// the first away. Made once, above what redraws, so live readings can't throw away what's
/// being typed (ROADMAP D33).
#[derive(Debug, Clone, Copy)]
struct Editing {
    field: RwSignal<Option<Field>>,
    draft: RwSignal<String>,
}

impl Editing {
    fn is(self, field: &Field) -> bool {
        self.field.with(|open| open.as_ref() == Some(field))
    }

    fn open(self, field: Field, starting_from: &str) {
        self.draft.set(starting_from.to_owned());
        self.field.set(Some(field));
    }

    fn close(self) {
        self.field.set(None);
    }
}

fn page(
    device: Device,
    shape: Shape,
    leave: Callback<()>,
    controls: Controls,
    trouble: RwSignal<Option<String>>,
    editing: Editing,
    choices: crate::device_activity::Choices,
) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let areas = shape.areas.clone();
    // A camera's picture gets a card of its own, open, between what the device is and the rest
    // of what it has.
    let (cameras, entities): (Vec<Entity>, Vec<Entity>) =
        shape.entities.iter().cloned().partition(|entity| {
            matches!(
                entity.capabilities,
                Capabilities::Camera(_) | Capabilities::Image(_)
            )
        });
    let has_camera = !cameras.is_empty();
    // A camera's card and a table's cells have no history to open from the Activity card.
    let opens: Vec<EntityId> = entities
        .iter()
        .filter(|entity| entity.table.is_none())
        .map(|entity| entity.id.clone())
        .collect();
    let all_entities = shape.entities.clone();
    let active = device.id.clone();
    let also_has = also_has(&shape.unmodeled);
    let crate::Session(session) = expect_context::<crate::Session>();
    let owner = session.with_untracked(|s| s.as_ref().is_none_or(|s| s.owner));
    // Only the owner makes helpers, and only a switch can be shown as something else.
    let show_as = (owner
        && entities
            .iter()
            .any(|entity| matches!(entity.capabilities, Capabilities::Switch(_))))
    .then(ShowAs::new);
    let subtitle = [device.manufacturer.clone(), device.model.clone()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");

    let edit = {
        let id = device.id.clone();
        move |edit: DeviceEdit| {
            let id = id.clone();
            spawn_local(async move {
                match api::edit_device(&id, &edit).await {
                    Ok(()) => {
                        trouble.set(None);
                        crate::refresh(live);
                    }
                    Err(why) => trouble.set(Some(why)),
                }
            });
        }
    };

    // One name and one description: there is no second name anywhere to fall back to or keep
    // in step (ROADMAP D36). Each is saved on its own, where it's shown.
    let rename = {
        let edit = edit.clone();
        move || {
            let Some(name) = named(editing.draft.get_untracked(), trouble) else {
                return;
            };
            editing.close();
            edit(DeviceEdit {
                name: Some(Some(name)),
                ..DeviceEdit::default()
            });
        }
    };
    let describe = {
        let edit = edit.clone();
        move || {
            let typed = editing.draft.get_untracked();
            let description = match typed.trim() {
                "" => None,
                text => match irori_types::Description::try_from(text) {
                    Ok(description) => Some(description),
                    Err(e) => {
                        trouble.set(Some(e.to_string()));
                        return;
                    }
                },
            };
            editing.close();
            edit(DeviceEdit {
                description: Some(description),
                ..DeviceEdit::default()
            });
        }
    };
    let move_to = {
        let edit = edit.clone();
        move |chosen: String| {
            // The three the picker offers. "Nowhere" is a decision, not the absence of one:
            // without it, a device whose firmware names an area would be put straight back.
            let area = match chosen.as_str() {
                NOWHERE => Some(api::WhereTo::nowhere()),
                LET_THE_DEVICE_SAY => None,
                id => match AreaId::try_from(id) {
                    Ok(id) => Some(api::WhereTo::In(id)),
                    Err(e) => {
                        trouble.set(Some(e.to_string()));
                        return;
                    }
                },
            };
            editing.close();
            edit(DeviceEdit {
                area: Some(area),
                ..DeviceEdit::default()
            });
        }
    };

    // Removing asks first, in a window of Irori's own rather than the browser's: it says what
    // goes and how to get the device back, which is the part worth reading before pressing it.
    let confirming = RwSignal::new(false);
    let removed = device.id.clone();
    let handed = device.id.clone();
    // Whether its protocol keeps a network the device has to leave too, and what that's called.
    let (network, unpairs) = live.home.with_untracked(|home| {
        home.extensions
            .iter()
            .find(|(id, _)| id.as_str() == device.protocol.as_str())
            .map(|(_, extension)| (extension.name.clone(), extension.unpairs))
            .unwrap_or_default()
    });
    let also_through = shape.also_through.clone();
    let side = {
        let protocol = device.protocol.to_string();
        Memo::new(move |_| live.home.with(|home| crate::side::of(home, &protocol)))
    };
    let twin = shape.twin.clone();
    let may_hand_over = shape.may_hand_over;
    let what = device.name.to_string();
    let name = device.name.to_string();
    let description = device
        .description
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    let in_room = device.area_id.clone();
    let suggested = device.suggested_area.clone();
    // The area to say as plain text, until "Edit" turns it into the picker.
    let room_name = in_room.as_ref().and_then(|id| {
        areas
            .iter()
            .find(|area| area.id.as_str() == id.as_str())
            .map(|area| area.name.to_string())
    });
    // What the device's own suggestion amounts to right now. Irori doesn't send *why* a device
    // is where it is, and doesn't need to: comparing the suggestion with the areas that exist
    // and the area it's in tells all three stories apart.
    let asked_for = suggested.as_ref().and_then(|suggests| {
        areas
            .iter()
            .find(|area| {
                area.name
                    .as_str()
                    .trim()
                    .eq_ignore_ascii_case(suggests.as_str().trim())
            })
            .map(|area| area.id.clone())
    });
    let suggestion = match (&suggested, &asked_for) {
        (None, _) => None,
        (Some(suggests), None) => Some(format!(
            "The device reports the area \"{suggests}\". Irori does not create areas \
             automatically. Create an area with this name to place the device in it."
        )),
        (Some(suggests), Some(room)) if in_room.as_ref() == Some(room) => Some(format!(
            "The device reports the area \"{suggests}\" and is in it."
        )),
        // The area exists and the device isn't in it: somebody decided otherwise.
        (Some(suggests), Some(_)) => Some(format!(
            "The device reports the area \"{suggests}\" but was moved to a different area. Choose \
             \"Area reported by the device\" to use the reported area again."
        )),
    };

    view! {
        <p class="crumb"><A href="/devices" attr:class="quiet-button">"All devices"</A></p>
        <div class="page-head">
            // The same name the list's link had, so the name travels up from the row it was.
            <h1 style=crate::transition::device_name(device.id.as_ref())>
                {{
                    let (shown, from) = (name.clone(), name.clone());
                    crate::inline::editable(
                        format!("Rename {name}"),
                        "What to call it",
                        Signal::derive(move || editing.is(&Field::Name)),
                        editing.draft,
                        move || shown.clone().into_any(),
                        move || editing.open(Field::Name, &from),
                        rename,
                        move || editing.close(),
                    )
                }}
            </h1>
            <div class="page-actions">
                {may_hand_over.then(|| view! {
                    <crate::handover::HandoverButton device=handed.clone() />
                })}
                // Ask is quiet until a model is ready, and still a button: a disabled control
                // would swallow the click that opens Settings.
                <crate::assistant::Ask
                    scope=format!("device:{}", device.id)
                    title=device.name.to_string()
                />
                <button type="button" class="danger-button" on:click=move |_| confirming.set(true)>
                    "Remove"
                </button>
            </div>
        </div>
        {move || confirming.get().then(|| view! {
            <crate::removal::RemoveDevice
                id=removed.clone()
                name=what.clone()
                network=network.clone()
                unpairs=unpairs
                on_close=move || confirming.set(false)
                on_done=move || leave.run(())
            />
        })}
        <p class="description-lede">
            {{
                let (shown, from) = (description.clone(), description.clone());
                crate::inline::editable(
                    "Change the description".to_owned(),
                    "Its purpose or exact location",
                    Signal::derive(move || editing.is(&Field::Description)),
                    editing.draft,
                    move || {
                        if shown.is_empty() {
                            view! { <span class="muted">"No description"</span> }.into_any()
                        } else {
                            shown.clone().into_any()
                        }
                    },
                    move || editing.open(Field::Description, &from),
                    describe,
                    move || editing.close(),
                )
            }}
        </p>
        <p class="lede">{subtitle}</p>

        {move || trouble.get().map(|why| view! { <p class="banner">{why}</p> })}

        // One card for the device itself: what it is and where it is. The area is the one thing
        // here that is a person's to decide, and it's changed on its own row.
        <section class="card device-info">
            <h2>"Device information"</h2>
            <dl>
                // One id, the same one as in this page's address and in the config files. It's
                // made from the protocol and its permanent handle, so it never changes.
                <dt>"ID"</dt>
                <dd>{device.id.to_string()}</dd>
                <dt>"Through"</dt>
                <dd>{device.protocol.to_string()}</dd>
                // Who runs it, said only in a home that has Home Assistant.
                {move || side.get().map(|side| view! {
                    <dt>"Run by"</dt>
                    <dd>{side.words()}</dd>
                })}
                // The same hardware, found by another extension too. Handing it over from one to
                // the other is the card below.
                {(!also_through.is_empty()).then(|| view! {
                    <dt>"Also reachable through"</dt>
                    <dd>{also_through.join(", ")}</dd>
                })}
                {twin.map(|(name, href)| view! {
                    <dt>"Same device as"</dt>
                    <dd>{match href {
                        Some(href) => view! { <A href=href attr:class="row-link">{name}</A> }.into_any(),
                        None => name.into_any(),
                    }}</dd>
                })}
                <dt>"Area"</dt>
                // The area is a reading until its pencil is pressed, when it becomes the picker
                // in the same place: the page says where a device is without offering to move
                // it by mistake. Picking one saves it and puts the picker away.
                <dd class="area-field">
                    {{
                        let areas = areas.clone();
                        move || {
                            if editing.is(&Field::Area) {
                                let move_to = move_to.clone();
                                let mut options = vec![(
                                    NOWHERE.to_owned(),
                                    "Unassigned".to_owned(),
                                )];
                                options.extend(areas.iter().map(|area| {
                                    (area.id.to_string(), area.name.to_string())
                                }));
                                // Only worth offering when there's something to go back to.
                                if suggested.is_some() {
                                    options.push((
                                        LET_THE_DEVICE_SAY.to_owned(),
                                        "Area reported by the device".to_owned(),
                                    ));
                                }
                                let here = in_room
                                    .as_ref()
                                    .map(AreaId::to_string)
                                    .unwrap_or_else(|| NOWHERE.to_owned());
                                view! {
                                    {crate::choices::choices(
                                        "Area",
                                        options,
                                        move || Some(here.clone()),
                                        || false,
                                        move_to,
                                    )}
                                    <button
                                        type="button"
                                        class="icon-button"
                                        aria-label="Leave it where it is"
                                        title="Leave it where it is"
                                        on:click=move |_| editing.close()
                                    >
                                        {crate::icons::icon(crate::icons::Icon::Close)}
                                    </button>
                                }
                                .into_any()
                            } else {
                                view! {
                                    {room_name.clone().unwrap_or_else(|| "Unassigned".to_owned())}
                                    <button
                                        type="button"
                                        class="icon-button pencil"
                                        aria-label="Move it to another area"
                                        title="Move it to another area"
                                        on:click=move |_| editing.open(Field::Area, "")
                                    >
                                        {crate::icons::icon(crate::icons::Icon::Edit)}
                                    </button>
                                }
                                .into_any()
                            }
                        }
                    }}
                </dd>
                {device.manufacturer.clone().map(|make| view! {
                    <dt>"Make"</dt>
                    <dd>{make}</dd>
                })}
                {device.model.clone().map(|model| view! {
                    <dt>"Model"</dt>
                    <dd>{model}</dd>
                })}
                {device.sw_version.clone().map(|version| view! {
                    <dt>"Firmware"</dt>
                    <dd>{version}</dd>
                })}
                {device.hw_version.clone().map(|version| view! {
                    <dt>"Hardware"</dt>
                    <dd>{version}</dd>
                })}
                {device.serial_number.clone().map(|serial| view! {
                    <dt>"Serial number"</dt>
                    <dd>{serial}</dd>
                })}
                {device.via_device_id.clone().map(|via| view! {
                    <dt>"Reached through"</dt>
                    <dd><A href=format!("/devices/{via}") attr:class="row-link">{via.to_string()}</A></dd>
                })}
            </dl>
            {if areas.is_empty() {
                view! {
                    <p class="muted small">
                        "No areas yet. "
                        <A href="/settings" attr:class="quiet-button">"Make one"</A>
                        " and this device can go in it."
                    </p>
                }
                .into_any()
            } else {
                ().into_any()
            }}
            {suggestion.map(|note| view! { <p class="muted small">{note}</p> })}
        </section>

        {cameras.into_iter().map(|camera| view! {
            <section class="card camera-card">
                <EntityRow
                    entity=camera
                    controls=controls
                    trouble=trouble
                    editing=editing
                    fixed=true
                />
            </section>
        }).collect_view()}

        <section class="card">
            <h2>
                {format!(
                    "{} entit{}",
                    entities.len(),
                    if entities.len() == 1 { "y" } else { "ies" },
                )}
            </h2>
            {if entities.is_empty() {
                (!has_camera).then(|| view! {
                    <p class="muted">
                        "Irori does not support this device's features yet."
                    </p>
                })
                .into_any()
            } else {
                // Controls, Sensors, Settings, then Diagnostics, each under its heading.
                // A page with only controls or only sensors needs no heading: the card's title
                // says enough. Diagnostics start folded away, with their count, unless they're
                // all the page has.
                let row = move |entity: Entity| {
                    view! {
                        <EntityRow
                            entity=entity
                            controls=controls
                            trouble=trouble
                            editing=editing
                            show_as=show_as
                        />
                    }
                };
                let rows = move |items: Vec<Item>| {
                    items
                        .into_iter()
                        .map(|item| match item {
                            Item::Row(entity) => row(*entity).into_any(),
                            Item::Table(title, members) => entity_table(title, members),
                        })
                        .collect_view()
                };
                let groups = in_groups(entities);
                let only = groups.len() == 1;
                groups
                    .into_iter()
                    .map(|(group, items)| match heading(group, &items, only) {
                        Heading::None => rows(items).into_any(),
                        Heading::Folded(count) => view! {
                            <details class="entity-fold">
                                <summary class="entity-group">
                                    {format!("{} ({count})", group.title())}
                                </summary>
                                {rows(items)}
                            </details>
                        }
                        .into_any(),
                        Heading::Plain => view! {
                            <h3 class="entity-group">{group.title()}</h3>
                            {rows(items)}
                        }
                        .into_any(),
                    })
                    .collect_view()
                .into_any()
            }}
            {also_has.map(|text| view! { <p class="muted small">{text}</p> })}
        </section>
        {(!all_entities.is_empty()).then(|| view! {
            <crate::device_activity::ActivityCard
                device=active
                entities=all_entities
                opens=opens
                choices=choices
            />
        })}
        {show_as.map(ShowAs::window)}
    }
}

/// "Show as a light": a switch that powers a lamp becomes a light of its own, a `switch_as`
/// helper, made in the Helpers builder filled in from the switch. A switch that already is
/// one says so instead.
#[derive(Debug, Clone, Copy)]
struct ShowAs {
    /// Which switches are shown as what: the helpers as `GET /api/helpers` lists them.
    helpers: RwSignal<Vec<api::ListedHelper>>,
    /// The switch being shown as something, while the builder is open.
    picking: RwSignal<Option<Entity>>,
}

impl ShowAs {
    fn new() -> Self {
        let show = Self {
            helpers: RwSignal::new(Vec::new()),
            picking: RwSignal::new(None),
        };
        show.load();
        show
    }

    fn load(self) {
        spawn_local(async move {
            if let Ok(helpers) = api::fetch_helpers().await {
                self.helpers.try_set(helpers);
            }
        });
    }

    /// What `switch` is already shown as: the entities of the helpers made from it.
    fn shown(self, switch: &EntityId) -> Vec<String> {
        self.helpers.with(|helpers| shown_from(helpers, switch))
    }

    /// Under the switch's name: what it is shown as, or the button to show it as a light.
    fn line(self, entity: &Entity) -> AnyView {
        let entity = entity.clone();
        (move || {
            let shown = self.shown(&entity.id);
            if shown.is_empty() {
                let entity = entity.clone();
                view! {
                    <button
                        type="button"
                        class="quiet-button show-as"
                        title="Make a light (or a fan, cover, valve, lock or siren) that turns this \
                               switch on and off. It is in the switch's room and joins light \
                               groups."
                        on:click=move |_| self.picking.set(Some(entity.clone()))
                    >
                        "Show as a light…"
                    </button>
                }
                .into_any()
            } else {
                view! {
                    <span class="muted small show-as">
                        "Shown as "{shown.join(", ")}
                    </span>
                }
                .into_any()
            }
        })
        .into_any()
    }

    /// The Helpers builder, filled in from the switch being shown.
    fn window(self) -> impl IntoView {
        move || {
            self.picking.get().map(|switch| {
                let start = serde_json::json!({
                    "kind": "switch_as",
                    "name": switch.name.as_str(),
                    "settings": {"switch": switch.id.to_string(), "as": "light"},
                });
                view! {
                    <crate::modal::Modal
                        title=format!("Show {} as a light", switch.name)
                        on_close=move || self.picking.set(None)
                        wide=true
                    >
                        <devices::builder::HelperBuilder
                            start=start
                            on_added=move || {
                                self.picking.set(None);
                                self.load();
                            }
                        />
                    </crate::modal::Modal>
                }
            })
        }
    }
}

/// The entities of the `switch_as` helpers made from `switch`.
fn shown_from(helpers: &[api::ListedHelper], switch: &EntityId) -> Vec<String> {
    helpers
        .iter()
        .filter(|helper| helper.kind == "switch_as")
        .filter(|helper| helper.switch.as_deref() == Some(switch.as_str()))
        .filter_map(|helper| helper.entity_id.clone())
        .collect()
}

/// A "?" beside a name: what the thing is, in a bubble that grows out of it on hover, focus or
/// a tap (a touch screen has no hover), and goes on leaving, a second tap or Escape. A screen
/// reader says the text with the button, open or not.
pub(crate) fn about(label: String, text: String) -> AnyView {
    // Tells this bubble from the others on the page, whose names can be the same.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("about-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let open = RwSignal::new(false);
    view! {
        <span
            class="about-wrap"
            on:mouseleave=move |_| open.set(false)
            on:keydown=move |ev| {
                if ev.key() == "Escape" {
                    open.set(false);
                }
            }
        >
            <button
                type="button"
                class="about"
                aria-label=label
                aria-describedby=id.clone()
                aria-expanded=move || open.get().to_string()
                on:click=move |_| open.update(|on| *on = !*on)
                on:blur=move |_| open.set(false)
            >
                "?"
            </button>
            <span id=id class="about-pop" class:open=move || open.get() role="tooltip">
                {text}
            </span>
        </span>
    }
    .into_any()
}

/// Entities that share a table, as one grid: a row per `row`, a column per `column`, in the
/// order they come, each cell the entity's latest value. A column's "?" says what it is.
fn entity_table(title: String, members: Vec<Entity>) -> AnyView {
    let live = expect_context::<crate::Live>();
    let mut rows: Vec<String> = Vec::new();
    let mut columns: Vec<(String, Option<String>)> = Vec::new();
    for entity in &members {
        let Some(cell) = &entity.table else { continue };
        if !rows.contains(&cell.row) {
            rows.push(cell.row.clone());
        }
        match columns.iter_mut().find(|(name, _)| *name == cell.column) {
            Some((_, about)) => {
                if about.is_none() {
                    about.clone_from(&entity.description);
                }
            }
            None => columns.push((cell.column.clone(), entity.description.clone())),
        }
    }
    let members = std::sync::Arc::new(members);
    let head = columns.clone();
    view! {
        <div class="entity-table">
            <h4>{title.clone()}</h4>
            <div class="history-scroll">
                <table class="history">
                    <thead>
                        <tr>
                            <th scope="col"></th>
                            {head.into_iter().map(|(name, text)| view! {
                                <th scope="col">
                                    <span class="name-line">
                                        {name.clone()}
                                        {text.map(|text| about(format!("About {name}"), text))}
                                    </span>
                                </th>
                            }).collect_view()}
                        </tr>
                    </thead>
                    <tbody>
                        {rows.into_iter().map(|row| {
                            let cells = columns.iter().map(|(column, _)| {
                                let entity = members
                                    .iter()
                                    .find(|entity| entity.table.as_ref().is_some_and(|cell| {
                                        cell.row == row && cell.column == *column
                                    }))
                                    .cloned();
                                let value = move || {
                                    let Some(entity) = &entity else { return String::new() };
                                    live.home.with(|home| {
                                        home.states
                                            .iter()
                                            .find(|state| state.entity_id == entity.id)
                                            .map_or_else(|| UNKNOWN_READING.to_owned(), |state| {
                                                if state.availability == Availability::Unavailable {
                                                    "Offline".to_owned()
                                                } else {
                                                    reading_of(entity, state)
                                                }
                                            })
                                    })
                                };
                                view! { <td>{value}</td> }
                            }).collect_view();
                            view! { <tr><th scope="row">{row}</th>{cells}</tr> }
                        }).collect_view()}
                    </tbody>
                </table>
            </div>
        </div>
    }
    .into_any()
}

/// A cell whose entity hasn't said anything yet.
const UNKNOWN_READING: &str = "—";

/// What a device has that Irori has no entity kind for yet, in a sentence: "Also has a ceiling
/// fan (fan) and 2 settings (number), which Irori doesn't support yet." Then, one by one, those
/// of a kind it has that it couldn't use, and why. `None` when there's nothing.
fn also_has(unmodeled: &[irori_types::Unmodeled]) -> Option<String> {
    if unmodeled.is_empty() {
        return None;
    }
    let mut by_platform: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
    // Entities refused for the same reason are named together and the reason said once: a
    // camera with two streams is one sentence, not the same sentence twice.
    let mut refused: Vec<(&str, &str, Vec<&str>)> = Vec::new();
    for entry in unmodeled {
        let platform = entry.platform.as_str();
        let name = entry.name.as_ref().map(irori_types::Name::as_str);
        match &entry.reason {
            Some(why) => {
                match refused
                    .iter_mut()
                    .find(|(p, w, _)| *p == platform && *w == why.as_str())
                {
                    Some((_, _, names)) => names.extend(name),
                    None => refused.push((platform, why.as_str(), name.into_iter().collect())),
                }
            }
            None => by_platform.entry(platform).or_default().extend(name),
        }
    }
    let named = |platform: &str, names: &[&str]| match names {
        [] => platform.replace('_', " "),
        names => format!("{} ({})", names.join(", "), platform.replace('_', " ")),
    };
    let items: Vec<String> = by_platform
        .into_iter()
        .map(|(platform, names)| named(platform, &names))
        .collect();
    let refused: Vec<String> = refused
        .into_iter()
        .map(|(platform, why, names)| match names.as_slice() {
            [] => format!("a {}: {why}", platform.replace('_', " ")),
            names => format!("{}: {why}", named(platform, names)),
        })
        .collect();
    let mut said = Vec::new();
    if !items.is_empty() {
        said.push(format!(
            "Also has {}, which Irori does not support yet.",
            items.join("; ")
        ));
    }
    if !refused.is_empty() {
        said.push(format!("Could not use {}.", refused.join("; ")));
    }
    Some(said.join(" "))
}

/// One entity: its name, which can be changed where it stands, its control, and its last 24
/// hours.
///
/// The name and the control are drawn apart. Keeping the field out of what follows the reading
/// is what lets you finish typing a name while a presence sensor reports every second
/// underneath.
#[component]
fn EntityRow(
    entity: Entity,
    controls: Controls,
    trouble: RwSignal<Option<String>>,
    editing: Editing,
    /// A camera's own card: its picture always shown under it, with no history to roll down.
    #[prop(optional)]
    fixed: bool,
    /// For a switch: what it is shown as, or the button to show it as a light.
    #[prop(default = None)]
    show_as: Option<ShowAs>,
) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let id = entity.id.clone();
    let state = {
        let id = id.clone();
        Memo::new(move |_| {
            live.home.with(|home| {
                home.states
                    .iter()
                    .find(|state| state.entity_id == id)
                    .cloned()
            })
        })
    };
    let offline = Memo::new(move |_| {
        state.with(|state| {
            state
                .as_ref()
                .is_some_and(|state| state.availability == Availability::Unavailable)
        })
    });

    let field = Field::Entity(id.clone());
    let rename = {
        let id = id.clone();
        move || {
            let Some(name) = named(editing.draft.get_untracked(), trouble) else {
                return;
            };
            let id = id.clone();
            editing.close();
            spawn_local(async move {
                match api::rename_entity(&id, Some(name)).await {
                    Ok(()) => {
                        trouble.set(None);
                        crate::refresh(live);
                    }
                    Err(why) => trouble.set(Some(why)),
                }
            });
        }
    };
    let name = entity.name.to_string();
    let renaming = {
        let field = field.clone();
        Signal::derive(move || editing.is(&field))
    };
    let names = {
        let (shown, from) = (name.clone(), name.clone());
        crate::inline::editable(
            format!("Rename {name}"),
            "What to call it",
            renaming,
            editing.draft,
            move || view! { <span class="name">{shown.clone()}</span> }.into_any(),
            move || editing.open(field.clone(), &from),
            rename,
            move || editing.close(),
        )
    };

    // The rolled-up "last 24 hours", opened from the row's own reading. A button has nothing
    // to remember from one day to the next.
    let histories = crate::history::Histories::new();
    let unroll = (!fixed).then(|| histories.unroll(&id));
    let history = histories.day(&id);
    // A line of the Activity card asks for this entity's history: it opens, in sight.
    let row = NodeRef::<leptos::html::Div>::new();
    if let (Some(unroll), Some(crate::device_activity::ShowHistory(show))) =
        (unroll, use_context::<crate::device_activity::ShowHistory>())
    {
        let id = id.clone();
        Effect::new(move |before: Option<Option<u32>>| {
            let asked = show.with(|show| {
                show.as_ref()
                    .filter(|(_, asked)| asked == &id)
                    .map(|(count, _)| *count)
            });
            // Not for an ask from before this row was drawn (the page redraws itself).
            if let (Some(_), Some(_)) = (before, asked) {
                if !unroll.open.get_untracked() {
                    unroll.toggle.run(());
                }
                if let Some(row) = row.get_untracked() {
                    crate::device_activity::bring_into_sight(&row);
                }
            }
            asked
        });
    }
    // A player, a lock or a cover is drawn once and follows its state; everything else is
    // drawn again from each reading.
    let control = match devices::kept(&entity, state.into(), offline.into(), controls) {
        Some(kept) => devices::unrolling(&entity, kept, unroll),
        None => {
            let entity = entity.clone();
            (move || {
                let state = state.get();
                devices::unrolling(
                    &entity,
                    devices::control(&entity, state.as_ref(), offline.get(), controls),
                    unroll,
                )
            })
            .into_any()
        }
    };
    let failure = {
        let id = id.clone();
        move || {
            controls
                .failures
                .with(|failures| failures.get(&id).cloned())
        }
    };
    let shown_id = id.to_string();
    let about_button = entity
        .description
        .clone()
        .map(|text| about(format!("About {name}"), text));

    view! {
        <div class="entity-row" node_ref=row>
            <div class="entity" class:offline=move || offline.get()>
                {crate::icons::entity(&entity.capabilities)}
                <span class="names">
                    <span class="name-line">{names}{about_button}</span>
                    <span class="id" title=shown_id.clone()>{shown_id.clone()}</span>
                    {show_as
                        .filter(|_| matches!(entity.capabilities, Capabilities::Switch(_)))
                        .map(|show| show.line(&entity))}
                </span>
                {move || offline.get().then(|| view! { <span class="badge">"offline"</span> })}
                {control}
                {move || failure().map(|why| view! { <p class="why">{why}</p> })}
            </div>
            {fixed.then(|| view! {
                <div class="camera-card-view">
                    {devices::camera_picture(&entity, Signal::stored(true))}
                </div>
            })}
            // Always there, rolled up or down, so it can roll both ways; `inert` while rolled
            // up, so nobody tabs into what they can't see.
            {unroll.map(|unroll| {
                let open = unroll.open;
                view! {
                    <div class="drawer" class:open=move || open.get() inert=move || (!open.get()).then_some("")>
                        <div class="drawer-inner">
                            {matches!(entity.capabilities, Capabilities::Camera(_) | Capabilities::Image(_))
                                .then(|| devices::camera_picture(&entity, open))}
                            {history_panel(entity.clone(), history.clone(), state.into())}
                        </div>
                    </div>
                }
            })}
        </div>
    }
}

/// The unrolled history. The day of changes is drawn as a chart for a number and as a strip
/// for a state that lasts, both with the table a click away. A sensor that measures or counts
/// can also show a week, a month, or a year, drawn from the hourly summaries. What only happens
/// (a button's presses) or mustn't be shown (a password) is the table alone. The server keeps
/// the day in the database, including across a restart. A gap is a period when Irori was not
/// running.
pub(crate) fn history_panel(
    entity: Entity,
    history: crate::history::Kept,
    // The row's reading as it is now, so a chart can grow with it.
    live: Signal<Option<EntityState>>,
) -> AnyView {
    let numeric = entity.capabilities.primary_shape() == Some(irori_types::ValueShape::Number);
    // Each change is noted beside the day that was fetched, so that when the list draws this
    // row again (it does, whenever the home changes shape) the day it's drawn from is whole.
    let kept = history.clone();
    Effect::new(move |_| {
        if let Some(state) = live.get() {
            kept.note(state);
        }
    });
    if !summarizes(&entity) {
        return view! {
            <div class="history">
                {day_body(entity, history, live, numeric)}
            </div>
        }
        .into_any();
    }
    let window = RwSignal::new(Window::Day);
    // Which side the next range arrives from. Read when the body is drawn, not tracked: setting
    // it and the window together would draw the old range once on its way out.
    let step = StoredValue::new(String::new());
    let pick = move |chosen: Window| {
        let before = window.get_untracked();
        if before == chosen {
            return;
        }
        let side = if span_days(chosen) > span_days(before) {
            "right"
        } else {
            "left"
        };
        // Two names for the same direction, so a second step the same way plays again.
        let letter = if step.get_value().ends_with('b') {
            "a"
        } else {
            "b"
        };
        step.set_value(format!("{side}-{letter}"));
        window.set(chosen);
    };
    view! {
        <div class="history">
            <div class="history-head">
                {crate::segmented::segmented(
                    "Range",
                    vec![
                        (Window::Day, "Day"),
                        (Window::Week, "Week"),
                        (Window::Month, "Month"),
                        (Window::Year, "Year"),
                    ],
                    window.into(),
                    pick,
                )}
            </div>
            {move || {
                let next = window.get();
                let raw = step.get_value();
                let arrived = (!raw.is_empty()).then_some(raw);
                view! {
                    <div class="history-swap" data-step=arrived>
                        {match next {
                            Window::Day => day_body(entity.clone(), history.clone(), live, numeric),
                            _ => view! { <HourlyHistory entity=entity.clone() window=window /> }
                                .into_any(),
                        }}
                    </div>
                }
            }}
        </div>
    }
    .into_any()
}

/// How far back the drawer is looking. Day is the raw changes. The others are hourly summaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Window {
    Day,
    Week,
    Month,
    Year,
}

fn span_days(window: Window) -> i64 {
    match window {
        Window::Day => 1,
        Window::Week => 7,
        Window::Month => 30,
        Window::Year => 365,
    }
}

/// A sensor with a `state_class` is the one Home Assistant would keep statistics for.
fn summarizes(entity: &Entity) -> bool {
    matches!(
        &entity.capabilities,
        Capabilities::Sensor(sensor) if matches!(
            sensor.state_class,
            Some(
                StateClass::Measurement | StateClass::Total | StateClass::TotalIncreasing
            )
        )
    )
}

fn day_body(
    entity: Entity,
    history: crate::history::Kept,
    live: Signal<Option<EntityState>>,
    numeric: bool,
) -> AnyView {
    let kept = history.clone();
    let holes = history.holes.clone();
    let borrowed = history.borrowed.clone();
    let history = history.day;
    view! {
        {move || borrowed.get().map(|borrowed| borrowed_note(&borrowed))}
        // Only once the day has come, and only when it has holes: a home that kept up sees
        // the drawer as it always was (issue #97).
        {
            let holes = holes.clone();
            let day = history.clone();
            move || day.with(|day| matches!(day, Some(Ok(_))))
                .then(|| holes.with(crate::behind::hole_note))
                .flatten()
        }
        {move || match history.get().map(|day| day.map(|states| kept.with_later(states))) {
            // A number's chart will need the room: keep it, so the drawer doesn't jump
            // when the day arrives.
            None if numeric => view! {
                <div class="chart-waiting" aria-label="Loading the last 24 hours…"></div>
            }
            .into_any(),
            None => view! {
                <p class="muted small history-note">"Loading the last 24 hours…"</p>
            }
            .into_any(),
            Some(Err(why)) => view! {
                <p class="why">{why}</p>
                <p class="muted small history-note">"No data. Irori cannot read the history at the moment."</p>
            }
            .into_any(),
            Some(Ok(states)) if states.is_empty() => view! {
                <p class="muted small history-note">
                    "No changes in the last 24 hours. Irori records every change and keeps this "
                    "history for the number of days set in Settings. A gap is a period when "
                    "Irori was not running."
                </p>
            }
            .into_any(),
            Some(Ok(states)) => {
                let holes = holes.with_untracked(|holes| {
                    holes
                        .gaps
                        .iter()
                        .map(|gap| {
                            (
                                gap.from.as_jiff().as_millisecond() as f64,
                                gap.to.as_jiff().as_millisecond() as f64,
                            )
                        })
                        .collect()
                });
                drawn_day(&entity, states, live, holes)
            }
        }}
    }
    .into_any()
}

/// Says where the start of a history came from, when Irori wasn't recording the entity yet: the
/// bridged system's own history, read for this page and not kept by Irori.
fn borrowed_note(borrowed: &crate::api::Borrowed) -> AnyView {
    let until = devices::when(borrowed.until);
    view! {
        <p class="muted small history-note history-borrowed">
            {format!(
                "History before {until} comes from {}, because Irori was not recording it then. \
                 It is read on request and not stored in Irori.",
                borrowed.from
            )}
        </p>
    }
    .into_any()
}

/// A week, a month, or a year of hourly summaries. The line is the average for a measurement
/// and the change during the hour for a counter. It does not follow the live reading: that
/// reading is one sample, and these points are hours.
#[component]
fn HourlyHistory(entity: Entity, window: RwSignal<Window>) -> impl IntoView {
    type Hours = (Vec<crate::api::SummaryPoint>, Option<crate::api::Borrowed>);
    let points = RwSignal::new(None::<Result<Hours, String>>);
    // A slower answer for the previous range must not replace the one now on screen.
    let ticket = RwSignal::new(0_u32);
    let id = entity.id.clone();
    Effect::new(move |_| {
        let days = span_days(window.get());
        let mine = ticket
            .try_update(|n| {
                *n += 1;
                *n
            })
            .unwrap_or(0);
        points.set(None);
        let id = id.clone();
        spawn_local(async move {
            let got = crate::api::entity_summary(&id, &since_iso(days)).await;
            if ticket.try_get_untracked() == Some(mine) {
                points.set(Some(got));
            }
        });
    });
    let unit = devices::unit_of(&entity.capabilities);
    let name = entity.name.to_string();
    view! {
        {move || match points.get() {
            None => view! {
                <div class="chart-waiting" aria-label="Loading hourly summaries…"></div>
            }
            .into_any(),
            Some(Err(why)) => view! {
                <p class="why">{why}</p>
                <p class="muted small history-note">"No data. Irori cannot read the history at the moment."</p>
            }
            .into_any(),
            Some(Ok((points, _))) if points.is_empty() => view! {
                <p class="muted small history-note">
                    "No hourly summaries in this range yet. Irori saves one each hour for \
                     measurement and counter sensors, and keeps them after the detailed history \
                     is deleted."
                </p>
            }
            .into_any(),
            Some(Ok((points, borrowed))) => {
                let readings = points
                    .iter()
                    .map(|point| chart::Reading {
                        at_ms: point.start.as_jiff().as_millisecond() as f64,
                        at: hour_label(point.start),
                        value: point.value,
                    })
                    .collect();
                let quiet: Signal<Option<chart::Reading>> = Signal::derive(|| None);
                view! {
                    {borrowed.as_ref().map(borrowed_note)}
                    <p class="muted small history-note">
                        "Each point is one hour. A measurement shows the hourly average. A \
                         counter shows the hourly increase."
                    </p>
                    <chart::StepChart
                        readings
                        live=quiet
                        unit=unit.clone()
                        name=name.clone()
                        span="hourly summaries"
                    />
                }
                .into_any()
            }
        }}
    }
}

fn since_iso(days: i64) -> String {
    let ms = web_sys::js_sys::Date::now() - (days as f64) * 86_400_000.0;
    let init = web_sys::wasm_bindgen::JsValue::from_f64(ms);
    web_sys::js_sys::Date::new(&init)
        .to_iso_string()
        .as_string()
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_owned())
}

/// A date and a clock time, for a point that may be months back. The timestamp is UTC.
fn hour_label(at: irori_types::Timestamp) -> String {
    let text = at.to_string();
    match (text.get(0..10), text.get(11..16)) {
        (Some(date), Some(time)) => format!("{date} {time}"),
        _ => text,
    }
}

/// A day with something in it: a number's as a chart, a state's as a strip, anything else as the
/// table alone.
pub(crate) fn drawn_day(
    entity: &Entity,
    states: Vec<EntityState>,
    live: Signal<Option<EntityState>>,
    // Where Irori fell behind and changes may be missing, as milliseconds from and to.
    holes: Vec<(f64, f64)>,
) -> AnyView {
    if matches!(
        entity.capabilities,
        Capabilities::Button(_) | Capabilities::Scene(_) | Capabilities::Notify(_)
    ) {
        return presses(&states);
    }
    match (readings(&states), spans(entity, &states)) {
        (Some(numbers), _) => charted(entity, numbers, states, live, holes),
        (None, Some(spans)) => timelined(entity, spans, states, live),
        (None, None) => table(entity, states),
    }
}

/// A day of readings as numbers, if every reading is a number or a gap. A gap is the sensor
/// not saying anything — unreachable, or registered but not yet reporting — which the chart
/// shows as a break in the line rather than a value it didn't have. Gaps before the first number
/// are dropped: the day starts when the readings do. Any words in there, and it's the table.
fn readings(states: &[EntityState]) -> Option<Vec<chart::Reading>> {
    let mut numbers = Vec::new();
    for state in states {
        let reading = as_reading(state)?;
        if reading.value.is_nan() && numbers.is_empty() {
            continue;
        }
        numbers.push(reading);
    }
    (!numbers.is_empty()).then_some(numbers)
}

/// One state as a point on the chart: its number, or a gap. Nothing if it's words or not a
/// sensor at all.
fn as_reading(state: &EntityState) -> Option<chart::Reading> {
    let value = match (state.availability, state.state.as_ref()) {
        (Availability::Unavailable, _) | (_, None) => f64::NAN,
        // Whatever its kind, a number is a point on the chart.
        (_, Some(state)) => match state.primary() {
            irori_types::Typed::Number(value) => value,
            _ => return None,
        },
    };
    Some(chart::Reading {
        at_ms: state.last_changed.as_jiff().as_millisecond() as f64,
        at: clock_time(state.last_changed),
        value,
    })
}

/// The chart, with the same day as a table behind a switch: the table is where every number is
/// readable without pointing at it.
fn charted(
    entity: &Entity,
    numbers: Vec<chart::Reading>,
    states: Vec<EntityState>,
    live: Signal<Option<EntityState>>,
    holes: Vec<(f64, f64)>,
) -> AnyView {
    let as_table = RwSignal::new(false);
    let unit = devices::unit_of(&entity.capabilities);
    let name = entity.name.to_string();
    let chart = view! {
        <chart::StepChart
            readings=numbers
            live=Signal::derive(move || live.get().as_ref().and_then(as_reading))
            unit=unit
            name=name
            span="last 24 hours"
            holes=holes
        />
    }
    .into_any();
    let table = table(entity, states);
    shown_as("Chart", as_table, chart, table)
}

/// A day of states as the strip's spans, for an entity whose value is a state that lasts: on
/// or off, or a word. Not for what only happens (an event has no "for how long"), nor for a
/// password, whose value isn't shown.
fn spans(entity: &Entity, states: &[EntityState]) -> Option<Vec<timeline::Span>> {
    if entity.id.kind().counts_every_report() {
        return None;
    }
    if matches!(&entity.capabilities, Capabilities::Text(text) if text.mode == irori_types::TextMode::Password)
    {
        return None;
    }
    let spans: Vec<timeline::Span> = states
        .iter()
        .map(|state| as_span(entity, state))
        .collect::<Option<_>>()?;
    spans
        .iter()
        .any(|span| span.label.is_some())
        .then_some(spans)
}

/// One state as a stretch of the strip: its word, or a gap. Nothing if it's a number.
fn as_span(entity: &Entity, state: &EntityState) -> Option<timeline::Span> {
    let label = match (state.availability, state.state.as_ref()) {
        (Availability::Unavailable, _) | (_, None) => None,
        (_, Some(state)) => Some(match state.primary() {
            irori_types::Typed::Bool(on) => flag_word(&entity.capabilities, on).to_owned(),
            irori_types::Typed::Text(text) => state_word(&entity.capabilities, &text),
            irori_types::Typed::Number(_) => return None,
        }),
    };
    Some(timeline::Span {
        at_ms: state.last_changed.as_jiff().as_millisecond() as f64,
        at: clock_time(state.last_changed),
        label,
    })
}

/// What on and off are called for this entity: a door sensor's are "Open" and "Closed". The
/// table's Reading column says the same (`reading_of`); a light's adds its brightness there.
fn flag_word(capabilities: &Capabilities, on: bool) -> &'static str {
    match capabilities {
        Capabilities::BinarySensor(sensor) => devices::wording(sensor.device_class, on),
        Capabilities::Siren(_) if on => "Sounding",
        Capabilities::Siren(_) => "Quiet",
        Capabilities::Update(_) if on => "Update available",
        Capabilities::Update(_) => "Up to date",
        _ if on => "On",
        _ => "Off",
    }
}

/// A state's word as the strip says it. What a person wrote or a device made up (a sensor's
/// text, a select's options) is kept as it is; Irori's own words (`playing`) get a capital.
fn state_word(capabilities: &Capabilities, text: &str) -> String {
    if matches!(
        capabilities,
        Capabilities::Sensor(_) | Capabilities::Select(_) | Capabilities::Text(_)
    ) {
        return text.to_owned();
    }
    let words = text.replace('_', " ");
    let mut letters = words.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => words,
    }
}

/// The strip, with the same day as a table behind a switch: the table is where every change is
/// readable without pointing at it.
fn timelined(
    entity: &Entity,
    spans: Vec<timeline::Span>,
    states: Vec<EntityState>,
    live: Signal<Option<EntityState>>,
) -> AnyView {
    let as_table = RwSignal::new(false);
    let capabilities = entity.capabilities.clone();
    // On and off: off is the quiet one. A word: every one the entity lists, in its order, so
    // each keeps its colour from day to day; a player that is off is quiet too.
    let (known, off) = match capabilities.primary_shape() {
        Some(irori_types::ValueShape::Bool) => (
            vec![
                flag_word(&capabilities, true).to_owned(),
                flag_word(&capabilities, false).to_owned(),
            ],
            Some(flag_word(&capabilities, false).to_owned()),
        ),
        _ => (
            capabilities
                .text_options()
                .unwrap_or_default()
                .iter()
                .map(|option| state_word(&capabilities, option))
                .collect(),
            matches!(capabilities, Capabilities::MediaPlayer(_)).then(|| "Off".to_owned()),
        ),
    };
    let name = entity.name.to_string();
    let watched = entity.clone();
    let strip = view! {
        <timeline::StateTimeline
            spans=spans
            live=Signal::derive(move || {
                live.get().as_ref().and_then(|state| as_span(&watched, state))
            })
            known=known
            off=off
            name=name
        />
    }
    .into_any();
    let table = table(entity, states);
    shown_as("Timeline", as_table, strip, table)
}

/// The picture and the table, with the switch above them. Both stay drawn, so nothing is
/// fetched again and the chart's line is still there. The one coming on arrives from the side
/// its choice sits on.
fn shown_as(
    picture_name: &'static str,
    as_table: RwSignal<bool>,
    picture: AnyView,
    table: AnyView,
) -> AnyView {
    // Read when a pane draws, not tracked: setting it and the switch together would slide the
    // pane that's still on screen.
    let step = StoredValue::new(String::new());
    let pick = move |table_on: bool| {
        if as_table.get_untracked() == table_on {
            return;
        }
        let side = if table_on { "right" } else { "left" };
        let letter = if step.get_value().ends_with('b') {
            "a"
        } else {
            "b"
        };
        step.set_value(format!("{side}-{letter}"));
        as_table.set(table_on);
    };
    view! {
        <div class="history-head">
            {crate::segmented::segmented(
                "Show as",
                vec![(false, picture_name), (true, "Table")],
                as_table.into(),
                pick,
            )}
        </div>
        <div
            class="history-swap"
            data-step=pane_step(step, as_table, false)
            hidden=move || as_table.get()
        >
            {picture}
        </div>
        <div
            class="history-swap"
            data-step=pane_step(step, as_table, true)
            hidden=move || !as_table.get()
        >
            {table}
        </div>
    }
    .into_any()
}

/// The step token for one of the two panes, and only while that pane is the one on screen.
/// Empty until the first switch, so the day itself arrives by drawing its line, not by sliding.
fn pane_step(
    step: StoredValue<String>,
    as_table: RwSignal<bool>,
    mine: bool,
) -> impl Fn() -> Option<String> + Copy {
    move || {
        let on = as_table.get() == mine;
        let raw = step.get_value();
        (on && !raw.is_empty()).then_some(raw)
    }
}

fn table(entity: &Entity, states: Vec<EntityState>) -> AnyView {
    view! {
        <div class="history-scroll">
            <table class="history">
                <thead>
                    <tr>
                        <th scope="col">"Time"</th>
                        <th scope="col">"Reading"</th>
                    </tr>
                </thead>
                <tbody>
                    {states
                        .into_iter()
                        .rev()
                        .map(|state| {
                            let at = state.last_changed;
                            view! {
                                <tr>
                                    <th scope="row">
                                        <time title=at.to_string()>{clock_time(at)}</time>
                                    </th>
                                    <td>{reading_of(entity, &state)}</td>
                                </tr>
                            }
                        })
                        .collect_view()}
                </tbody>
            </table>
        </div>
    }
    .into_any()
}

/// What a change meant, in the same words as its row uses (`devices/controls`). The table's cells are
/// plain text, so the reading is a string rather than the row's spans.
pub(crate) fn reading_of(entity: &Entity, state: &EntityState) -> String {
    let value = state.state.as_ref();
    match (&entity.capabilities, value) {
        (Capabilities::Sensor(capabilities), Some(State::Sensor(sensor))) => match &sensor.value {
            SensorValue::Number(n) => {
                let unit = capabilities
                    .unit
                    .as_ref()
                    .map(|u| format!(" {u}"))
                    .unwrap_or_default();
                format!("{}{}", devices::number(*n), unit)
            }
            SensorValue::Text(text) => text.clone(),
        },
        (Capabilities::BinarySensor(capabilities), Some(State::BinarySensor(sensor))) => {
            devices::wording(capabilities.device_class, sensor.on).to_owned()
        }
        (Capabilities::Light(_), Some(State::Light(light))) => {
            let on = if light.on { "On" } else { "Off" };
            light
                .brightness
                .map(|level| format!("{on} · {}%", (u16::from(level) * 100).div_ceil(255)))
                .unwrap_or_else(|| on.to_owned())
        }
        (Capabilities::Switch(_), Some(State::Switch(switch))) => {
            flag_word(&entity.capabilities, switch.on).to_owned()
        }
        (Capabilities::Button(_) | Capabilities::Scene(_) | Capabilities::Notify(_), _) => {
            "—".to_owned()
        }
        (Capabilities::Image(_), _) => "Picture".to_owned(),
        (Capabilities::Remote(_), Some(State::Remote(remote))) => devices::remote_words(remote),
        (Capabilities::Weather(_), Some(State::Weather(weather))) => {
            devices::weather_words(weather)
        }
        (Capabilities::Calendar(_), Some(State::Calendar(calendar))) => {
            devices::calendar_words(calendar)
        }
        (Capabilities::Todo(_), Some(State::Todo(todo))) => devices::todo_words(todo.open),
        (Capabilities::Event(_), Some(State::Event(event))) => event.event_type.clone(),
        (Capabilities::Cover(_), Some(State::Cover(cover))) => {
            devices::opening_words(cover.opening())
        }
        (Capabilities::Lock(_), Some(State::Lock(lock))) => {
            devices::lock_words(lock.state).to_owned()
        }
        (Capabilities::AlarmControlPanel(_), Some(State::AlarmControlPanel(panel))) => {
            devices::alarm_words(panel.state).to_owned()
        }
        (Capabilities::Vacuum(_), Some(State::Vacuum(vacuum))) => {
            devices::vacuum_words(vacuum.activity).to_owned()
        }
        (Capabilities::LawnMower(_), Some(State::LawnMower(mower))) => {
            devices::mower_words(mower.activity).to_owned()
        }
        (Capabilities::Camera(_), Some(State::Camera(camera))) => {
            devices::camera_words(camera.state).to_owned()
        }
        (Capabilities::DeviceTracker(_), Some(State::DeviceTracker(tracker))) => {
            if tracker.home { "Home" } else { "Away" }.to_owned()
        }
        (Capabilities::Timer(_), Some(State::Timer(timer))) => devices::timer_words(timer),
        (Capabilities::Schedule(_), Some(State::Schedule(schedule))) => {
            devices::schedule_words(schedule)
        }
        (Capabilities::Date(_), Some(State::Date(date))) => date.value.to_string(),
        (Capabilities::Time(_), Some(State::Time(time))) => time.value.to_string(),
        (Capabilities::Fan(_), Some(State::Fan(fan))) => devices::fan_words(fan),
        (Capabilities::Climate(_), Some(State::Climate(climate))) => {
            devices::climate_words(climate)
        }
        (Capabilities::Humidifier(_), Some(State::Humidifier(humidifier))) => {
            devices::humidifier_words(humidifier)
        }
        (Capabilities::MediaPlayer(_), Some(State::MediaPlayer(player))) => {
            devices::media_player_words(player)
        }
        (Capabilities::Update(_), Some(State::Update(update))) => {
            devices::update_words(update, None)
        }
        (Capabilities::WaterHeater(_), Some(State::WaterHeater(heater))) => {
            devices::water_heater_words(heater)
        }
        (Capabilities::Siren(_), Some(State::Siren(siren))) => {
            flag_word(&entity.capabilities, siren.on).to_owned()
        }
        (Capabilities::Valve(_), Some(State::Valve(valve))) => {
            devices::opening_words(valve.opening())
        }
        (Capabilities::Select(_), Some(State::Select(select))) => select.option.clone(),
        (Capabilities::Text(text), Some(State::Text(state))) => {
            if text.mode == irori_types::TextMode::Password {
                "Hidden".to_owned()
            } else {
                state.value.clone()
            }
        }
        (Capabilities::Number(capabilities), Some(State::Number(number))) => {
            let unit = capabilities
                .unit
                .as_ref()
                .map(|u| format!(" {u}"))
                .unwrap_or_default();
            format!("{}{unit}", devices::number(number.value))
        }
        _ => "unknown".to_owned(),
    }
}

/// The clock part of a timestamp, for the table's Time column. Server timestamps serialize as
/// fixed RFC 3339 UTC (`2026-09-16T10:00:01.123Z`), so the time is the characters 11..19; the
/// full string sits in the `<time>`'s title, and anything unexpected shows whole rather than
/// guessed at.
fn clock_time(at: irori_types::Timestamp) -> String {
    let text = at.to_string();
    text.get(11..19).map(str::to_owned).unwrap_or(text)
}

/// A button's day: each press a mark on the line from a day ago to now, and the latest few
/// said with who pressed it. The marks come in one after another as the drawer opens.
fn presses(states: &[EntityState]) -> AnyView {
    let pressed: Vec<&EntityState> = states
        .iter()
        .filter(|state| {
            state.attributes.iter().any(|(key, value)| {
                key.as_str() == "pressed" && value == &serde_json::Value::Bool(true)
            })
        })
        .collect();
    if pressed.is_empty() {
        return view! {
            <p class="muted small history-note">
                "Not pressed in the last 24 hours. Presses from this page, a flow or a program "
                "are kept for the number of days set in Settings."
            </p>
        }
        .into_any();
    }
    let now: f64 = js_sys_now();
    let day: f64 = 24.0 * 3600.0 * 1000.0;
    let marks = pressed
        .iter()
        .enumerate()
        .map(|(at, state)| {
            let ms = state.last_changed.as_jiff().as_millisecond() as f64;
            let left = (100.0 - (now - ms) / day * 100.0).clamp(0.0, 100.0);
            view! {
                <span
                    class="press-mark"
                    style=format!("left: {left:.2}%; --at: {at}")
                    title=devices::controls_when(state.last_changed)
                ></span>
            }
        })
        .collect_view();
    let count = pressed.len();
    let latest = pressed
        .iter()
        .rev()
        .take(5)
        .map(|state| {
            view! {
                <li>
                    <span class="press-when">{devices::controls_when(state.last_changed)}</span>
                    <span class="muted">{who_pressed(&state.context.origin)}</span>
                </li>
            }
        })
        .collect_view();
    view! {
        <div class="presses">
            <div class="presses-head">
                <span class="presses-count">
                    {format!("{count} press{} in the last 24 hours", if count == 1 { "" } else { "es" })}
                </span>
            </div>
            <div class="press-track" aria-hidden="true">{marks}</div>
            <div class="press-scale" aria-hidden="true">
                <span>"24 h ago"</span><span>"12 h"</span><span>"now"</span>
            </div>
            <ul class="press-list">{latest}</ul>
        </div>
    }
    .into_any()
}

/// The time now, in milliseconds, as the browser has it.
fn js_sys_now() -> f64 {
    web_sys::js_sys::Date::now()
}

/// Who a press came from, in a few words.
fn who_pressed(origin: &irori_types::Origin) -> &'static str {
    match origin {
        irori_types::Origin::User { .. } => "from a page or the command line",
        irori_types::Origin::Automation { .. } => "by a flow",
        irori_types::Origin::Api { .. } => "by a program",
        irori_types::Origin::Device { .. } => "on the device",
        irori_types::Origin::System => "by Irori",
    }
}

/// A device id that isn't here: either mistyped, or one that has gone away since the link was
/// made. Both are worth saying plainly.
fn missing(id: &str, known: bool) -> impl IntoView {
    view! {
        <section class="card">
            <h1>"No such device"</h1>
            <p class="muted">
                {if known {
                    format!("Irori has no device called `{id}`. It may have been removed.")
                } else {
                    "No devices have reported to Irori yet.".to_owned()
                }}
            </p>
            <p><A href="/devices" attr:class="quiet-button">"All devices"</A></p>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use irori_types::{
        Availability, BinarySensorCapabilities, BinarySensorState, Capabilities, Context,
        EntityState, Origin, SensorCapabilities, SensorState, SensorValue, SensorValueType, State,
        Timestamp,
    };

    use super::*;

    #[test]
    fn what_a_device_has_that_irori_cant_model_is_said_once() {
        let entry = |platform: &str, name: Option<&str>| irori_types::Unmodeled {
            device_unique_id: None,
            platform: platform.parse().expect("slug"),
            name: name.map(|n| n.parse().expect("name")),
            reason: None,
        };
        assert_eq!(also_has(&[]), None);
        let refused = irori_types::Unmodeled {
            reason: Some("its command_template needs Jinja".into()),
            ..entry("number", Some("Level"))
        };
        assert_eq!(
            also_has(&[refused, entry("fan", None)]).as_deref(),
            Some(
                "Also has fan, which Irori does not support yet. \
                 Could not use Level (number): its command_template needs Jinja."
            )
        );
        assert_eq!(
            also_has(&[
                entry("number", Some("Timeout")),
                entry("fan", Some("Ceiling fan")),
                entry("number", Some("Sensitivity")),
                entry("water_heater", None),
            ])
            .as_deref(),
            Some(
                "Also has Ceiling fan (fan); Timeout, Sensitivity (number); water heater, \
                 which Irori does not support yet."
            )
        );
        let not_yet = |name: &str| irori_types::Unmodeled {
            reason: Some("not brought over yet".into()),
            ..entry("camera", Some(name))
        };
        assert_eq!(
            also_has(&[not_yet("Clear"), not_yet("Fluent")]).as_deref(),
            Some("Could not use Clear, Fluent (camera): not brought over yet.")
        );
    }

    fn device() -> Device {
        Device {
            id: "radar".parse().expect("a valid device id"),
            protocol: "esphome".parse().expect("a valid protocol id"),
            unique_id: "00:11:22:33:44:55".parse().expect("a valid unique id"),
            name: "Radar".parse().expect("a valid name"),
            description: None,
            manufacturer: None,
            model: None,
            sw_version: None,
            hw_version: None,
            serial_number: None,
            area_id: None,
            suggested_area: None,
            via_device_id: None,
            duplicate_of: None,
            also_through: Vec::new(),
        }
    }

    fn entity() -> Entity {
        Entity {
            table: None,
            description: None,
            id: "binary_sensor.radar_moving"
                .parse()
                .expect("a valid entity id"),
            protocol: "esphome".parse().expect("a valid protocol id"),
            unique_id: "00:11:22:33:44:55-moving"
                .parse()
                .expect("a valid unique id"),
            name: "Moving".parse().expect("a valid name"),
            device_id: Some("radar".parse().expect("a valid device id")),
            area_id: None,
            capabilities: Capabilities::BinarySensor(BinarySensorCapabilities {
                device_class: None,
            }),
            entity_category: None,
        }
    }

    fn reading(at: &str, on: bool) -> EntityState {
        let at: Timestamp = at.parse().expect("a valid timestamp");
        EntityState {
            entity_id: "binary_sensor.radar_moving"
                .parse()
                .expect("a valid entity id"),
            availability: Availability::Available,
            state: Some(State::BinarySensor(BinarySensorState { on })),
            attributes: Default::default(),
            last_changed: at,
            last_updated: at,
            last_reported: at,
            context: Context {
                id: "01K5B2Q9A1B2C3D4E5F6G7H8J9"
                    .parse()
                    .expect("a valid context id"),
                parent_id: None,
                origin: Origin::System,
            },
        }
    }

    fn home(state: EntityState) -> Home {
        Home {
            devices: vec![device()],
            entities: vec![entity()],
            states: vec![state],
            ..Home::default()
        }
    }

    /// One of the radar's entities: `kind` is `switch`, `button`, `event` or `binary_sensor`.
    fn one(kind: &str, name: &str, category: Option<irori_types::EntityCategory>) -> Entity {
        let capabilities = match kind {
            "switch" => {
                Capabilities::Switch(irori_types::SwitchCapabilities { device_class: None })
            }
            "button" => {
                Capabilities::Button(irori_types::ButtonCapabilities { device_class: None })
            }
            "event" => Capabilities::Event(irori_types::EventCapabilities {
                event_types: vec!["pressed".to_owned()],
                device_class: None,
            }),
            _ => Capabilities::BinarySensor(BinarySensorCapabilities { device_class: None }),
        };
        let slug = name.to_lowercase().replace(' ', "_");
        Entity {
            id: format!("{}.radar_{slug}", capabilities.kind())
                .parse()
                .expect("a valid entity id"),
            unique_id: format!("radar-{slug}").parse().expect("a valid unique id"),
            name: name.parse().expect("a valid name"),
            capabilities,
            entity_category: category,
            ..entity()
        }
    }

    fn in_table(mut entity: Entity, row: &str) -> Entity {
        entity.table = Some(irori_types::TableCell {
            title: "Zones".to_owned(),
            row: row.to_owned(),
            column: "Occupied".to_owned(),
        });
        entity
    }

    /// The page as names under headings, a table as its title and its members.
    fn outline(entities: Vec<Entity>) -> Vec<(&'static str, Vec<String>)> {
        let home = Home {
            devices: vec![device()],
            entities,
            ..Home::default()
        };
        in_groups(of_device(&home, &device()))
            .into_iter()
            .map(|(group, items)| {
                let names = items
                    .into_iter()
                    .map(|item| match item {
                        Item::Row(entity) => entity.name.to_string(),
                        Item::Table(title, members) => format!(
                            "{title}: {}",
                            members
                                .iter()
                                .map(|m| m.name.to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    })
                    .collect();
                (group.title(), names)
            })
            .collect()
    }

    /// What you operate apart from what you read, as Home Assistant's device page has them:
    /// the switch and button under Controls, the readings and events under Sensors, settings
    /// and diagnostics after them. The device's own entity, named after it, leads its group.
    #[test]
    fn entities_are_grouped_controls_sensors_settings_diagnostics() {
        use irori_types::EntityCategory::{Config, Diagnostic};
        let page = outline(vec![
            one("binary_sensor", "Signal lost", Some(Diagnostic)),
            one("binary_sensor", "Moving", None),
            one("switch", "Auto calibrate", Some(Config)),
            one("button", "Restart", None),
            one("event", "Tapped", None),
            one("switch", "Radar", None),
            one("switch", "Bluetooth", None),
            one("binary_sensor", "Still", None),
        ]);
        assert_eq!(
            page,
            [
                (
                    "Controls",
                    vec!["Radar".into(), "Bluetooth".into(), "Restart".into()]
                ),
                (
                    "Sensors",
                    vec!["Moving".into(), "Still".into(), "Tapped".into()]
                ),
                ("Settings", vec!["Auto calibrate".into()]),
                ("Diagnostics", vec!["Signal lost".into()]),
            ]
        );
    }

    /// A group with nothing in it isn't there, and a table is never split between groups: it
    /// goes where its first member would, with all its members, even one marked a diagnostic.
    #[test]
    fn a_table_stays_whole_in_the_group_of_its_first_member() {
        use irori_types::EntityCategory::Diagnostic;
        let page = outline(vec![
            in_table(one("binary_sensor", "Zone 2", Some(Diagnostic)), "2"),
            in_table(one("binary_sensor", "Zone 1", None), "1"),
            one("binary_sensor", "Moving", None),
            one("binary_sensor", "Uptime alarm", Some(Diagnostic)),
        ]);
        assert_eq!(
            page,
            [
                (
                    "Sensors",
                    vec!["Moving".into(), "Zones: Zone 1, Zone 2".into()]
                ),
                ("Diagnostics", vec!["Uptime alarm".into()]),
            ]
        );
        assert_eq!(
            entity_count(
                &in_groups(vec![
                    in_table(one("binary_sensor", "Zone 1", None), "1"),
                    in_table(one("binary_sensor", "Zone 2", None), "2"),
                    one("binary_sensor", "Moving", None),
                ])[0]
                    .1
            ),
            3
        );
    }

    /// A page with only controls or only sensors needs no heading; Diagnostics folds, with its
    /// count, unless it is all the page has.
    #[test]
    fn headings_are_left_out_alone_and_diagnostics_fold() {
        use irori_types::EntityCategory::Diagnostic;
        let items = |entities: Vec<Entity>| -> Vec<Item> {
            in_groups(entities)
                .into_iter()
                .flat_map(|(_, items)| items)
                .collect()
        };
        let readings = items(vec![
            in_table(one("binary_sensor", "Zone 1", None), "1"),
            in_table(one("binary_sensor", "Zone 2", None), "2"),
            one("binary_sensor", "Uptime alarm", None),
        ]);
        for group in [EntityGroup::Controls, EntityGroup::Sensors] {
            assert_eq!(heading(group, &readings, true), Heading::None, "{group:?}");
            assert_eq!(
                heading(group, &readings, false),
                Heading::Plain,
                "{group:?}"
            );
        }
        assert_eq!(
            heading(EntityGroup::Settings, &readings, true),
            Heading::Plain
        );
        let diagnostics = items(vec![one("binary_sensor", "Signal lost", Some(Diagnostic))]);
        assert_eq!(
            heading(EntityGroup::Diagnostics, &readings, false),
            Heading::Folded(3)
        );
        assert_eq!(
            heading(EntityGroup::Diagnostics, &diagnostics, true),
            Heading::Plain
        );
    }

    /// The rule that keeps a half-typed name on the page. A presence sensor reports every
    /// second; if a new reading changed the page's shape, the page would be rebuilt that often
    /// and the rename box would be thrown away mid-word — which is exactly what it used to do.
    #[test]
    fn a_new_reading_doesnt_change_the_shape_of_the_page() {
        let before = shape_of(&home(reading("2026-09-16T10:00:00Z", false)), "radar");
        let after = shape_of(&home(reading("2026-09-16T10:00:01Z", true)), "radar");
        assert_eq!(before, after);
    }

    /// A copy's "Same device as" line follows its twin: only a name while the twin waits to be
    /// added, a link to its page once it's in the home.
    #[test]
    fn a_copy_names_its_twin_and_links_it_once_added() {
        let mut copy = device();
        copy.id = "bridge_radar".parse().expect("a valid device id");
        copy.duplicate_of = Some("radar".parse().expect("a valid device id"));
        let held = api::HeldDevice {
            id: "radar".parse().expect("a valid device id"),
            protocol: "esphome".to_owned(),
            name: "Radar".parse().expect("a valid name"),
            manufacturer: None,
            model: None,
            provides: Default::default(),
        };
        let waiting = Home {
            devices: vec![copy.clone()],
            held: vec![held],
            ..Home::default()
        };
        assert_eq!(
            shape_of(&waiting, "bridge_radar").twin,
            Some(("Radar (waiting to be added)".to_owned(), None))
        );
        let added = Home {
            devices: vec![copy, device()],
            ..Home::default()
        };
        assert_eq!(
            shape_of(&added, "bridge_radar").twin,
            Some(("Radar".to_owned(), Some("/devices/radar".to_owned())))
        );
        let unknown = Home {
            devices: vec![added.devices[0].clone()],
            ..Home::default()
        };
        assert_eq!(
            shape_of(&unknown, "bridge_radar").twin,
            Some(("another device".to_owned(), None))
        );
    }

    /// "Also reachable through" redraws with the home, like the rest of what the page shows.
    #[test]
    fn who_else_reaches_a_device_is_part_of_the_shape() {
        let reading = reading("2026-09-16T10:00:00Z", false);
        let before = shape_of(&home(reading.clone()), "radar");
        let mut reached = home(reading);
        reached.devices[0].also_through = vec!["homeassistant".parse().expect("a protocol id")];
        let after = shape_of(&reached, "radar");
        assert_ne!(before, after);
        assert_eq!(after.also_through, ["homeassistant"]);
    }

    /// A rename does change it, or the new name would never appear.
    #[test]
    fn a_rename_does_change_the_shape_of_the_page() {
        let reading = reading("2026-09-16T10:00:00Z", false);
        let before = shape_of(&home(reading.clone()), "radar");
        let mut renamed = home(reading);
        renamed.devices[0].name = "Hallway radar".parse().expect("a valid name");
        assert_ne!(before, shape_of(&renamed, "radar"));
    }

    /// And so does putting it in an area, which is the other thing this page can do.
    #[test]
    fn moving_a_device_changes_the_shape_of_the_page() {
        let reading = reading("2026-09-16T10:00:00Z", false);
        let before = shape_of(&home(reading.clone()), "radar");
        let mut moved = home(reading);
        moved.devices[0].area_id = Some("hall".parse().expect("a valid area id"));
        assert_ne!(before, shape_of(&moved, "radar"));
    }

    /// The table's Time column shows the clock part of the server's UTC timestamps, not the
    /// date-long string that would crowd the column.
    /// A switch is shown as what its `switch_as` helpers make, and nothing else counts.
    #[test]
    fn a_switch_is_shown_as_what_its_switch_as_helpers_make() {
        let listed = |kind: &str, entity: &str, switch: Option<&str>| api::ListedHelper {
            kind: kind.to_owned(),
            entity_id: Some(entity.to_owned()),
            switch: switch.map(str::to_owned),
        };
        let helpers = [
            listed("switch_as", "light.hall_lamp", Some("switch.wall_1")),
            listed("switch_as", "fan.attic", Some("switch.wall_2")),
            listed("groups", "switch.all", None),
        ];
        let wall_1 = EntityId::try_from("switch.wall_1").expect("valid");
        assert_eq!(shown_from(&helpers, &wall_1), ["light.hall_lamp"]);
        let wall_3 = EntityId::try_from("switch.wall_3").expect("valid");
        assert!(shown_from(&helpers, &wall_3).is_empty());
    }

    #[test]
    fn clock_time_shows_the_clock_part() {
        let at: Timestamp = "2026-09-16T10:00:01.123Z"
            .parse()
            .expect("a valid timestamp");
        assert_eq!(clock_time(at), "10:00:01");
    }

    /// The table's Reading column uses the same words as the row above it: a sensor keeps its
    /// unit, and a binary sensor says what its `true` means.
    #[test]
    fn history_readings_use_the_rows_words() {
        let sensor = Entity {
            table: None,
            description: None,
            id: "sensor.water_temp".parse().expect("a valid entity id"),
            protocol: "radar".parse().expect("a valid protocol id"),
            unique_id: "00:11:22:33:44:55-temp".parse().expect("a valid unique id"),
            name: "Water temperature".parse().expect("a valid name"),
            device_id: Some("radar".parse().expect("a valid device id")),
            area_id: None,
            capabilities: Capabilities::Sensor(SensorCapabilities {
                value_type: SensorValueType::Number,
                device_class: None,
                unit: Some("°C".to_owned()),
                state_class: None,
                options: Vec::new(),
            }),
            entity_category: None,
        };
        let mut state = reading("2026-09-16T10:00:00Z", true);
        state.state = Some(State::Sensor(SensorState {
            value: SensorValue::Number(22.5),
        }));
        assert_eq!(reading_of(&sensor, &state), "22.5 °C");
        assert_eq!(
            reading_of(&entity(), &reading("2026-09-16T10:00:00Z", true)),
            "On"
        );
    }
}
